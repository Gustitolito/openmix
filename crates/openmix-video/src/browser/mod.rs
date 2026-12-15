#![forbid(unsafe_code)]
//! Isolated web inputs. Only the source worker touches the session handle.
mod cdp;
mod discovery;
#[cfg(test)]
mod tests;

pub use cdp::CdpBrowserBackend;
pub use discovery::{BrowserBinaryInfo, discover_browser_binary};

use crate::{
    AlphaMode, ClockTick, Colorimetry, FrameBufferPool, FrameInfo, PixelFormat, Rational,
    SourceCapabilities, SourceControl, SourceTelemetry, VideoError, VideoFrame, VideoSource,
};
use openmix_core::{
    BrowserKeyEvent, BrowserMouseEvent, FrameRate, InputId, InputState, SourceHealth,
    WebBrowserConfig,
};
use parking_lot::Mutex;
use std::{
    fmt::Debug,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
pub enum BrowserCommand {
    Reload,
    Navigate(String),
    SetCustomCss(String),
    Mouse(BrowserMouseEvent),
    Key(BrowserKeyEvent),
}

pub trait BrowserBackend: Send + Sync + Debug {
    fn open(&self, config: &WebBrowserConfig) -> Result<Box<dyn BrowserSession>, String>;
}

/// Dropping the handle stops the session and releases its profile.
pub trait BrowserSession: Send + Debug {
    fn send(&mut self, command: BrowserCommand) -> Result<(), String>;
    /// Take the latest tightly packed RGBA frame without waiting for the browser.
    fn take_frame(&mut self) -> Result<Option<Vec<u8>>, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum MockBrowserEvent {
    Open(WebBrowserConfig),
    Command(BrowserCommand),
    Close,
}

/// Deterministic half-transparent red overlay for engine and compositor tests.
#[derive(Debug, Default, Clone)]
pub struct MockBrowserBackend {
    events: Arc<Mutex<Vec<MockBrowserEvent>>>,
}
impl MockBrowserBackend {
    #[must_use]
    pub fn events(&self) -> Vec<MockBrowserEvent> {
        self.events.lock().clone()
    }
}

#[derive(Debug)]
struct MockSession {
    backend: MockBrowserBackend,
    frame: Option<Vec<u8>>,
}
impl BrowserBackend for MockBrowserBackend {
    fn open(&self, config: &WebBrowserConfig) -> Result<Box<dyn BrowserSession>, String> {
        self.events
            .lock()
            .push(MockBrowserEvent::Open(config.clone()));
        let a = if config.transparent_background {
            128
        } else {
            255
        };
        Ok(Box::new(MockSession {
            backend: self.clone(),
            frame: Some([255, 0, 0, a].repeat(config.width as usize * config.height as usize)),
        }))
    }
}
impl BrowserSession for MockSession {
    fn send(&mut self, command: BrowserCommand) -> Result<(), String> {
        self.backend
            .events
            .lock()
            .push(MockBrowserEvent::Command(command));
        Ok(())
    }
    fn take_frame(&mut self) -> Result<Option<Vec<u8>>, String> {
        Ok(self.frame.take())
    }
}
impl Drop for MockSession {
    fn drop(&mut self) {
        self.backend.events.lock().push(MockBrowserEvent::Close);
    }
}

#[derive(Debug)]
pub struct BrowserSource {
    id: InputId,
    config: WebBrowserConfig,
    backend: Arc<dyn BrowserBackend>,
    session: Option<Box<dyn BrowserSession>>,
    pool: Arc<FrameBufferPool>,
    program: bool,
    preview: bool,
    controls_open: bool,
    hidden_since: Option<Instant>,
    stats: SourceTelemetry,
}

impl BrowserSource {
    #[must_use]
    pub fn new(
        id: InputId,
        config: WebBrowserConfig,
        pool: Arc<FrameBufferPool>,
        backend: Arc<dyn BrowserBackend>,
    ) -> Self {
        let mut source = Self {
            id,
            config,
            pool,
            backend,
            session: None,
            program: false,
            preview: false,
            controls_open: false,
            hidden_since: Some(Instant::now()),
            stats: SourceTelemetry::default(),
        };
        source.start();
        source
    }
    fn start(&mut self) {
        self.session = None;
        self.stats.width = self.config.width;
        self.stats.height = self.config.height;
        self.stats.nominal_fps = Some(FrameRate {
            num: self.config.fps.into(),
            den: 1,
        });
        self.stats.health = SourceHealth::Connecting;
        self.stats.state = InputState::Running;
        match self
            .config
            .validate()
            .map_err(|e| e.to_string())
            .and_then(|()| self.backend.open(&self.config))
        {
            Ok(session) => self.session = Some(session),
            Err(e) => self.stats.health = SourceHealth::Error(e),
        }
    }
    fn suspended(&self) -> bool {
        self.config.shutdown_when_not_visible
            && self
                .hidden_since
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(3))
    }
    fn update_visibility(&mut self) {
        if self.program || self.preview || self.controls_open {
            self.hidden_since = None;
            if self.session.is_none() {
                self.start();
            }
        } else {
            self.hidden_since.get_or_insert_with(Instant::now);
        }
    }

    fn update(&mut self, next: WebBrowserConfig) -> Result<(), VideoError> {
        next.validate().map_err(browser_error)?;
        let old = std::mem::replace(&mut self.config, next);
        if self.suspended() {
            self.shutdown();
            return Ok(());
        }
        if self.session.is_none()
            || old.mute_audio != self.config.mute_audio
            || old.width != self.config.width
            || old.height != self.config.height
            || old.fps != self.config.fps
            || old.transparent_background != self.config.transparent_background
        {
            self.start();
        } else {
            if old.custom_css != self.config.custom_css {
                self.send(BrowserCommand::SetCustomCss(self.config.custom_css.clone()))?;
            }
            if old.url != self.config.url {
                self.send(BrowserCommand::Navigate(self.config.url.clone()))?;
            }
        }
        Ok(())
    }
    fn send(&mut self, command: BrowserCommand) -> Result<(), VideoError> {
        if let Some(session) = &mut self.session {
            session.send(command).map_err(browser_error)?;
        }
        Ok(())
    }
    pub fn command(&mut self, command: BrowserCommand) -> Result<(), VideoError> {
        match &command {
            BrowserCommand::Navigate(url) => {
                let next = WebBrowserConfig {
                    url: url.clone(),
                    ..self.config.clone()
                };
                next.validate().map_err(browser_error)?;
                self.config = next;
            }
            BrowserCommand::SetCustomCss(css) => {
                let next = WebBrowserConfig {
                    custom_css: css.clone(),
                    ..self.config.clone()
                };
                next.validate().map_err(browser_error)?;
                self.config = next;
            }
            _ => {}
        }
        self.send(command)
    }
}
fn browser_error(e: impl std::fmt::Display) -> VideoError {
    VideoError::BackendUnavailable {
        backend: "browser",
        reason: e.to_string(),
    }
}
impl VideoSource for BrowserSource {
    fn id(&self) -> InputId {
        self.id
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(false, true)
    }
    fn control(&mut self, cmd: SourceControl) -> Result<(), VideoError> {
        match cmd {
            SourceControl::Browser(command) => self.command(command),
            SourceControl::UpdateBrowser(config) => self.update(config),
            SourceControl::SetBrowserPreview(visible) => {
                self.controls_open = visible;
                self.update_visibility();
                Ok(())
            }
            _ => Err(self.unsupported("browser transport")),
        }
    }
    fn set_tally(&mut self, program: bool, preview: bool) {
        let entering = program && !self.program;
        self.program = program;
        self.preview = preview;
        self.update_visibility();
        if entering && self.config.refresh_on_program {
            let _ = self.send(BrowserCommand::Reload);
        }
    }
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        if self.suspended() {
            self.shutdown();
            return None;
        }
        let pixels = match self.session.as_mut()?.take_frame() {
            Ok(frame) => frame?,
            Err(e) => {
                self.stats.health = SourceHealth::Error(e);
                self.session = None;
                return None;
            }
        };
        self.stats.frames_decoded += 1;
        let info = FrameInfo {
            source_id: Some(self.id),
            sequence: self.stats.frames_decoded,
            pts: tick.pts,
            duration: Rational::frame_period(self.stats.nominal_fps?),
            width: self.config.width,
            height: self.config.height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
            colorimetry: Colorimetry::SRGB_FULL,
        };
        match self.pool.render_frame(info, |planes| {
            planes.read_tight(&pixels[..]).map_err(browser_error)
        }) {
            Ok(frame) => {
                self.stats.health = SourceHealth::Ready;
                self.stats.frames_presented += 1;
                Some(frame)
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
        self.session = None;
        self.stats.state = InputState::Paused;
    }
}
