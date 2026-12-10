#![forbid(unsafe_code)]

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use arc_swap::{ArcSwap, ArcSwapOption};
use openmix_core::{
    CallConnectionState, CallRuntimeStatus, InputId, InputState, ProductionSettings, SourceHealth,
};

use crate::{
    ClockTick, FrameBufferPool, SourceCapabilities, SourceControl, SourceTelemetry,
    SyntheticSource, VideoError, VideoFrame, VideoSource,
};

#[derive(Debug, Default)]
pub(super) struct GuestVideo {
    pub(super) frame: ArcSwapOption<VideoFrame>,
    pub(super) muted: AtomicBool,
}

#[derive(Debug, Default)]
pub(crate) struct CallSourceState {
    pub(super) video: ArcSwapOption<GuestVideo>,
    pub(super) status: ArcSwap<CallRuntimeStatus>,
}

pub(super) fn health(state: &CallConnectionState) -> SourceHealth {
    match state {
        CallConnectionState::Connected | CallConnectionState::WaitingForGuest => {
            SourceHealth::Ready
        }
        CallConnectionState::Error(reason) => SourceHealth::Error(reason.clone()),
        CallConnectionState::Reconnecting { .. } => SourceHealth::Disconnected,
        _ => SourceHealth::Connecting,
    }
}

#[derive(Debug)]
pub(crate) struct CallVideoSource {
    shared: Arc<CallSourceState>,
    standby: SyntheticSource,
    stats: SourceTelemetry,
    last: Option<Arc<VideoFrame>>,
}

impl CallVideoSource {
    pub(crate) fn new(
        id: InputId,
        production: ProductionSettings,
        pool: Arc<FrameBufferPool>,
        shared: Arc<CallSourceState>,
    ) -> Self {
        Self {
            shared,
            standby: SyntheticSource::color(id, production, pool, [16, 19, 24, 255]),
            stats: SourceTelemetry {
                state: InputState::Running,
                ..SourceTelemetry::default()
            },
            last: None,
        }
    }
}

impl VideoSource for CallVideoSource {
    fn id(&self) -> InputId {
        self.standby.id()
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(true, true)
    }

    fn control(&mut self, _: SourceControl) -> Result<(), VideoError> {
        Ok(())
    }

    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        let status = self.shared.status.load();
        self.stats.health = health(&status.state);
        self.stats.network_rtt_ms = status.rtt_ms;
        self.stats.network_bitrate_kbps = status.rx_bitrate_kbps;
        self.stats.network_packet_loss_pct = status.packet_loss_pct;
        let frame = self.shared.video.load_full().and_then(|video| {
            if video.muted.load(Ordering::Relaxed) {
                None
            } else {
                video.frame.load_full()
            }
        });
        self.stats.codec_name = frame.as_ref().map(|_| "h264".to_owned());
        if let Some(frame) = &frame {
            if self
                .last
                .as_ref()
                .is_some_and(|last| Arc::ptr_eq(last, frame))
            {
                self.stats.frames_repeated_cadence += 1;
            } else {
                self.stats.frames_decoded += 1;
            }
        }
        self.last.clone_from(&frame);
        let mut frame = frame.or_else(|| self.standby.poll_frame(tick));
        if let Some(frame) = &mut frame {
            let frame = Arc::make_mut(frame);
            frame.sequence = tick.tick_index;
            frame.pts = tick.pts;
            self.stats.width = frame.width;
            self.stats.height = frame.height;
            self.stats.frames_presented += 1;
        }
        frame
    }

    fn telemetry(&self) -> SourceTelemetry {
        self.stats.clone()
    }

    fn shutdown(&mut self) {}
}
