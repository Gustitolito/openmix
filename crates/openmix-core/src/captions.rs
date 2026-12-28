use crate::{AudioBusId, CoreError, InputId};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaptionSourceMode {
    #[default]
    LiveText,
    LocalHttpStt,
    LocalCommandStt,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaptionAudioSource {
    #[default]
    Master,
    Bus(AudioBusId),
    Input(InputId),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaptionPosition {
    #[default]
    Bottom,
    Top,
    CustomY,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaptionAlignment {
    #[default]
    Center,
    Left,
    Right,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ClosedCaptionMode {
    #[default]
    RollUp2,
    RollUp3,
    RollUp4,
    PopOn,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaptionSidecarFormat {
    #[default]
    None,
    WebVtt,
    SubRip,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenCaptionStyle {
    pub position: CaptionPosition,
    pub custom_y_pct: f32,
    pub alignment: CaptionAlignment,
    pub font_size_px: u16,
    pub max_lines: u8,
    pub max_chars_per_line: u8,
    pub text_color: String,
    pub background_color: String,
    pub background_opacity: f32,
    pub safe_margin_pct: f32,
}
impl Default for OpenCaptionStyle {
    fn default() -> Self {
        Self {
            position: CaptionPosition::default(),
            custom_y_pct: 0.86,
            alignment: CaptionAlignment::default(),
            font_size_px: 42,
            max_lines: 2,
            max_chars_per_line: 42,
            text_color: "#FFFFFF".into(),
            background_color: "#000000".into(),
            background_opacity: 0.78,
            safe_margin_pct: 0.06,
        }
    }
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptionConfig {
    pub enabled: bool,
    pub open_captions_enabled: bool,
    pub open_captions_vertical: bool,
    pub closed_captions_enabled: bool,
    pub source_mode: CaptionSourceMode,
    pub audio_source: CaptionAudioSource,
    pub language: String,
    pub stt_endpoint_url: String,
    pub allow_remote_stt: bool,
    pub stt_command_path: String,
    pub stt_model_path: String,
    pub vad_threshold_db: f32,
    pub chunk_duration_ms: u32,
    pub silence_flush_ms: u32,
    pub clear_after_ms: u32,
    pub style: OpenCaptionStyle,
    pub cea608_channel: u8,
    pub cea608_mode: ClosedCaptionMode,
    pub sidecar_export: CaptionSidecarFormat,
}
// Do not expose endpoint credentials or local paths through derived command,
// preset, or snapshot diagnostics.
impl std::fmt::Debug for CaptionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptionConfig")
            .field("enabled", &self.enabled)
            .field("source_mode", &self.source_mode)
            .field("audio_source", &self.audio_source)
            .field("style", &self.style)
            .finish_non_exhaustive()
    }
}
impl Default for CaptionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            open_captions_enabled: true,
            open_captions_vertical: true,
            closed_captions_enabled: false,
            source_mode: CaptionSourceMode::default(),
            audio_source: CaptionAudioSource::default(),
            language: "en".into(),
            stt_endpoint_url: String::new(),
            allow_remote_stt: false,
            stt_command_path: String::new(),
            stt_model_path: String::new(),
            vad_threshold_db: -38.0,
            chunk_duration_ms: 2500,
            silence_flush_ms: 600,
            clear_after_ms: 6000,
            style: OpenCaptionStyle::default(),
            cea608_channel: 1,
            cea608_mode: ClosedCaptionMode::default(),
            sidecar_export: CaptionSidecarFormat::default(),
        }
    }
}

impl CaptionConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
    #[must_use]
    pub fn endpoint(&self) -> Option<url::Url> {
        let u = url::Url::parse(&self.stt_endpoint_url).ok()?;
        (matches!(u.scheme(), "http" | "https")
            && self
                .stt_endpoint_url
                .starts_with(&format!("{}://", u.scheme()))
            && (self.allow_remote_stt
                || matches!(u.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))))
        .then_some(u)
    }
    #[must_use]
    pub fn redacted(&self) -> Self {
        let mut config = self.clone();
        config.stt_endpoint_url = self.endpoint().map_or_else(String::new, |mut u| {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.into()
        });
        config
    }
    pub fn validate(
        &self,
        check: impl FnOnce(InputId) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if let CaptionAudioSource::Input(id) = self.audio_source {
            check(id)?;
        }
        let style = &self.style;
        let color = |s: &str, alpha: bool| {
            (s.len() == 7 || alpha && s.len() == 9)
                && s.starts_with('#')
                && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
        };
        if !(1..=16).contains(&self.language.len())
            || !self
                .language
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || [
                &self.stt_command_path,
                &self.stt_model_path,
                &self.stt_endpoint_url,
            ]
            .iter()
            .any(|s| s.chars().count() > 512 || s.contains(char::is_control))
            || (!self.stt_endpoint_url.is_empty() && self.endpoint().is_none())
            || !(-70.0..=-6.0).contains(&self.vad_threshold_db)
            || !(500..=10000).contains(&self.chunk_duration_ms)
            || !(150..=3000).contains(&self.silence_flush_ms)
            || self.clear_after_ms > 60000
            || !(1..=4).contains(&self.cea608_channel)
            || !(0.05..=0.95).contains(&style.custom_y_pct)
            || !(0.0..=0.25).contains(&style.safe_margin_pct)
            || !(0.0..=1.0).contains(&style.background_opacity)
            || !(16..=120).contains(&style.font_size_px)
            || !(1..=4).contains(&style.max_lines)
            || !(16..=80).contains(&style.max_chars_per_line)
            || !color(&style.text_color, true)
            || !color(&style.background_color, false)
        {
            return Err(CoreError::InvalidParameter {
                field: "captions",
                detail: "Invalid caption settings or disallowed endpoint".into(),
            });
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CaptionSttStatus {
    #[default]
    Idle,
    Listening,
    Transcribing,
    Error(String),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionCue {
    pub id: u64,
    pub clock_us: u64,
    pub speaker: Option<String>,
    pub text: String,
    pub is_final: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CaptionRuntimeState {
    pub revision: u64,
    pub active_lines: Vec<String>,
    pub interim_text: String,
    pub recent_cues: Vec<CaptionCue>,
    pub last_activity_clock_us: u64,
    pub stt_status: CaptionSttStatus,
    pub cea608_packets_emitted: u64,
    #[serde(skip)]
    pub finalized_lines: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CaptionState {
    #[serde(serialize_with = "serialize_public_config")]
    pub config: CaptionConfig,
    pub runtime: CaptionRuntimeState,
}

#[must_use]
pub fn wrap_caption_lines(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    if max_chars == 0 || max_lines == 0 {
        return lines;
    }
    let mut line = String::new();
    let mut len = 0;
    for word in text
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        if len > 0 {
            if len + 1 + word.chars().count() > max_chars {
                lines.push(std::mem::take(&mut line));
                len = 0;
            } else {
                line.push(' ');
                len += 1;
            }
        }
        for ch in word.chars() {
            if len == max_chars {
                lines.push(std::mem::take(&mut line));
                len = 0;
            }
            line.push(ch);
            len += 1;
        }
    }
    if len > 0 {
        lines.push(line);
    }
    lines.drain(..lines.len().saturating_sub(max_lines));
    lines
}
impl CaptionState {
    pub(crate) fn configure(&mut self, config: CaptionConfig) {
        let changed = self.config.style != config.style;
        self.config = config;
        if !self.config.enabled {
            self.clear();
            self.runtime.stt_status = CaptionSttStatus::Idle;
        } else if changed
            && (!self.runtime.active_lines.is_empty() || !self.runtime.interim_text.is_empty())
        {
            self.reflow();
        }
    }
    pub(crate) fn clear(&mut self) -> bool {
        let r = &mut self.runtime;
        if r.active_lines.is_empty() && r.interim_text.is_empty() {
            return false;
        }
        r.active_lines.clear();
        r.finalized_lines.clear();
        r.interim_text.clear();
        r.revision += 1;
        true
    }
    pub(crate) fn reflow(&mut self) {
        let s = &self.config.style;
        let wrap = |t: &str| wrap_caption_lines(t, s.max_chars_per_line.into(), s.max_lines.into());
        let r = &mut self.runtime;
        let base = r.finalized_lines.join(" ");
        r.finalized_lines = wrap(&base);
        r.active_lines = wrap(&format!("{base} {}", r.interim_text));
        r.revision += 1;
    }
}
fn serialize_public_config<S: serde::Serializer>(
    config: &CaptionConfig,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    config.redacted().serialize(serializer)
}

impl CaptionCue {
    #[must_use]
    pub fn display_text(&self) -> std::borrow::Cow<'_, str> {
        match &self.speaker {
            Some(speaker) => format!("{speaker}: {}", self.text).into(),
            None => self.text.as_str().into(),
        }
    }
}
