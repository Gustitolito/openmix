//! Trusted native media plugins and an opt-in in-memory loopback.
#![forbid(unsafe_code)]
pub mod abi;
use crate::plugin_loader as loader;
#[cfg(test)]
mod tests;

use crate::{
    AlphaMode, AudioIngestStream, ClockTick, Colorimetry, CompositorOutputFrame,
    DiscoveredNetworkSource, ExternalMediaPlugin, ExternalOutputConfig, FrameBufferPool, FrameInfo,
    PixelFormat, Rational, SourceCapabilities, SourceControl, SourceTelemetry, VideoError,
    VideoFrame, VideoSink, VideoSource,
};
use openmix_core::{InputId, InputState, SourceHealth, StreamProtocol};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env,
    path::PathBuf,
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMetadata {
    pub id: String,
    pub display_name: String,
    pub version: String,
    pub vendor: String,
    pub license: String,
    pub capabilities: u32,
    pub protocol: StreamProtocol,
    /// Shipped with OpenMix rather than loaded from a native library.
    #[serde(default)]
    pub builtin: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{path}: {reason}",path=.path.display())]
pub struct PluginLoadError {
    pub path: PathBuf,
    pub reason: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PluginStatus {
    pub loaded: Vec<PluginMetadata>,
    pub diagnostics: Vec<PluginLoadError>,
    pub sources: Vec<DiscoveredNetworkSource>,
}
/// Plugin lookup order: embedder plugins, native libraries, then default built-ins. The first
/// plugin for a protocol that opens a stream wins, so a user-installed native OMT plugin
/// overrides the built-in transport while both stay listed in [`PluginStatus`].
#[derive(Debug, Default, Clone)]
pub struct PluginRegistry {
    dirs: Vec<PathBuf>,
    builtins: Vec<Arc<dyn ExternalMediaPlugin>>,
    defaults: Vec<Arc<dyn ExternalMediaPlugin>>,
    plugins: Vec<Arc<dyn ExternalMediaPlugin>>,
    status: PluginStatus,
}
#[must_use]
pub fn search_paths() -> Vec<PathBuf> {
    let mut paths = env::var_os("OPENMIX_PLUGIN_DIRS").map_or_else(Vec::new, |s| {
        env::split_paths(&s)
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    });
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        paths.push(dir.join("plugins"));
    }
    #[cfg(windows)]
    if let Some(base) = env::var_os("LOCALAPPDATA") {
        paths.push(PathBuf::from(base).join("OpenMix/plugins"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = env::var_os("HOME") {
        paths.push(PathBuf::from(home).join("Library/Application Support/OpenMix/plugins"));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    if let Some(base) = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
    {
        paths.push(base.join("openmix/plugins"));
    }
    paths
}
impl PluginRegistry {
    #[must_use]
    pub fn new(dirs: Vec<PathBuf>, builtins: Vec<Arc<dyn ExternalMediaPlugin>>) -> Self {
        Self::with_defaults(dirs, builtins, Vec::new())
    }
    /// Like [`Self::new`], with fallback plugins ordered after native libraries.
    #[must_use]
    pub fn with_defaults(
        dirs: Vec<PathBuf>,
        builtins: Vec<Arc<dyn ExternalMediaPlugin>>,
        defaults: Vec<Arc<dyn ExternalMediaPlugin>>,
    ) -> Self {
        let mut this = Self {
            dirs,
            builtins,
            defaults,
            ..Self::default()
        };
        this.rescan();
        this
    }
    #[must_use]
    pub fn status(&self) -> &PluginStatus {
        &self.status
    }
    #[must_use]
    pub fn plugins(&self) -> &[Arc<dyn ExternalMediaPlugin>] {
        &self.plugins
    }
    pub fn rescan(&mut self) {
        self.plugins.clone_from(&self.builtins);
        let mut status = PluginStatus::default();
        let mut seen = HashSet::new();
        for dir in &self.dirs {
            let entries = match dir.read_dir() {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    status.diagnostics.push(PluginLoadError {
                        path: dir.clone(),
                        reason: e.to_string(),
                    });
                    continue;
                }
            };
            let mut paths = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| loader::matches_name(p))
                .collect::<Vec<_>>();
            paths.sort();
            for path in paths {
                match loader::checked_path(dir, &path).and_then(|p| {
                    if seen.insert(p.clone()) {
                        loader::load(&p).map(Some)
                    } else {
                        Ok(None)
                    }
                }) {
                    Ok(Some(plugin)) => self.plugins.push(plugin),
                    Ok(None) => {}
                    Err(reason) => status.diagnostics.push(PluginLoadError { path, reason }),
                }
            }
        }
        self.plugins.extend(self.defaults.iter().cloned());
        for p in &self.plugins {
            status.loaded.extend(p.metadata());
            status.sources.extend(p.discover_sources());
        }
        self.status = status;
    }
}
pub(super) fn failure(reason: &str) -> VideoError {
    VideoError::BackendUnavailable {
        backend: "media plugin",
        reason: reason.into(),
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Geometry {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: PixelFormat,
    /// Packed RGB pixels carry premultiplied alpha (OMT `FLAG_PREMULTIPLIED`).
    pub(super) premultiplied: bool,
}
/// Borrows tight pixels from an output frame, copying pooled planes into reusable scratch.
pub(super) fn tight_pixels<'a>(
    frame: &'a CompositorOutputFrame,
    scratch: &'a mut Vec<u8>,
) -> Result<(Geometry, &'a [u8]), VideoError> {
    let (width, height, format) = frame.geometry();
    let geometry = Geometry {
        width,
        height,
        format,
        premultiplied: false,
    };
    match frame {
        CompositorOutputFrame::TightReadback { data, .. }
            if crate::pool::tight_size(width, height, format) == Some(data.len()) =>
        {
            Ok((geometry, data))
        }
        _ => {
            scratch.clear();
            frame
                .write_tight(&mut *scratch)
                .map_err(|_| failure("invalid video frame"))?;
            Ok((geometry, scratch.as_slice()))
        }
    }
}
/// Alpha carried by plugin pixels. Packed RGB formats are straight unless flagged premultiplied.
pub(super) const fn alpha_mode(format: PixelFormat, premultiplied: bool) -> AlphaMode {
    match format {
        PixelFormat::Rgba8 | PixelFormat::Bgra8 if premultiplied => AlphaMode::Premultiplied,
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => AlphaMode::Straight,
        PixelFormat::Nv12
        | PixelFormat::Yuv420p
        | PixelFormat::Uyvy
        | PixelFormat::Yuy2
        | PixelFormat::P010Le => AlphaMode::Opaque,
    }
}
pub(super) trait Input: Send + std::fmt::Debug {
    /// Replaces `staging` with the next tightly packed frame. Implementations reuse its
    /// capacity (or swap buffers) so steady-state polling does not allocate.
    fn video(&mut self, staging: &mut Vec<u8>) -> Result<Option<Geometry>, VideoError>;
    fn audio(&mut self, ingest: &mut dyn AudioIngestStream) -> Result<(), VideoError>;
    fn tally(&mut self, program: bool, preview: bool);
    /// Transport state for inputs that connect asynchronously.
    fn health(&self) -> Option<SourceHealth> {
        None
    }
}
#[derive(Debug)]
pub(super) struct Source {
    id: InputId,
    pool: Arc<FrameBufferPool>,
    ingest: Option<Box<dyn AudioIngestStream>>,
    input: Option<Box<dyn Input>>,
    staging: Vec<u8>,
    stats: SourceTelemetry,
}
impl Source {
    pub(super) fn boxed(
        id: InputId,
        pool: Arc<FrameBufferPool>,
        ingest: Option<Box<dyn AudioIngestStream>>,
        input: impl Input + 'static,
    ) -> Box<dyn VideoSource> {
        Box::new(Self {
            id,
            pool,
            ingest,
            input: Some(Box::new(input)),
            staging: Vec::new(),
            stats: SourceTelemetry {
                state: InputState::Running,
                ..SourceTelemetry::default()
            },
        })
    }
    fn poll(&mut self, tick: ClockTick) -> Result<Option<Arc<VideoFrame>>, VideoError> {
        let Some(input) = &mut self.input else {
            return Ok(None);
        };
        if let Some(ingest) = &mut self.ingest {
            input.audio(ingest.as_mut())?;
        }
        let Some(image) = input.video(&mut self.staging)? else {
            return Ok(None);
        };
        let info = FrameInfo {
            source_id: Some(self.id),
            sequence: self.stats.frames_decoded,
            pts: tick.pts,
            duration: Rational {
                num: i64::try_from(tick.dt_us).unwrap_or(i64::MAX),
                den: 1_000_000,
            },
            width: image.width,
            height: image.height,
            format: image.format,
            colorimetry: if matches!(image.format, PixelFormat::Rgba8 | PixelFormat::Bgra8) {
                Colorimetry::SRGB_FULL
            } else {
                Colorimetry::HD_BT709_LIMITED
            },
            alpha: alpha_mode(image.format, image.premultiplied),
        };
        if crate::pool::tight_size(image.width, image.height, image.format)
            != Some(self.staging.len())
        {
            return Err(failure("invalid frame"));
        }
        let staging = self.staging.as_slice();
        let frame = self.pool.render_frame(info, |planes| {
            planes
                .read_tight(staging)
                .map_err(|_| failure("invalid frame"))
        })?;
        self.stats.width = image.width;
        self.stats.height = image.height;
        self.stats.frames_decoded += 1;
        self.stats.frames_presented += 1;
        Ok(Some(frame))
    }
}
impl VideoSource for Source {
    fn id(&self) -> InputId {
        self.id
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(true, true)
    }
    fn control(&mut self, _: SourceControl) -> Result<(), VideoError> {
        Ok(())
    }
    fn set_tally(&mut self, program: bool, preview: bool) {
        if let Some(input) = &mut self.input {
            input.tally(program, preview);
        }
    }
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        match self.poll(tick) {
            Ok(frame) => {
                self.stats.health = self
                    .input
                    .as_ref()
                    .and_then(|input| input.health())
                    .unwrap_or(SourceHealth::Ready);
                frame
            }
            Err(e) => {
                self.stats.health = SourceHealth::Error(e.to_string());
                None
            }
        }
    }
    fn telemetry(&self) -> SourceTelemetry {
        self.stats.clone()
    }
    fn shutdown(&mut self) {
        self.set_tally(false, false);
        self.input = None;
    }
}

#[derive(Debug, Default)]
struct State {
    video: Option<CompositorOutputFrame>,
    audio: Vec<f32>,
    video_seq: u64,
    audio_seq: u64,
    tallies: HashMap<InputId, (bool, bool)>,
}
#[derive(Debug, Default, Clone)]
pub struct LoopbackMediaPlugin(Arc<Mutex<State>>);
impl LoopbackMediaPlugin {
    #[must_use]
    pub fn tally(&self, id: InputId) -> Option<(bool, bool)> {
        self.0.lock().tallies.get(&id).copied()
    }
}
#[derive(Debug)]
struct Reader {
    plugin: LoopbackMediaPlugin,
    id: InputId,
    video: u64,
    audio: u64,
}
impl Input for Reader {
    fn video(&mut self, staging: &mut Vec<u8>) -> Result<Option<Geometry>, VideoError> {
        let frame = {
            let state = self.plugin.0.lock();
            if self.video == state.video_seq {
                return Ok(None);
            }
            self.video = state.video_seq;
            state.video.clone()
        };
        let Some(frame) = frame else {
            return Ok(None);
        };
        let (width, height, format) = frame.geometry();
        staging.clear();
        frame
            .write_tight(&mut *staging)
            .map_err(|_| failure("invalid video frame"))?;
        Ok(Some(Geometry {
            width,
            height,
            format,
            premultiplied: false,
        }))
    }
    fn audio(&mut self, ingest: &mut dyn AudioIngestStream) -> Result<(), VideoError> {
        let state = self.plugin.0.lock();
        if self.audio != state.audio_seq {
            self.audio = state.audio_seq;
            ingest.push_interleaved(&state.audio);
        }
        Ok(())
    }
    fn tally(&mut self, program: bool, preview: bool) {
        self.plugin
            .0
            .lock()
            .tallies
            .insert(self.id, (program, preview));
    }
}
impl ExternalMediaPlugin for LoopbackMediaPlugin {
    fn protocol(&self) -> StreamProtocol {
        StreamProtocol::Custom
    }
    fn metadata(&self) -> Option<PluginMetadata> {
        Some(PluginMetadata {
            id: "openmix.loopback".into(),
            display_name: "OpenMix Loopback".into(),
            version: "1".into(),
            vendor: "OpenMix".into(),
            license: "Apache-2.0".into(),
            capabilities: abi::CAP_NETWORK_SOURCE | abi::CAP_NETWORK_SINK | abi::CAP_TALLY,
            protocol: self.protocol(),
            builtin: true,
        })
    }
    fn discover_sources(&self) -> Vec<DiscoveredNetworkSource> {
        vec![DiscoveredNetworkSource {
            protocol: self.protocol(),
            name: "OpenMix Loopback".into(),
            url: "loopback://local".into(),
        }]
    }
    fn open_source(
        &self,
        id: InputId,
        url: &str,
        _: u32,
        pool: Arc<FrameBufferPool>,
        ingest: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        if url != "loopback://local" {
            return Err(failure("unknown loopback URL"));
        }
        Ok(Source::boxed(
            id,
            pool,
            ingest,
            Reader {
                plugin: self.clone(),
                id,
                video: 0,
                audio: 0,
            },
        ))
    }
    fn open_sink(&self, _: &ExternalOutputConfig) -> Result<Box<dyn VideoSink>, VideoError> {
        Ok(Box::new(self.clone()))
    }
}
impl VideoSink for LoopbackMediaPlugin {
    fn name(&self) -> &'static str {
        "OpenMix Loopback"
    }
    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError> {
        let mut state = self.0.lock();
        state.video = Some(frame);
        state.video_seq += 1;
        Ok(())
    }
    fn push_audio_interleaved(
        &mut self,
        samples: &[f32],
        rate: u32,
        _: u64,
    ) -> Result<(), VideoError> {
        if rate != 48000 || !samples.len().is_multiple_of(2) {
            return Err(failure("expected 48 kHz stereo"));
        }
        let mut state = self.0.lock();
        state.audio.clear();
        state.audio.extend_from_slice(samples);
        state.audio_seq += 1;
        Ok(())
    }
    fn finalize_and_stop(&mut self) -> Result<(), VideoError> {
        Ok(())
    }
}
