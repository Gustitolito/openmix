#![forbid(unsafe_code)]
use crate::{CoreError, validate::int_range};
use serde::{Deserialize, Serialize};
pub const MAX_BROWSER_WIDTH: u32 = 3840;
pub const MAX_BROWSER_HEIGHT: u32 = 2160;
pub const MIN_BROWSER_DIMENSION: u32 = 64;
pub const MIN_BROWSER_FPS: u8 = 1;
pub const MAX_BROWSER_FPS: u8 = 60;
pub const MAX_BROWSER_CUSTOM_CSS_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct WebBrowserConfig {
    /// Target URL (`http://`, `https://`, or `data:text/html,...`).
    pub url: String,
    /// Viewport width in CSS pixels (`64..=3840`, default `1920`).
    pub width: u32,
    /// Viewport height in CSS pixels (`64..=2160`, default `1080`).
    pub height: u32,
    /// Target capture frame rate (`1..=60`, default `30`).
    pub fps: u8,
    /// Transparent RGBA background override (`default: true`).
    pub transparent_background: bool,
    /// Optional CSS injected after document load (max 64 KiB).
    pub custom_css: String,
    /// Mute browser audio output (`default: true`).
    pub mute_audio: bool,
    /// Suspend rendering when input is not active on Program, Preview, or Overlays.
    pub shutdown_when_not_visible: bool,
    /// Automatically reload page when transitioning onto Program or an Overlay.
    pub refresh_on_program: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserMouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserMouseEvent {
    Move {
        x: f32,
        y: f32,
    },
    Down {
        x: f32,
        y: f32,
        button: BrowserMouseButton,
        click_count: u8,
    },
    Up {
        x: f32,
        y: f32,
        button: BrowserMouseButton,
        click_count: u8,
    },
    Wheel {
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserKeyEvent {
    Text {
        text: String,
    },
    KeyDown {
        key: String,
        code: String,
        modifiers: u8,
    },
    KeyUp {
        key: String,
        code: String,
        modifiers: u8,
    },
}

impl Default for WebBrowserConfig {
    fn default() -> Self {
        Self {
            url: "about:blank".into(),
            width: 1920,
            height: 1080,
            fps: 30,
            transparent_background: true,
            custom_css: String::new(),
            mute_audio: true,
            shutdown_when_not_visible: false,
            refresh_on_program: false,
        }
    }
}
impl WebBrowserConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        let s = self.url.trim();
        let allowed = s.eq_ignore_ascii_case("about:blank")
            || s.split_once(',').is_some_and(|(mime, _)| {
                mime.split(';')
                    .next()
                    .is_some_and(|x| x.eq_ignore_ascii_case("data:text/html"))
            })
            || s.split_once("://").is_some_and(|(scheme, tail)| {
                (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
                    && !tail.starts_with(['/', '?', '#'])
                    && url::Url::parse(s).is_ok_and(|u| u.has_host())
            });
        if s.len() > 8192 || self.url.chars().any(char::is_control) || !allowed {
            return Err(CoreError::InvalidParameter {
                field: "url",
                detail: "invalid or forbidden browser URL".into(),
            });
        }
        int_range(
            "width",
            self.width,
            MIN_BROWSER_DIMENSION,
            MAX_BROWSER_WIDTH,
        )?;
        int_range(
            "height",
            self.height,
            MIN_BROWSER_DIMENSION,
            MAX_BROWSER_HEIGHT,
        )?;
        int_range("fps", self.fps, MIN_BROWSER_FPS, MAX_BROWSER_FPS)?;
        if self.custom_css.len() > MAX_BROWSER_CUSTOM_CSS_BYTES {
            return Err(CoreError::InvalidParameter {
                field: "custom_css",
                detail: "CSS exceeds 64 KiB".into(),
            });
        }
        Ok(())
    }
}
