//! Independent framing and routing for the secondary production canvas.
use crate::{AspectFitMode, CoreError, CropRect, InputId, Transform2D3D};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum VerticalSafeAreaPreset {
    #[default]
    None,
    Reels,
    TikTok,
    Shorts,
    Broadcast9x16,
}

impl VerticalSafeAreaPreset {
    /// Normalized left, top, right and bottom insets for monitor guides.
    #[must_use]
    pub const fn guides(self) -> &'static [[f32; 4]] {
        match self {
            Self::None => &[],
            Self::Reels => &[[0., 0.14, 0.15, 0.20]],
            Self::TikTok => &[[0., 0.12, 0.16, 0.22]],
            Self::Shorts => &[[0., 0.12, 0.15, 0.20]],
            Self::Broadcast9x16 => &[[0.05; 4], [0.10; 4]],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerticalFraming {
    pub fit_mode: AspectFitMode,
    pub transform: Transform2D3D,
    pub crop: CropRect,
}

impl Default for VerticalFraming {
    fn default() -> Self {
        Self {
            fit_mode: AspectFitMode::Cover,
            transform: Transform2D3D::default(),
            crop: CropRect::default(),
        }
    }
}

impl VerticalFraming {
    pub fn validate(&self) -> Result<(), CoreError> {
        self.transform.validate()?;
        self.crop.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DualCanvasConfig {
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
    pub follow_main_program: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program_input: Option<InputId>,
    pub default_fit_mode: AspectFitMode,
    pub overlay_mask: u8,
    pub safe_area: VerticalSafeAreaPreset,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_framings: BTreeMap<String, VerticalFraming>,
}

impl Default for DualCanvasConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            width: 1080,
            height: 1920,
            follow_main_program: true,
            program_input: None,
            default_fit_mode: AspectFitMode::Cover,
            overlay_mask: 0,
            safe_area: VerticalSafeAreaPreset::None,
            input_framings: BTreeMap::new(),
        }
    }
}

impl DualCanvasConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    #[must_use]
    pub fn extent(&self) -> Option<(u32, u32)> {
        self.enabled.then_some((self.width, self.height))
    }

    #[must_use]
    pub fn disrupts(&self, next: &Self) -> bool {
        (self.enabled && !next.enabled) || (self.width, self.height) != (next.width, next.height)
    }

    #[must_use]
    pub fn framing_for_input(&self, id: InputId) -> VerticalFraming {
        let mut buf = uuid::Uuid::encode_buffer();
        let key = id.0.hyphenated().encode_lower(&mut buf);
        self.input_framings
            .get(&*key)
            .cloned()
            .unwrap_or_else(|| VerticalFraming {
                fit_mode: self.default_fit_mode,
                ..VerticalFraming::default()
            })
    }

    pub fn validate(
        &self,
        mut check: impl FnMut(InputId) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        for (field, n, max) in [
            ("dual_canvas.width", self.width, 4320),
            ("dual_canvas.height", self.height, 7680),
        ] {
            if !(64..=max).contains(&n) || !n.is_multiple_of(2) {
                return Err(CoreError::InvalidParameter {
                    field,
                    detail: format!("expected an even dimension in 64..={max}"),
                });
            }
        }
        if let Some(id) = self.program_input {
            check(id)?;
        }
        for (key, framing) in &self.input_framings {
            let id = uuid::Uuid::parse_str(key)
                .ok()
                .filter(|id| id.to_string() == *key)
                .ok_or_else(|| CoreError::InvalidParameter {
                    field: "dual_canvas.input_framings",
                    detail: "expected a lowercase hyphenated input UUID".into(),
                })?;
            check(InputId(id))?;
            framing.validate()?;
        }
        Ok(())
    }
}
