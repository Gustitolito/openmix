//! Fractional sampling shared by the source worker and offline clip export.
use super::{
    Feedback, ReplayHub,
    codec::{Format, blend_rgba_frames},
    quad::Quad,
    storage::Entry,
};
use crate::{
    AlphaMode, AudioIngestStream, ClockTick, Colorimetry, FrameBufferPool, FrameInfo, PixelFormat,
    Rational, SourceCapabilities, SourceControl, SourceTelemetry, SyntheticSource, VideoError,
    VideoFrame, VideoSource,
};
use openmix_core::{
    InputId, InputState, ProductionSettings, ReplayAudioMode, ReplayChannel, ReplaySlowMoMode,
};
use std::{collections::VecDeque, io, sync::Arc};
#[derive(Debug, Default)]
pub(super) struct Sampler {
    cache: VecDeque<(usize, u64, Arc<[u8]>)>,
    pub decodes: u64,
}
impl Sampler {
    fn decode(&mut self, cam: usize, e: &Entry) -> io::Result<Arc<[u8]>> {
        if let Some((_, _, data)) = self.cache.iter().find(|(c, t, _)| *c == cam && *t == e.ms) {
            return Ok(data.clone());
        }
        let data: Arc<[u8]> = e.decode()?.into();
        self.decodes += 1;
        if self.cache.len() == 2 {
            self.cache.pop_front();
        }
        self.cache.push_back((cam, e.ms, data.clone()));
        Ok(data)
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "production timestamps fit in 53 bits and nonnegative fractional positions are floored for lookup"
    )]
    pub fn sample(
        &mut self,
        hub: &ReplayHub,
        cam: usize,
        t: f64,
        blend: bool,
    ) -> io::Result<(Format, Arc<[u8]>)> {
        let (a, b) = hub.store.lock().lanes[cam]
            .around(t as u64)
            .ok_or_else(|| io::Error::other("no buffered replay frame"))?;
        if let Some(b) = b
            && b.ms > a.ms
            && t > a.ms as f64
        {
            let alpha = (t - a.ms as f64) / (b.ms - a.ms) as f64;
            if blend && a.format == b.format {
                let left = self.decode(cam, &a)?;
                let right = self.decode(cam, &b)?;
                let mut dst = vec![0; left.len()];
                blend_rgba_frames(&left, &right, alpha, &mut dst);
                return Ok((a.format, dst.into()));
            }
            if alpha >= 0.5 {
                return Ok((b.format, self.decode(cam, &b)?));
            }
        }
        Ok((a.format, self.decode(cam, &a)?))
    }
}
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "production timestamps fit in 53 bits and nonnegative fractional positions are floored for lookup"
)]
pub(super) fn audio(
    hub: &ReplayHub,
    cam: usize,
    t: f64,
    speed: f32,
    mode: ReplayAudioMode,
    count: usize,
) -> io::Result<Vec<f32>> {
    let mut out = vec![0.; count * 2];
    if mode == ReplayAudioMode::Muted || (mode == ReplayAudioMode::MuteInSlowMo && speed < 0.99) {
        return Ok(out);
    }
    let end = t + count as f64 * f64::from(speed) / 48.;
    let chunks = hub.store.lock().lanes[cam].audio(t as u64, end.ceil() as u64 + 1);
    let mut samples = Vec::new();
    for chunk in chunks {
        samples.push((chunk.ms as f64, chunk.pcm()?));
    }
    let mut i = 0;
    for (j, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let pos = t + j as f64 * f64::from(speed) / 48.;
        while samples.get(i + 1).is_some_and(|(ms, _)| *ms <= pos) {
            i += 1;
        }
        let Some((ms, pcm)) = samples.get(i) else {
            break;
        };
        if pos < *ms {
            continue;
        }
        let offset = (pos - ms) * 48.;
        let k = offset as usize * 2;
        for (channel, dst) in pair.iter_mut().enumerate() {
            if let Some(a) = pcm.get(k + channel) {
                let b = pcm
                    .get(k + channel + 2)
                    .or_else(|| samples.get(i + 1)?.1.get(channel))
                    .unwrap_or(a);
                *dst = (b - a).mul_add(offset.fract() as f32, *a);
            }
        }
    }
    Ok(out)
}
#[derive(Debug)]
pub(crate) struct ReplaySource {
    hub: Arc<ReplayHub>,
    channel: usize,
    standby: SyntheticSource,
    pool: Arc<FrameBufferPool>,
    stream: Option<Box<dyn AudioIngestStream>>,
    stats: SourceTelemetry,
    sampler: Sampler,
    playhead_ms: f64,
    seq: Option<u64>,
    ended: bool,
    extent: (u32, u32),
    quad: Option<Quad>,
}
impl ReplaySource {
    pub fn new(
        id: InputId,
        channel: ReplayChannel,
        hub: Arc<ReplayHub>,
        pool: Arc<FrameBufferPool>,
        production: ProductionSettings,
        stream: Option<Box<dyn AudioIngestStream>>,
    ) -> Self {
        let extent = (production.width, production.height);
        Self {
            hub,
            channel: channel.index(),
            standby: SyntheticSource::color(id, production, pool.clone(), [16, 19, 24, 255]),
            pool,
            stream,
            stats: SourceTelemetry::default(),
            sampler: Sampler::default(),
            playhead_ms: 0.,
            seq: None,
            ended: false,
            extent,
            quad: None,
        }
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "production timestamps fit in 53 bits and nonnegative fractional positions are floored for lookup"
    )]
    fn advance(&mut self, tick: ClockTick, state: &openmix_core::ReplayState) -> bool {
        let c = &state.channels[self.channel];
        let cam = usize::from(c.active_camera);
        let changed = self.seq.replace(c.transport_seq) != Some(c.transport_seq);
        if changed {
            self.ended = false;
            if let Some(stream) = &mut self.stream {
                stream.flush();
            }
            self.playhead_ms = if c.pending_step_frames == 0 {
                c.position_ms
            } else {
                let base = if self.stats.frames_presented > 0 {
                    self.stats.position_ms
                } else {
                    c.position_ms
                };
                self.hub.store.lock().lanes[cam].step(base, c.pending_step_frames)
            } as f64;
        }
        let end = self.hub.store.lock().status.buffer_end_ms;
        if c.live_follow {
            self.playhead_ms = end as f64;
        } else if c.playing && !changed && !self.ended {
            self.playhead_ms += tick.dt_us as f64 / 1000. * f64::from(c.speed);
        }
        self.playhead_ms = self.playhead_ms.min(end as f64);
        let mut completed = false;
        if c.playing
            && !self.ended
            && let Some(event) = state
                .events
                .iter()
                .find(|e| Some(e.id) == c.active_event_id)
            && self.playhead_ms >= event.mark_out_ms as f64
        {
            if c.looping && c.active_playlist_bank.is_none() {
                self.playhead_ms = event.mark_in_ms as f64;
            } else {
                self.playhead_ms = event.mark_out_ms as f64;
                self.ended = true;
                completed = true;
            }
        }
        let playing = c.playing && !self.ended;
        self.stats.position_ms = self.playhead_ms as u64;
        self.stats.duration_ms = end;
        self.stats.state = if playing {
            InputState::Running
        } else {
            InputState::Paused
        };
        {
            let mut f = self.hub.feedback[self.channel].lock();
            *f = Feedback {
                ms: self.stats.position_ms,
                seq: c.transport_seq,
                complete: completed || (self.ended && f.complete && f.seq == c.transport_seq),
            };
        }
        playing
    }

    fn render(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        let state = self.hub.state.load_full();
        let playing = self.advance(tick, &state);
        let c = &state.channels[self.channel];
        let cam = usize::from(c.active_camera);
        let blend =
            playing && c.speed < 0.99 && state.config.slow_mo_mode == ReplaySlowMoMode::Blend;

        if playing
            && let Some(stream) = &mut self.stream
            && let Ok(pcm) = audio(
                &self.hub,
                cam,
                self.playhead_ms,
                c.speed,
                state.config.audio_mode,
                super::audio_frames(tick),
            )
        {
            stream.push_interleaved(&pcm);
        }
        if c.quad_view {
            let frame = self.render_quad(tick, &state, blend)?;
            self.hub.source_quads[self.channel].store(Some(frame.clone()));
            self.stats.width = frame.width;
            self.stats.height = frame.height;
            self.stats.frames_presented += 1;
            return Some(frame);
        }
        self.hub.source_quads[self.channel].store(None);
        let (fmt, pixels) = self
            .sampler
            .sample(&self.hub, cam, self.playhead_ms, blend)
            .ok()?;
        self.stats.frames_decoded = self.sampler.decodes;
        self.stats.width = fmt.width;
        self.stats.height = fmt.height;
        self.stats.frames_presented += 1;
        self.present(tick, fmt, &pixels)
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "production timestamps fit in 53 bits"
    )]
    pub(super) fn monitor_quad(
        &mut self,
        tick: ClockTick,
        follow_source: bool,
    ) -> Option<Arc<VideoFrame>> {
        let state = self.hub.state.load_full();
        let channel = &state.channels[self.channel];
        let feedback = *self.hub.feedback[self.channel].lock();
        if follow_source {
            self.playhead_ms = if feedback.seq == channel.transport_seq {
                feedback.ms
            } else {
                channel.position_ms
            } as f64;
        } else {
            self.advance(tick, &state);
        }
        let blend = channel.playing
            && channel.speed < 0.99
            && state.config.slow_mo_mode == ReplaySlowMoMode::Blend;
        self.render_quad(tick, &state, blend)
    }

    fn render_quad(
        &mut self,
        tick: ClockTick,
        state: &openmix_core::ReplayState,
        blend: bool,
    ) -> Option<Arc<VideoFrame>> {
        let (width, height) = self.extent;
        let id = self.standby.id();
        let pixels = self
            .quad
            .get_or_insert_with(|| Quad::new(width, height))
            .render(
                &self.hub,
                state.config.camera_inputs.map(|input| input.is_some()),
                self.playhead_ms,
                usize::from(state.channels[self.channel].active_camera),
                blend,
            )?;
        Self::present_pixels(&self.pool, id, tick, width, height, pixels)
    }

    fn present(&self, tick: ClockTick, fmt: Format, pixels: &[u8]) -> Option<Arc<VideoFrame>> {
        Self::present_pixels(&self.pool, self.id(), tick, fmt.width, fmt.height, pixels)
    }

    fn present_pixels(
        pool: &FrameBufferPool,
        id: InputId,
        tick: ClockTick,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Option<Arc<VideoFrame>> {
        pool.render_frame(
            FrameInfo {
                source_id: Some(id),
                sequence: tick.tick_index,
                pts: tick.pts,
                duration: Rational::ZERO,
                width,
                height,
                format: PixelFormat::Rgba8,
                colorimetry: Colorimetry::SRGB_FULL,
                alpha: AlphaMode::Opaque,
            },
            |p| {
                p.read_tight(pixels)
                    .map_err(|_| VideoError::EngineDisconnected)
            },
        )
        .ok()
    }
}
impl VideoSource for ReplaySource {
    fn id(&self) -> InputId {
        self.standby.id()
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            seekable: true,
            supports_variable_rate: true,
            ..SourceCapabilities::still(true, true)
        }
    }
    fn control(&mut self, _: SourceControl) -> Result<(), VideoError> {
        Ok(())
    }
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        self.render(tick).or_else(|| {
            if self.hub.state.load().channels[self.channel].quad_view {
                self.hub.source_quads[self.channel].load_full()
            } else {
                self.standby.poll_frame(tick)
            }
        })
    }
    fn telemetry(&self) -> SourceTelemetry {
        self.stats.clone()
    }
    fn shutdown(&mut self) {
        self.stream = None;
    }
}
