use crate::{ClockTick, HwDecoderKind, VideoError, VideoFrame};
use openmix_core::{
    FrameRate, InputDynamicFields, InputId, InputState, PlaylistEntry, SkipSegment, SourceHealth,
    TrimPosition, TrimView,
};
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
    SetTrim {
        mark_in_ms: Option<u64>,
        mark_out_ms: Option<u64>,
        skip_segments: Vec<SkipSegment>,
    },
    SelectPlaylistIndex(usize),
    UpdatePlaylistItems(Vec<PlaylistEntry>),
    UpdateColor([u8; 4]),
    UpdateDynamicFields(InputDynamicFields),
    UpdateTitleConfig(openmix_core::TitleConfig),
    SetTitleOnAir(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceTelemetry {
    pub playlist_index: Option<usize>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransportBoundary {
    None,
    Skip { start_us: u64, resume_us: u64 },
    End { at_us: u64 },
}

impl TransportBoundary {
    pub const fn stop_us(self) -> Option<u64> {
        match self {
            Self::None => None,
            Self::Skip { start_us, .. } => Some(start_us),
            Self::End { at_us } => Some(at_us),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransportAdvance {
    Continue,
    Skipped,
    Looped,
    Completed,
}

#[derive(Debug)]
pub(crate) struct Transport {
    pub state: InputState,
    pub position_us: u64,
    pub duration_ms: u64,
    pub mark_in_ms: Option<u64>,
    pub end_ms: Option<u64>,
    pub skip_segments: Vec<SkipSegment>,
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
            skip_segments: Vec::new(),
            looping: false,
            rate_milli: 1_000,
        }
    }

    pub fn trim_view(&self) -> TrimView<'_> {
        TrimView {
            mark_in_ms: self.mark_in_ms,
            mark_out_ms: self.end_ms,
            skip_segments: &self.skip_segments,
            cues: &[],
        }
    }

    pub fn has_active_trim(&self) -> bool {
        self.mark_in_ms.is_some() || self.end_ms.is_some() || !self.skip_segments.is_empty()
    }

    pub fn bounds_us(&self) -> (u64, Option<u64>) {
        let (in_ms, out_ms) = self.trim_view().bounds(self.duration_ms);
        (
            in_ms.saturating_mul(1_000),
            (out_ms > 0).then(|| out_ms.saturating_mul(1_000)),
        )
    }

    pub fn end_us(&self) -> Option<u64> {
        self.bounds_us().1
    }

    pub fn start_position_us(&self) -> Option<u64> {
        match self.trim_view().start_position(self.duration_ms) {
            TrimPosition::At(ms) => Some(ms.saturating_mul(1_000)),
            TrimPosition::End => None,
        }
    }

    pub fn resolve_position_us(&self, position_us: u64) -> Option<u64> {
        let (in_us, out_us) = self.bounds_us();
        let mut pos = position_us.max(in_us);
        for skip in &self.skip_segments {
            let start = skip.start_ms.saturating_mul(1_000);
            if pos < start {
                break;
            }
            pos = pos.max(skip.end_ms.saturating_mul(1_000));
        }
        if out_us.is_some_and(|end| pos >= end) {
            None
        } else {
            Some(pos)
        }
    }

    pub fn is_playable_us(&self, position_us: u64) -> bool {
        let (in_us, out_us) = self.bounds_us();
        if position_us < in_us || out_us.is_some_and(|end| position_us >= end) {
            return false;
        }
        !self.skip_segments.iter().any(|s| {
            let start = s.start_ms.saturating_mul(1_000);
            let end = s.end_ms.saturating_mul(1_000);
            start < end && position_us >= start && position_us < end
        })
    }

    pub fn next_boundary_us(&self, from_us: u64) -> TransportBoundary {
        let (_, out_us) = self.bounds_us();
        let next_skip = self
            .skip_segments
            .iter()
            .filter_map(|s| {
                let start = s.start_ms.saturating_mul(1_000);
                let end = s.end_ms.saturating_mul(1_000);
                (start < end && start >= from_us).then_some((start, end))
            })
            .min_by_key(|&(start, _)| start);
        if let Some((start_us, end_us)) = next_skip
            && out_us.is_none_or(|end| start_us < end)
        {
            return match self.resolve_position_us(end_us) {
                Some(resume_us) => TransportBoundary::Skip {
                    start_us,
                    resume_us,
                },
                None => TransportBoundary::End { at_us: start_us },
            };
        }
        match out_us {
            Some(at_us) => TransportBoundary::End { at_us },
            None => TransportBoundary::None,
        }
    }

    pub fn control(&mut self, cmd: &SourceControl) -> bool {
        match cmd {
            SourceControl::Play => {
                let at_end = self.end_us().is_some_and(|end| self.position_us >= end);
                if self.state == InputState::Completed || at_end {
                    self.start_from_beginning();
                } else if let Some(resolved) = self.resolve_position_us(self.position_us) {
                    self.position_us = resolved;
                    self.state = InputState::Running;
                } else {
                    self.position_us = self.end_us().unwrap_or(self.position_us);
                    self.state = InputState::Completed;
                }
            }
            SourceControl::Pause => self.state = InputState::Paused,
            SourceControl::Restart => self.start_from_beginning(),
            SourceControl::Seek { position_ms, .. } => {
                let target_us = position_ms.saturating_mul(1_000);
                if let Some(resolved) = self.resolve_position_us(target_us) {
                    self.position_us = resolved;
                    if self.state == InputState::Completed {
                        self.state = InputState::Paused;
                    }
                } else {
                    self.position_us = self.end_us().unwrap_or(target_us);
                    if self.state == InputState::Running {
                        self.finish();
                    }
                }
            }
            SourceControl::SetLoop(looping) => self.looping = *looping,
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
                self.mark_in_ms = *mark_in_ms;
                self.end_ms = *mark_out_ms;
                self.clamp_after_trim_edit();
            }
            SourceControl::SetTrim {
                mark_in_ms,
                mark_out_ms,
                skip_segments,
            } => {
                self.mark_in_ms = *mark_in_ms;
                self.end_ms = *mark_out_ms;
                self.skip_segments = normalized_skips(skip_segments);
                self.clamp_after_trim_edit();
            }
            _ => return false,
        }
        true
    }

    fn start_from_beginning(&mut self) {
        if let Some(start) = self.start_position_us() {
            self.position_us = start;
            self.state = InputState::Running;
        } else {
            self.position_us = self.end_us().unwrap_or(self.position_us);
            self.state = InputState::Completed;
        }
    }

    fn clamp_after_trim_edit(&mut self) {
        match self.resolve_position_us(self.position_us) {
            Some(resolved) => self.position_us = resolved,
            None => {
                if self.state == InputState::Running {
                    self.finish();
                } else {
                    self.position_us = self.end_us().unwrap_or(self.position_us);
                }
            }
        }
    }

    pub fn advance(&mut self, dt_us: u64) -> bool {
        matches!(
            self.advance_step(dt_us),
            TransportAdvance::Looped | TransportAdvance::Completed
        )
    }

    pub fn advance_step(&mut self, dt_us: u64) -> TransportAdvance {
        if self.state != InputState::Running {
            return TransportAdvance::Continue;
        }
        let (in_us, out_us) = self.bounds_us();
        let mut pos = self.position_us.max(in_us);
        let mut left = dt_us.saturating_mul(self.rate_milli) / 1_000;
        let mut advance = TransportAdvance::Continue;
        // Match TrimView::advance at decoder clock precision: only playable gaps cost time.
        for skip in &self.skip_segments {
            let end = skip.end_ms.saturating_mul(1_000);
            if end <= pos {
                continue;
            }
            let gap = skip.start_ms.saturating_mul(1_000).saturating_sub(pos);
            if gap > left {
                break;
            }
            left -= gap;
            pos = end;
            advance = TransportAdvance::Skipped;
        }
        let next = pos.saturating_add(left);
        if out_us.is_some_and(|end| next >= end) {
            return self.finish();
        }
        self.position_us = next;
        advance
    }

    pub fn advance_position(&mut self, dt_us: u64) {
        self.position_us = self
            .position_us
            .saturating_add(dt_us.saturating_mul(self.rate_milli) / 1_000);
    }

    pub const fn rate_milli(&self) -> u64 {
        self.rate_milli
    }

    pub fn finish(&mut self) -> TransportAdvance {
        if self.looping
            && let Some(start) = self.start_position_us()
        {
            self.position_us = start;
            TransportAdvance::Looped
        } else {
            self.position_us = self.end_us().unwrap_or(self.position_us);
            self.state = InputState::Completed;
            TransportAdvance::Completed
        }
    }

    pub fn telemetry(&self, telemetry: &mut SourceTelemetry) {
        telemetry.position_ms = self.position_us / 1_000;
        telemetry.duration_ms = self.duration_ms;
        telemetry.state = self.state;
    }
}

fn normalized_skips(skips: &[SkipSegment]) -> Vec<SkipSegment> {
    let mut out: Vec<_> = skips
        .iter()
        .filter(|s| s.start_ms < s.end_ms)
        .cloned()
        .collect();
    out.sort_by_key(|s| (s.start_ms, s.end_ms));
    out
}

impl Default for SourceTelemetry {
    fn default() -> Self {
        Self {
            health: SourceHealth::Ready,
            playlist_index: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn skip(start_ms: u64, end_ms: u64) -> SkipSegment {
        SkipSegment {
            start_ms,
            end_ms,
            label: None,
        }
    }

    #[test]
    fn transport_trim_chains_skips_seeks_loops_and_clamps_stale_bounds() {
        let mut transport = Transport::new(1_000);
        assert!(transport.control(&SourceControl::SetTrim {
            mark_in_ms: Some(100),
            mark_out_ms: Some(900),
            skip_segments: vec![
                skip(100, 200),
                skip(200, 300),
                skip(500, 520),
                skip(800, 900)
            ],
        }));
        assert_eq!(transport.position_us, 300_000);
        assert!(transport.has_active_trim());
        assert!(!transport.is_playable_us(150_000));
        assert!(transport.is_playable_us(300_000));
        assert!(!transport.is_playable_us(510_000));
        assert!(!transport.is_playable_us(800_000));

        // Seeking into a skip snaps forward to skip.end_ms.
        assert!(transport.control(&SourceControl::Seek {
            position_ms: 505,
            mode: SeekMode::Exact,
        }));
        assert_eq!(transport.position_us, 520_000);

        // Restart starts at first non-skipped ms >= mark_in_ms.
        assert!(transport.control(&SourceControl::Restart));
        assert_eq!(transport.state, InputState::Running);
        assert_eq!(transport.position_us, 300_000);

        // Advance cleanly up to before [500, 520), then step across the 20 ms skip with a wider 40 ms tick.
        assert_eq!(transport.advance_step(190_000), TransportAdvance::Continue);
        assert_eq!(transport.position_us, 490_000);
        assert_eq!(transport.advance_step(40_000), TransportAdvance::Skipped);
        assert_eq!(transport.position_us, 550_000);

        // Trailing skip [800, 900) ends at mark_out_ms so entering 800 completes immediately.
        assert_eq!(transport.advance_step(240_000), TransportAdvance::Continue);
        assert_eq!(transport.position_us, 790_000);
        assert_eq!(transport.advance_step(20_000), TransportAdvance::Completed);
        assert_eq!(transport.state, InputState::Completed);
        assert_eq!(transport.position_us, 900_000);

        // Loop wraps to first non-skipped ms >= mark_in_ms.
        assert!(transport.control(&SourceControl::SetLoop(true)));
        assert!(transport.control(&SourceControl::Play));
        assert_eq!(transport.position_us, 300_000);
        assert_eq!(transport.advance_step(250_000), TransportAdvance::Skipped);
        assert_eq!(transport.position_us, 570_000);
        assert_eq!(transport.advance_step(300_000), TransportAdvance::Looped);
        assert_eq!(transport.state, InputState::Running);
        assert_eq!(transport.position_us, 300_000);

        // Live trim edit only clamps if current position falls outside or into a new skip.
        assert!(transport.control(&SourceControl::SetTrim {
            mark_in_ms: Some(100),
            mark_out_ms: Some(900),
            skip_segments: vec![skip(600, 700)],
        }));
        assert_eq!(transport.position_us, 300_000);
        assert!(transport.control(&SourceControl::SetTrim {
            mark_in_ms: Some(100),
            mark_out_ms: Some(900),
            skip_segments: vec![skip(250, 450)],
        }));
        assert_eq!(transport.position_us, 450_000);

        // Stale bounds from relinking to a shorter asset never stall or panic.
        let mut short = Transport::new(500);
        assert!(short.control(&SourceControl::SetLoop(true)));
        assert!(short.control(&SourceControl::SetTrim {
            mark_in_ms: Some(1_000),
            mark_out_ms: Some(2_000),
            skip_segments: vec![skip(0, 600)],
        }));
        assert!(short.control(&SourceControl::Play));
        assert_eq!(short.state, InputState::Completed);
        assert_eq!(short.position_us, 500_000);
    }

    #[test]
    fn transport_skip_traversal_matches_core_and_split_ticks() {
        for (parts, expected) in [
            (vec![10_000, 30_000], 550_000),
            (vec![9_500, 500, 30_500], 550_500),
            (vec![10_000, 40_000, 10_000, 15_000], 670_000),
        ] {
            let mut whole = Transport::new(1_000);
            whole.state = InputState::Running;
            whole.position_us = 490_000;
            whole.skip_segments = vec![skip(500, 520), skip(560, 600), skip(600, 645)];
            let mut split = Transport::new(1_000);
            split.state = whole.state;
            split.position_us = whole.position_us;
            split.skip_segments.clone_from(&whole.skip_segments);

            let elapsed = parts.iter().sum::<u64>();
            let core = whole.trim_view().advance(490, elapsed / 1_000, 1_000);
            assert_eq!(core, TrimPosition::At(expected / 1_000));
            assert_eq!(whole.advance_step(elapsed), TransportAdvance::Skipped);
            for part in parts {
                split.advance_step(part);
            }
            assert_eq!(whole.position_us, expected);
            assert_eq!(split.position_us, expected);
        }
    }
}
