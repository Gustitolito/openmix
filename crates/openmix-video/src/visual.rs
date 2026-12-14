use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use openmix_core::{FrameRate, InputId, InputState};

use crate::{
    AlphaMode, ClockTick, Colorimetry, FrameBufferPool, FrameInfo, PixelFormat, Rational,
    SourceCapabilities, SourceControl, SourceTelemetry, VideoError, VideoFrame, VideoSource,
    source::Transport, synthetic::ZERO_PTS,
};

#[derive(Debug)]
pub struct StillImageSource {
    id: InputId,
    frame: Option<Arc<VideoFrame>>,
}

impl StillImageSource {
    pub fn open(id: InputId, path: &Path, pool: &FrameBufferPool) -> Result<Self, VideoError> {
        let image = image::open(path).map_err(|_| image_error(path))?;
        Self::from_image(id, &image.to_rgba8(), pool)
    }

    pub fn from_bytes(
        id: InputId,
        bytes: &[u8],
        pool: &FrameBufferPool,
    ) -> Result<Self, VideoError> {
        let image =
            image::load_from_memory(bytes).map_err(|_| image_error(Path::new("<memory>")))?;
        Self::from_image(id, &image.to_rgba8(), pool)
    }

    fn from_image(
        id: InputId,
        image: &image::RgbaImage,
        pool: &FrameBufferPool,
    ) -> Result<Self, VideoError> {
        let frame = rgba_frame(
            pool,
            id,
            image.width(),
            image.height(),
            image.as_raw(),
            AlphaMode::Straight,
            0,
        )?;
        Ok(Self {
            id,
            frame: Some(frame),
        })
    }
}

fn image_error(path: &Path) -> VideoError {
    VideoError::MediaProbeFailed {
        redacted_target: crate::redact_media_url(&path.to_string_lossy()),
        reason: "image could not be read".into(),
    }
}

fn rgba_frame(
    pool: &FrameBufferPool,
    id: InputId,
    width: u32,
    height: u32,
    data: &[u8],
    alpha: AlphaMode,
    sequence: u64,
) -> Result<Arc<VideoFrame>, VideoError> {
    pool.render_frame(
        FrameInfo {
            source_id: Some(id),
            sequence,
            pts: ZERO_PTS,
            duration: Rational::ZERO,
            width,
            height,
            format: PixelFormat::Rgba8,
            colorimetry: Colorimetry::SRGB_FULL,
            alpha,
        },
        |planes| {
            planes
                .read_tight(data)
                .map_err(|_| image_error(Path::new("<raster>")))
        },
    )
}

impl VideoSource for StillImageSource {
    fn id(&self) -> InputId {
        self.id
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(false, false)
    }
    fn control(&mut self, _: SourceControl) -> Result<(), VideoError> {
        Err(self.unsupported("image transport"))
    }
    fn poll_frame(&mut self, _: ClockTick) -> Option<Arc<VideoFrame>> {
        self.frame.clone()
    }
    fn telemetry(&self) -> SourceTelemetry {
        SourceTelemetry {
            state: InputState::Running,
            width: self.frame.as_ref().map_or(0, |f| f.width),
            height: self.frame.as_ref().map_or(0, |f| f.height),
            frames_decoded: u64::from(self.frame.is_some()),
            ..SourceTelemetry::default()
        }
    }
    fn shutdown(&mut self) {
        self.frame = None;
    }
}

pub(crate) fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(image::ImageFormat::from_extension)
        .is_some_and(|f| {
            matches!(
                f,
                image::ImageFormat::Png
                    | image::ImageFormat::Jpeg
                    | image::ImageFormat::WebP
                    | image::ImageFormat::Bmp
                    | image::ImageFormat::Tiff
            )
        })
}

#[derive(Debug)]
pub struct ImageSequenceSource {
    id: InputId,
    paths: Vec<PathBuf>,
    pool: Arc<FrameBufferPool>,
    rate: FrameRate,
    transport: Transport,
    current: Option<(usize, StillImageSource)>,
    decoded: u64,
}

impl ImageSequenceSource {
    pub fn open(
        id: InputId,
        directory: &Path,
        rate: FrameRate,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Self, VideoError> {
        crate::clock::validate_rate(rate)?;
        let mut paths = fs::read_dir(directory)
            .map_err(|_| image_error(directory))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| is_image(path))
            .collect::<Vec<_>>();
        paths.sort();
        let first = paths.first().ok_or_else(|| image_error(directory))?;
        let current = Some((0, StillImageSource::open(id, first, &pool)?));
        let duration =
            (paths.len() as u128 * 1_000 * u128::from(rate.den)).div_ceil(u128::from(rate.num));
        Ok(Self {
            id,
            paths,
            pool,
            rate,
            transport: Transport::new(u64::try_from(duration).unwrap_or(u64::MAX)),
            current,
            decoded: 1,
        })
    }
}

impl VideoSource for ImageSequenceSource {
    fn id(&self) -> InputId {
        self.id
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            seekable: true,
            supports_variable_rate: true,
            ..SourceCapabilities::still(false, false)
        }
    }
    fn control(&mut self, control: SourceControl) -> Result<(), VideoError> {
        if self.transport.control(&control) {
            Ok(())
        } else {
            Err(self.unsupported("sequence control"))
        }
    }
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        let position = self.transport.position_us;
        let index = u128::from(position) * u128::from(self.rate.num)
            / (1_000_000 * u128::from(self.rate.den));
        let index = usize::try_from(index)
            .unwrap_or(usize::MAX)
            .min(self.paths.len() - 1);
        if self
            .current
            .as_ref()
            .is_none_or(|(current, _)| *current != index)
            && let Ok(image) = StillImageSource::open(self.id, &self.paths[index], &self.pool)
        {
            self.current = Some((index, image));
            self.decoded += 1;
        }
        self.transport.advance(tick.dt_us);
        self.current
            .as_mut()
            .and_then(|(_, image)| image.poll_frame(tick))
    }
    fn telemetry(&self) -> SourceTelemetry {
        let mut stats = self
            .current
            .as_ref()
            .map_or_else(SourceTelemetry::default, |(_, image)| image.telemetry());
        self.transport.telemetry(&mut stats);
        stats.nominal_fps = Some(self.rate);
        stats.frames_decoded = self.decoded;
        stats
    }
    fn shutdown(&mut self) {
        self.current = None;
    }
}
