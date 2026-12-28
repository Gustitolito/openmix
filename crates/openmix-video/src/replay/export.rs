use super::{
    ReplayCoordinator, ReplayHub,
    source::{Sampler, audio},
};
use crate::{
    AudioEncoderCodec, Colorimetry, CompositorOutputFrame, FfmpegCliBackend, PixelFormat,
    RecordingContainer, VideoCommand, VideoEncodeSettings, VideoEvent,
    recording::{EncodeTarget, EncoderOptions, EncoderWorker, GRACEFUL_DRAIN_TIMEOUT},
};
use crossbeam_channel::Sender;
use openmix_core::{
    FrameRate, MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, ReplayAudioMode, ReplayEvent, ReplaySlowMoMode,
    ReplayState,
};
use std::{
    fs, io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
struct Clip {
    event: ReplayEvent,
    cam: usize,
    speed: f32,
    path: PathBuf,
    fps: FrameRate,
    slow_mo_mode: ReplaySlowMoMode,
    audio_mode: ReplayAudioMode,
}
impl ReplayCoordinator {
    pub fn export_clip(
        &mut self,
        command: VideoCommand,
        state: &ReplayState,
        backend: FfmpegCliBackend,
        fps: FrameRate,
        events: Sender<VideoEvent>,
    ) {
        let VideoCommand::ExportReplayClip {
            event_id,
            camera,
            speed,
            output_path,
        } = command
        else {
            return;
        };
        let fail = |reason: &str| {
            let _ = events.try_send(VideoEvent::ReplayExportFailed {
                event_id,
                reason: reason.into(),
            });
        };
        if self.export.as_ref().is_some_and(|j| !j.is_finished()) {
            fail("export already in progress");
            return;
        }
        let Some(event) = state.events.iter().find(|e| e.id == event_id).cloned() else {
            fail("unknown replay event");
            return;
        };
        let cam = usize::from(camera);
        if !(MIN_REPLAY_SPEED..=MAX_REPLAY_SPEED).contains(&speed)
            || event.enabled_cameras.get(cam) != Some(&true)
        {
            fail("invalid replay export parameters");
            return;
        }
        let clip = Clip {
            event,
            cam,
            speed,
            path: output_path,
            fps,
            slow_mo_mode: state.config.slow_mo_mode,
            audio_mode: state.config.audio_mode,
        };
        let hub = self.hub.clone();
        self.export = Some(thread::spawn(move || {
            {
                let mut store = hub.store.lock();
                store.status.export_in_progress = true;
                store.export_pin = Some(clip.event.clone());
            }
            let result = clip.write(&hub, backend);
            let mut store = hub.store.lock();
            store.status.export_in_progress = false;
            store.export_pin = None;
            let event = match result {
                Ok(()) => {
                    store.status.last_export_path = Some(clip.path.display().to_string());
                    VideoEvent::ReplayExportFinished {
                        event_id,
                        path: clip.path,
                    }
                }
                Err(e) => {
                    store.status.last_error = Some(e.to_string());
                    VideoEvent::ReplayExportFailed {
                        event_id,
                        reason: e.to_string(),
                    }
                }
            };
            drop(store);
            let _ = events.try_send(event);
        }));
    }
}
impl Clip {
    fn write(&self, hub: &ReplayHub, backend: FfmpegCliBackend) -> io::Result<()> {
        let container = match self
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("mp4") => RecordingContainer::FragmentedMp4,
            Some("mkv") => RecordingContainer::Mkv,
            Some("mov") => RecordingContainer::Mov,
            _ => return Err(io::Error::other("expected MP4, MKV or MOV")),
        };
        // The hardware probe runs at 256x256. Smaller dimensions can fall
        // below a device's minimum even after its probe succeeded.
        let (first, _) = hub.store.lock().lanes[self.cam]
            .around(self.event.mark_in_ms)
            .ok_or_else(|| io::Error::other("empty camera lane"))?;
        let mut video = VideoEncodeSettings::default();
        if first.format.width < 256 || first.format.height < 256 {
            video.encoder = crate::EncoderPreference::Software;
        }
        let options = EncoderOptions {
            video,
            fps: self.fps,
            audio_tracks: 1,
            audio_titles: Vec::new(),
            audio_codec: AudioEncoderCodec::AacLc,
            audio_bitrate: 192,
            events: None,
        };
        fs::File::create_new(&self.path)?;
        let mut encoder = EncoderWorker::start(
            backend,
            options,
            EncodeTarget::File {
                captions: None,
                path: self.path.clone(),
                container,
            },
            8,
        );
        let result = self.render(hub, &mut encoder).and_then(|()| {
            encoder
                .finish_with_timeout(GRACEFUL_DRAIN_TIMEOUT, None)
                .map_err(io::Error::other)
        });
        drop(encoder);
        if result.is_err() {
            let _ = fs::remove_file(&self.path);
        }
        result
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        clippy::cast_possible_truncation,
        reason = "bounded positive clip times and sample offsets are rounded to whole ticks"
    )]
    fn render(&self, hub: &ReplayHub, encoder: &mut EncoderWorker) -> io::Result<()> {
        let blend = self.speed < 0.99 && self.slow_mo_mode == ReplaySlowMoMode::Blend;
        let mut sampler = Sampler::default();
        let mut n = 0u64;
        // FFmpeg can request PCM before draining the raw video pipe.
        // Keep a bounded audio lead so its input probing cannot stall video.
        let mut offset = 0u64;
        let total_frames = ((self.event.mark_out_ms - self.event.mark_in_ms) as f64 * 48.0
            / f64::from(self.speed))
        .ceil() as u64;
        loop {
            let seconds = n as f64 / self.fps.as_f64();
            let t = self.event.mark_in_ms as f64 + seconds * 1000. * f64::from(self.speed);
            if t >= self.event.mark_out_ms as f64 {
                break;
            }
            let ahead = (seconds * 48000.) as u64 + 96000;
            while offset < total_frames.min(ahead) {
                let count = (total_frames - offset).min(4800);
                let time =
                    self.event.mark_in_ms as f64 + offset as f64 * f64::from(self.speed) / 48.;
                let pcm = audio(
                    hub,
                    self.cam,
                    time,
                    self.speed,
                    self.audio_mode,
                    count as usize,
                )?;
                encoder
                    .push_audio(0, &pcm, offset)
                    .map_err(io::Error::other)?;
                offset += count;
            }
            if offset == total_frames {
                encoder.close_audio();
            }
            let (format, data) = sampler.sample(hub, self.cam, t, blend)?;
            let frame = CompositorOutputFrame::TightReadback {
                tick_id: n,
                pts_ns: (seconds * 1e9) as u64,
                frame_rate: self.fps,
                width: format.width,
                height: format.height,
                format: PixelFormat::Rgba8,
                colorimetry: Colorimetry::SRGB_FULL,
                data,
            };
            let start = Instant::now();
            while !encoder.push(frame.clone()).map_err(io::Error::other)? {
                if start.elapsed() > GRACEFUL_DRAIN_TIMEOUT {
                    return Err(io::Error::other("replay encoder timed out"));
                }
                thread::sleep(Duration::from_millis(2));
            }
            n += 1;
        }
        Ok(())
    }
}
