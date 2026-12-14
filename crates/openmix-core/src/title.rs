//! Broadcast title preferences and explicit transport requests.
use crate::{
    CoreError,
    validate::{float_range, int_range},
};
use serde::{Deserialize, Serialize};

/// Built-in artwork metadata shared by control clients and the SVG renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BuiltinTitleTemplateInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub text_fields: &'static [&'static str],
    pub color_fields: &'static [&'static str],
    pub image_fields: &'static [&'static str],
    pub has_ticker: bool,
}

pub const BUILTIN_TITLE_TEMPLATE_CATALOG: &[BuiltinTitleTemplateInfo] = &[
    BuiltinTitleTemplateInfo {
        id: "builtin://lower-third-clean",
        name: "Lower Third (Clean)",
        description: "Two lines with a vertical accent bar",
        text_fields: &["headline", "subtitle"],
        color_fields: &["accent", "background", "text_color"],
        image_fields: &[],
        has_ticker: false,
    },
    BuiltinTitleTemplateInfo {
        id: "builtin://lower-third-accent",
        name: "Lower Third (Split Pill)",
        description: "Interview strap with a separate live badge",
        text_fields: &["badge", "headline", "subtitle"],
        color_fields: &["background", "accent", "text_color"],
        image_fields: &[],
        has_ticker: false,
    },
    BuiltinTitleTemplateInfo {
        id: "builtin://scoreboard",
        name: "Broadcast Scoreboard",
        description: "Team colors, scores and match clock",
        text_fields: &[
            "home_team",
            "home_score",
            "away_score",
            "away_team",
            "clock",
            "headline",
        ],
        color_fields: &["home_color", "away_color", "accent"],
        image_fields: &[],
        has_ticker: false,
    },
    BuiltinTitleTemplateInfo {
        id: "builtin://breaking-ticker",
        name: "Breaking News Ticker",
        description: "Fixed badge and scrolling news headline",
        text_fields: &["badge", "headline"],
        color_fields: &["background", "accent", "text_color"],
        image_fields: &[],
        has_ticker: true,
    },
    BuiltinTitleTemplateInfo {
        id: "builtin://corner-bug",
        name: "Corner Bug / Channel ID",
        description: "Compact station identification and clock",
        text_fields: &["headline", "subtitle"],
        color_fields: &["background", "accent"],
        image_fields: &[],
        has_ticker: false,
    },
    BuiltinTitleTemplateInfo {
        id: "builtin://full-slate",
        name: "Full Screen Slate",
        description: "Centered announcement with footer",
        text_fields: &["headline", "subtitle", "footer"],
        color_fields: &["background", "accent", "text_color"],
        image_fields: &[],
        has_ticker: false,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TitleAnimationKind {
    None,
    Fade,
    #[default]
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
    ScalePop,
    WipeLeft,
    WipeRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TitleEasing {
    Linear,
    #[default]
    EaseOutCubic,
    EaseInOutCubic,
    BackOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TitlePlaybackPhase {
    Hidden,
    Intro,
    #[default]
    Hold,
    Outro,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TitleAnimationConfig {
    pub intro_kind: TitleAnimationKind,
    pub outro_kind: TitleAnimationKind,
    pub easing: TitleEasing,
    /// Intro duration in ms (`0..=5000`, default `450`).
    pub intro_ms: u32,
    /// Outro duration in ms (`0..=5000`, default `350`).
    pub outro_ms: u32,
    /// Automatically play `Intro` when brought onto an Overlay or Program, and `Outro` on transition out.
    pub auto_animate_on_air: bool,
    /// Horizontal scrolling speed in px/sec for ticker templates (`0.0..=600.0`, default `110.0`).
    pub ticker_speed_px_per_sec: f32,
    /// When true, freezes animation/ticker rendering (`PauseRender` / `ResumeRender`).
    pub render_paused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TitleTypographyConfig {
    /// Optional font family override (empty = template default / system sans-serif).
    pub font_family: String,
    /// Font size multiplier (`0.5..=2.0`, default `1.0`).
    pub font_scale: f32,
    /// Normalized horizontal offset (`-0.5..=0.5`, default `0.0`).
    pub offset_x: f32,
    /// Normalized vertical offset (`-0.5..=0.5`, default `0.0`).
    pub offset_y: f32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TitleConfig {
    pub animation: TitleAnimationConfig,
    pub typography: TitleTypographyConfig,
    /// Monotonic command counter incremented whenever an explicit animation trigger is issued.
    #[serde(default)]
    pub trigger_seq: u64,
    /// Desired animation action associated with `trigger_seq`.
    #[serde(default)]
    pub desired_phase: TitlePlaybackPhase,
}
impl Default for TitleAnimationConfig {
    fn default() -> Self {
        Self {
            intro_kind: TitleAnimationKind::SlideLeft,
            outro_kind: TitleAnimationKind::SlideRight,
            easing: TitleEasing::EaseOutCubic,
            intro_ms: 450,
            outro_ms: 350,
            auto_animate_on_air: true,
            ticker_speed_px_per_sec: 110.0,
            render_paused: false,
        }
    }
}

impl Default for TitleTypographyConfig {
    fn default() -> Self {
        Self {
            font_family: String::new(),
            font_scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }
}

impl TitleConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        let motion = &self.animation;
        int_range("intro_ms", motion.intro_ms, 0, 5000)?;
        int_range("outro_ms", motion.outro_ms, 0, 5000)?;
        float_range(
            "ticker_speed_px_per_sec",
            motion.ticker_speed_px_per_sec,
            0.0,
            600.0,
        )?;
        let style = &self.typography;
        float_range("font_scale", style.font_scale, 0.5, 2.0)?;
        float_range("offset_x", style.offset_x, -0.5, 0.5)?;
        float_range("offset_y", style.offset_y, -0.5, 0.5)?;
        if style.font_family.len() > 128
            || style
                .font_family
                .chars()
                .any(|c| c.is_control() || "<>\"'&".contains(c))
        {
            return Err(CoreError::InvalidParameter {
                field: "font_family",
                detail: "expected an XML-safe family of at most 128 bytes".into(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_motion_and_style() {
        let mut config = TitleConfig::default();
        config.validate().unwrap();
        config.animation.intro_ms = 5001;
        assert!(config.validate().is_err());
        config.animation.intro_ms = 5000;
        config.animation.outro_ms = 5001;
        assert!(config.validate().is_err());
        config.animation.outro_ms = 0;
        for invalid in [f32::NAN, f32::INFINITY, -1.0, 601.0] {
            config.animation.ticker_speed_px_per_sec = invalid;
            assert!(config.validate().is_err());
        }
        config.animation.ticker_speed_px_per_sec = 600.0;
        for invalid in [0.49, 2.01, f32::NAN] {
            config.typography.font_scale = invalid;
            assert!(config.validate().is_err());
        }
        config.typography.font_scale = 2.0;
        config.typography.offset_x = -0.51;
        assert!(config.validate().is_err());
        config.typography.offset_x = -0.5;
        config.typography.offset_y = 0.51;
        assert!(config.validate().is_err());
        config.typography.offset_y = 0.5;
        config.validate().unwrap();
        for name in ["<", ">", "&", "'", "\"", "\0", &"a".repeat(129)] {
            config.typography.font_family = name.into();
            assert!(config.validate().is_err());
        }
    }
}
