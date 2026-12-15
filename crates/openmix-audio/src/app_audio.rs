#![forbid(unsafe_code)]
use crate::{AudioError, AudioInputProducer};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioApplicationInfo {
    pub pid: u32,
    pub process_name: String,
    pub window_title: Option<String>,
    pub has_active_audio_session: bool,
    pub backend: String,
}
pub use openmix_core::AppAudioTarget as AppAudioCaptureSpec;
#[must_use]
pub fn enumerate_audio_applications() -> Vec<AudioApplicationInfo> {
    #[cfg(all(windows, feature = "wasapi-backend"))]
    {
        crate::wasapi_process::enumerate()
    }
    #[cfg(target_os = "linux")]
    {
        crate::pipewire_app::enumerate()
    }
    #[cfg(not(any(target_os = "linux", all(windows, feature = "wasapi-backend"))))]
    {
        vec![]
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn application_audio_enumeration_is_empty_on_macos() {
    assert_eq!(enumerate_audio_applications(), []);
}
#[cfg(any(target_os = "linux", all(windows, feature = "wasapi-backend")))]
pub(crate) fn score(
    spec: &AppAudioCaptureSpec,
    app: &AudioApplicationInfo,
) -> Option<(bool, bool, bool)> {
    (app.process_name.eq_ignore_ascii_case(&spec.process_name)
        || (spec.process_name.is_empty() && spec.pid == Some(app.pid)))
    .then_some((
        Some(app.pid) == spec.pid,
        spec.window_title.is_some() && app.window_title == spec.window_title,
        app.has_active_audio_session,
    ))
}
#[derive(Debug)]
pub struct AppAudioCaptureSource {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl AppAudioCaptureSource {
    pub fn start(
        mut producer: AudioInputProducer,
        spec: AppAudioCaptureSpec,
    ) -> Result<Self, AudioError> {
        if producer.channels() != 2 {
            return Err(AudioError::InvalidParameter {
                field: "channels",
                detail: "application capture requires stereo".into(),
            });
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::Builder::new()
            .name("openmix-app-audio".into())
            .spawn(move || {
                let mut next = Instant::now();
                while !flag.load(Ordering::Acquire) {
                    let _ = &spec;
                    #[cfg(all(windows, feature = "wasapi-backend"))]
                    let _ = crate::wasapi_process::capture(&mut producer, &spec, &flag);
                    #[cfg(target_os = "linux")]
                    crate::pipewire_app::capture(&mut producer, &spec, &flag);
                    next = next.max(Instant::now());
                    for _ in 0..50 {
                        if flag.load(Ordering::Acquire) {
                            return;
                        }
                        push_silence(&mut producer);
                        next += Duration::from_millis(10);
                        thread::park_timeout(next.saturating_duration_since(Instant::now()));
                    }
                }
            })
            .map_err(|e| AudioError::BackendUnavailable(e.to_string()))?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}
impl Drop for AppAudioCaptureSource {
    fn drop(&mut self) {
        self.stop();
    }
}
pub(crate) fn push_silence(producer: &mut AudioInputProducer) {
    let mut remaining = producer.sample_rate() as usize / 100;
    while remaining != 0 {
        let frames = remaining.min(480);
        producer.push_interleaved(&[0.0; 960][..frames * 2]);
        remaining -= frames;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clocked_silence() {
        let (mut input, producer) =
            crate::pcm::Ingest::pair(openmix_core::InputId::new(), 48000, 2, 48000, false);
        let mut s = AppAudioCaptureSource::start(
            producer,
            AppAudioCaptureSpec {
                process_name: "openmix-nonexistent-52974".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while input.queued_frames() < 960 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        s.stop();
        s.stop();
        input.begin();
        assert!(input.queued_frames() >= 960);
        for _ in 0..960 {
            assert_eq!(&input.tick()[..2], &[0.0, 0.0]);
        }
        assert_eq!(input.underruns, 0);
    }
    #[cfg(all(windows, feature = "wasapi-backend"))]
    #[test]
    fn discovery() {
        assert!(
            enumerate_audio_applications()
                .iter()
                .any(|a| a.pid == std::process::id())
        );
    }
}
