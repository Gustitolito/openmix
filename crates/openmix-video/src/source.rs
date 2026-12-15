use crate::{ClockTick, HwDecoderKind, VideoError, VideoFrame};
use openmix_core::{FrameRate, InputDynamicFields, InputId, InputState, SourceHealth};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceCapabilities {
    pub is_live: bool,
    pub seekable: bool,
    pub has_video: bool,
    pub has_audio: bool,
    pub supports_variable_rate: bool,
    pub is_playlist: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeekMode {
    /// Fast seek to nearest preceding IDR/keyframe (`< 25 ms` typical).
    Keyframe,
    /// Seek to preceding keyframe and decode forward silently to exact target PTS.
    Exact,
}

/// Transport and dynamic mutation commands sent to an active `VideoSource`.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceControl {
    Browser(crate::browser::BrowserCommand),
    UpdateBrowser(openmix_core::WebBrowserConfig),
    SetBrowserPreview(bool),
    Play,
    Pause,
    Restart,
    Seek {
        position_ms: u64,
        mode: SeekMode,
    },
    SetLoop(bool),
    SetPlaybackRate(f32), // clamped 0.1..=4.0
    SetMarkPoints {
        mark_in_ms: Option<u64>,
        mark_out_ms: Option<u64>,
    },
    SelectPlaylistIndex(usize),
    UpdateColor([u8; 4]),
    UpdateDynamicFields(InputDynamicFields),
    UpdateTitleConfig(openmix_core::TitleConfig),
    SetTitleOnAir(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceTelemetry {
    pub health: SourceHealth,
    pub state: InputState,
    pub width: u32,
    pub height: u32,
    pub nominal_fps: Option<FrameRate>,
    pub codec_name: Option<String>,
    pub hw_decoder: Option<HwDecoderKind>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub frames_decoded: u64,
    pub frames_presented: u64,
    pub frames_repeated_cadence: u64,
    pub frames_dropped_queue: u64,
    pub frames_dropped_cadence: u64,
    pub frames_starved: u64,
    pub av_resync_events: u64,
    pub network_rtt_ms: Option<f32>,
    pub network_bitrate_kbps: Option<u32>,
    pub network_packet_loss_pct: Option<f32>,
}

/// Trait implemented by all video / A/V input providers inside `openmix-video`.
pub trait VideoSource: Send + std::fmt::Debug {
    fn set_tally(&mut self, _program: bool, _preview: bool) {}
    fn id(&self) -> InputId;
    fn unsupported(&self, op: &'static str) -> VideoError {
        VideoError::UnsupportedSourceOperation { id: self.id(), op }
    }
    fn capabilities(&self) -> SourceCapabilities;
    fn control(&mut self, cmd: SourceControl) -> Result<(), VideoError>;
    /// Non-blocking frame pull invoked once per Master Clock tick on the coordinator thread.
    /// Applies `FramePacer` cadence/drop/hold logic and returns the `VideoFrame` for `tick`.
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>>;
    fn telemetry(&self) -> SourceTelemetry;
    /// Whether a failed live source can be reopened without operator interaction.
    fn reconnect_on_failure(&self) -> bool {
        true
    }
    fn shutdown(&mut self);
}

impl SourceCapabilities {
    pub(crate) const fn still(has_audio: bool, is_live: bool) -> Self {
        Self {
            is_live,
            seekable: false,
            has_video: true,
            has_audio,
            supports_variable_rate: false,
            is_playlist: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum OnDisconnectBehavior {
    #[default]
    HoldLastFrame,
    OutputBlack,
    OutputTransparent,
}

#[derive(Debug)]
pub(crate) struct Transport {
    pub state: InputState,
    pub position_us: u64,
    pub duration_ms: u64,
    pub mark_in_ms: Option<u64>,
    pub end_ms: Option<u64>,
    pub looping: bool,
    rate_milli: u64,
}

impl Transport {
    pub fn new(duration_ms: u64) -> Self {
        Self {
            state: InputState::Paused,
            position_us: 0,
            duration_ms,
            mark_in_ms: None,
            end_ms: None,
            looping: false,
            rate_milli: 1_000,
        }
    }

    pub fn end_us(&self) -> Option<u64> {
        let end = match (self.end_ms, self.duration_ms) {
            (Some(end), 0) | (None, end) => end,
            (Some(end), duration) => end.min(duration),
        };
        (end > 0).then(|| end.saturating_mul(1_000))
    }

    pub fn control(&mut self, cmd: &SourceControl) -> bool {
        let start_ms = self.mark_in_ms.unwrap_or(0);
        match *cmd {
            SourceControl::Play => {
                if self.state == InputState::Completed {
                    self.position_us = start_ms.saturating_mul(1_000);
                }
                self.state = InputState::Running;
            }
            SourceControl::Pause => self.state = InputState::Paused,
            SourceControl::Restart => {
                self.position_us = start_ms.saturating_mul(1_000);
                self.state = InputState::Running;
            }
            SourceControl::Seek { position_ms, .. } => {
                self.position_us = position_ms
                    .max(start_ms)
                    .saturating_mul(1_000)
                    .min(self.end_us().unwrap_or(u64::MAX));
                if self.state == InputState::Completed {
                    self.state = InputState::Paused;
                }
            }
            SourceControl::SetLoop(looping) => self.looping = looping,
            SourceControl::SetPlaybackRate(rate) => {
                if rate.is_finite() {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    {
                        self.rate_milli = (rate.clamp(0.1, 4.0) * 1_000.0).round() as u64;
                    }
                }
            }
            SourceControl::SetMarkPoints {
                mark_in_ms,
                mark_out_ms,
            } => {
                self.mark_in_ms = mark_in_ms;
                self.end_ms = mark_out_ms;
                self.position_us = self
                    .position_us
                    .max(mark_in_ms.unwrap_or(0).saturating_mul(1_000));
            }
            _ => return false,
        }
        true
    }

    pub fn advance(&mut self, dt_us: u64) -> bool {
        if self.state != InputState::Running {
            return false;
        }
        self.advance_position(dt_us);
        if let Some(end) = self.end_us()
            && self.position_us >= end
        {
            self.finish();
            return true;
        }
        false
    }

    pub fn advance_position(&mut self, dt_us: u64) {
        self.position_us = self
            .position_us
            .saturating_add(dt_us.saturating_mul(self.rate_milli) / 1_000);
    }

    pub const fn rate_milli(&self) -> u64 {
        self.rate_milli
    }

    pub fn finish(&mut self) {
        if self.looping {
            self.position_us = self.mark_in_ms.unwrap_or(0).saturating_mul(1_000);
        } else {
            self.position_us = self.end_us().unwrap_or(self.position_us);
            self.state = InputState::Completed;
        }
    }

    pub fn telemetry(&self, telemetry: &mut SourceTelemetry) {
        telemetry.position_ms = self.position_us / 1_000;
        telemetry.duration_ms = self.duration_ms;
        telemetry.state = self.state;
    }
}

impl Default for SourceTelemetry {
    fn default() -> Self {
        Self {
            health: SourceHealth::Ready,
            state: InputState::Paused,
            width: 0,
            height: 0,
            nominal_fps: None,
            codec_name: None,
            hw_decoder: None,
            position_ms: 0,
            duration_ms: 0,
            frames_decoded: 0,
            frames_presented: 0,
            frames_repeated_cadence: 0,
            frames_dropped_queue: 0,
            frames_dropped_cadence: 0,
            frames_starved: 0,
            av_resync_events: 0,
            network_rtt_ms: None,
            network_bitrate_kbps: None,
            network_packet_loss_pct: None,
        }
    }
}
