#![forbid(unsafe_code)]
pub mod convert;
pub mod shm;
#[cfg(target_os = "linux")]
pub use crate::v4l2;
pub use crate::windows_registration;
use crate::{
    CompositorOutputFrame, ExternalOutputBackend, ExternalOutputConfig, PixelFormat, VideoError,
    VideoSink,
};
use convert::{CameraFormat, convert};
use parking_lot::Mutex;
use shm::{CameraFrameInfo, VirtualCameraShmWriter};
use std::sync::Arc;
const BACKEND_NAME: &str = if cfg!(target_os = "macos") {
    "macos-mjpeg-bridge"
} else {
    "OpenMix Virtual Camera"
};

#[derive(Debug, Clone)]
pub struct VirtualCameraRuntimeSnapshot {
    pub name: String,
    pub backend: &'static str,
    pub active: bool,
    pub frames_sent: u64,
    pub last_error: Option<String>,
}

impl Default for VirtualCameraRuntimeSnapshot {
    fn default() -> Self {
        Self {
            name: String::new(),
            backend: BACKEND_NAME,
            active: false,
            frames_sent: 0,
            last_error: None,
        }
    }
}
#[derive(Default, Debug)]
struct State {
    status: VirtualCameraRuntimeSnapshot,
    latest: Option<(u64, CompositorOutputFrame)>,
}
#[derive(Default, Debug, Clone)]
pub struct NativeVirtualCameraBackend {
    state: Arc<Mutex<State>>,
    suffix: String,
}
impl NativeVirtualCameraBackend {
    #[must_use]
    pub fn named(suffix: String) -> Self {
        Self {
            suffix,
            ..Self::default()
        }
    }
    #[must_use]
    pub fn snapshot(&self) -> VirtualCameraRuntimeSnapshot {
        self.state.lock().status.clone()
    }
    #[must_use]
    pub fn latest_frame_sequence(&self) -> Option<u64> {
        self.state
            .lock()
            .latest
            .as_ref()
            .map(|(sequence, _)| *sequence)
    }

    #[must_use]
    pub fn latest_jpeg_frame(&self) -> Option<(u64, Arc<[u8]>)> {
        self.latest_jpeg_frame_after(None)
    }

    #[must_use]
    pub fn latest_jpeg_frame_after(&self, after: Option<u64>) -> Option<(u64, Arc<[u8]>)> {
        let (seq, frame) = self.state.lock().latest.clone()?;
        if Some(seq) == after {
            return None;
        }
        let (w, h, fmt) = frame.geometry();
        let mut data = vec![];
        frame.write_tight(&mut data).ok()?;
        let mut rgb = vec![];
        convert(&data, w, h, fmt, CameraFormat::Rgb24, &mut rgb).ok()?;
        let mut out = vec![];
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
            .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .ok()?;
        Some((seq, out.into()))
    }
}
#[derive(Debug)]
struct Sink {
    backend: NativeVirtualCameraBackend,
    writer: VirtualCameraShmWriter,
    tight: Vec<u8>,
    pixels: Vec<u8>,
    format: CameraFormat,
    #[cfg(target_os = "linux")]
    device: Option<v4l2::Output>,
}
fn error(reason: String) -> VideoError {
    VideoError::BackendUnavailable {
        backend: BACKEND_NAME,
        reason,
    }
}
impl ExternalOutputBackend for NativeVirtualCameraBackend {
    fn open_output(&self, c: &ExternalOutputConfig) -> Result<Box<dyn VideoSink>, VideoError> {
        let writer = VirtualCameraShmWriter::named(&self.suffix).map_err(error)?;
        let format = match c.pixel_format {
            PixelFormat::Nv12 => CameraFormat::Nv12,
            PixelFormat::Yuy2 => CameraFormat::Yuy2,
            _ => CameraFormat::Bgra8,
        };
        #[cfg(target_os = "linux")]
        let device = if self.suffix.is_empty() {
            v4l2::Output::select(&c.device_or_target_name).map_err(|e| error(e.to_string()))?
        } else {
            None
        };
        self.state.lock().status = VirtualCameraRuntimeSnapshot {
            name: c.device_or_target_name.clone(),
            active: true,
            ..Default::default()
        };
        Ok(Box::new(Sink {
            backend: self.clone(),
            writer,
            tight: vec![],
            pixels: vec![],
            format,
            #[cfg(target_os = "linux")]
            device,
        }))
    }
}
impl Sink {
    fn send(&mut self, frame: &CompositorOutputFrame) -> Result<u64, VideoError> {
        let (width, height, input) = frame.geometry();
        let (fps_num, fps_den) = match frame {
            CompositorOutputFrame::TightReadback { frame_rate, .. } => {
                (frame_rate.num, frame_rate.den)
            }
            CompositorOutputFrame::Pooled(f) => (
                u32::try_from(f.duration.den).unwrap_or(30).max(1),
                u32::try_from(f.duration.num).unwrap_or(1).max(1),
            ),
        };
        #[cfg(target_os = "linux")]
        if let Some(dev) = &mut self.device {
            self.format = dev
                .configure(width, height, self.format)
                .map_err(|e| error(e.to_string()))?;
        }
        let data = match frame {
            CompositorOutputFrame::TightReadback { data, .. } => data.as_ref(),
            CompositorOutputFrame::Pooled(_) => {
                self.tight.clear();
                frame
                    .write_tight(&mut self.tight)
                    .map_err(|e| error(e.to_string()))?;
                &self.tight
            }
        };
        convert(data, width, height, input, self.format, &mut self.pixels)
            .map_err(|e| error(e.to_string()))?;
        #[cfg(target_os = "linux")]
        if let Some(dev) = &mut self.device {
            dev.write(&self.pixels).map_err(|e| error(e.to_string()))?;
        }
        self.writer
            .write(
                CameraFrameInfo {
                    width,
                    height,
                    fps_num,
                    fps_den,
                    pixel_format: self.format,
                },
                &self.pixels,
            )
            .map_err(error)
    }
}
impl VideoSink for Sink {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }
    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError> {
        let result = self.send(&frame);
        let mut state = self.backend.state.lock();
        state.status.last_error = result.as_ref().err().map(ToString::to_string);
        let seq = result?;
        state.status.frames_sent += 1;
        state.latest = Some((seq, frame));
        Ok(())
    }
    fn push_audio_interleaved(&mut self, _: &[f32], _: u32, _: u64) -> Result<(), VideoError> {
        Ok(())
    }
    fn finalize_and_stop(&mut self) -> Result<(), VideoError> {
        let mut s = self.backend.state.lock();
        s.status.active = false;
        s.latest = None;
        Ok(())
    }
}
impl Drop for Sink {
    fn drop(&mut self) {
        let _ = self.finalize_and_stop();
    }
}
