//! Per-input visual pipeline: transform, crop, keying, color correction, and the
//! fixed 10-slot `MultiView` layer stack.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ids::{InputId, LayerSlot};
use crate::validate::{finite, float_range, float3_range};

/// Normalized 2D/3D placement and scale transform.
/// Coordinate space: center `(0.0, 0.0)`, full width/height spans `-1.0..=+1.0`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform2D3D {
    /// `-4.0..=+4.0`, default `0.0`.
    pub pan_x: f32,
    /// `-4.0..=+4.0`, default `0.0`.
    pub pan_y: f32,
    /// `0.0..=10.0`, default `1.0`.
    pub zoom_x: f32,
    /// `0.0..=10.0`, default `1.0`.
    pub zoom_y: f32,
    /// `-360.0..=+360.0`, default `0.0`.
    pub rotation_x_deg: f32,
    /// `-360.0..=+360.0`, default `0.0`.
    pub rotation_y_deg: f32,
    /// `-360.0..=+360.0`, default `0.0`.
    pub rotation_z_deg: f32,
}

impl Default for Transform2D3D {
    fn default() -> Self {
        Self {
            pan_x: 0.0,
            pan_y: 0.0,
            zoom_x: 1.0,
            zoom_y: 1.0,
            rotation_x_deg: 0.0,
            rotation_y_deg: 0.0,
            rotation_z_deg: 0.0,
        }
    }
}

impl Transform2D3D {
    /// Validates every field (finite first, then documented range).
    pub fn validate(&self) -> Result<(), CoreError> {
        let fields = [
            ("pan_x", self.pan_x),
            ("pan_y", self.pan_y),
            ("zoom_x", self.zoom_x),
            ("zoom_y", self.zoom_y),
            ("rotation_x_deg", self.rotation_x_deg),
            ("rotation_y_deg", self.rotation_y_deg),
            ("rotation_z_deg", self.rotation_z_deg),
        ];
        for (field, value) in fields {
            finite(field, value)?;
        }
        float_range("pan_x", self.pan_x, -4.0, 4.0)?;
        float_range("pan_y", self.pan_y, -4.0, 4.0)?;
        float_range("zoom_x", self.zoom_x, 0.0, 10.0)?;
        float_range("zoom_y", self.zoom_y, 0.0, 10.0)?;
        float_range("rotation_x_deg", self.rotation_x_deg, -360.0, 360.0)?;
        float_range("rotation_y_deg", self.rotation_y_deg, -360.0, 360.0)?;
        float_range("rotation_z_deg", self.rotation_z_deg, -360.0, 360.0)
    }
}

/// Normalized edge crop ratios (`0.0` = no crop, `1.0` = full edge).
/// Invariant: `left + right < 1.0` and `top + bottom < 1.0`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CropRect {
    /// `0.0..=0.999`, default `0.0`.
    pub left: f32,
    /// `0.0..=0.999`, default `0.0`.
    pub top: f32,
    /// `0.0..=0.999`, default `0.0`.
    pub right: f32,
    /// `0.0..=0.999`, default `0.0`.
    pub bottom: f32,
}

impl CropRect {
    /// Maximum crop ratio for a single edge.
    pub const MAX_EDGE: f32 = 0.999;

    /// Rejects non-finite edges with [`CoreError::NonFiniteFloat`] and any
    /// out-of-range edge or edge sum `>= 1.0` with [`CoreError::InvalidCropRect`].
    pub fn validate(&self) -> Result<(), CoreError> {
        let edges = [
            ("crop.left", self.left),
            ("crop.top", self.top),
            ("crop.right", self.right),
            ("crop.bottom", self.bottom),
        ];
        for (field, value) in edges {
            finite(field, value)?;
        }
        if edges
            .iter()
            .any(|&(_, value)| !(0.0..=Self::MAX_EDGE).contains(&value))
        {
            return Err(CoreError::InvalidCropRect);
        }
        if self.left + self.right >= 1.0 || self.top + self.bottom >= 1.0 {
            return Err(CoreError::InvalidCropRect);
        }
        Ok(())
    }
}

/// How a source is fitted into its destination rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AspectFitMode {
    /// Preserve aspect ratio, fit inside frame.
    #[default]
    Letterbox,
    /// Preserve aspect ratio, fill frame (crop overflow).
    Cover,
    /// Non-uniform fill.
    Stretch,
    /// 1:1 source pixels centered.
    PixelExact,
}

/// Optional border drawn around a `MultiView` layer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BorderConfig {
    /// Default `false`.
    pub enabled: bool,
    /// `0.0..=64.0`, default `2.0`.
    pub thickness_px: f32,
    /// Default `[255, 255, 255, 255]`.
    pub color_rgba: [u8; 4],
    /// `0.0..=128.0`, default `0.0`.
    pub corner_radius_px: f32,
}

impl Default for BorderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            thickness_px: 2.0,
            color_rgba: [255, 255, 255, 255],
            corner_radius_px: 0.0,
        }
    }
}

impl BorderConfig {
    /// Validates thickness and corner radius.
    pub fn validate(&self) -> Result<(), CoreError> {
        finite("border.thickness_px", self.thickness_px)?;
        finite("border.corner_radius_px", self.corner_radius_px)?;
        float_range("border.thickness_px", self.thickness_px, 0.0, 64.0)?;
        float_range("border.corner_radius_px", self.corner_radius_px, 0.0, 128.0)
    }
}

/// Single slot in an input's 10-layer `MultiView` stack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerConfig {
    pub source: InputId,
    /// Default `true`.
    pub visible: bool,
    /// `0.0..=1.0`, default `1.0`.
    pub opacity: f32,
    pub transform: Transform2D3D,
    pub crop: CropRect,
    pub border: BorderConfig,
}

impl LayerConfig {
    /// A visible, fully opaque layer with default transform, crop, and border.
    #[must_use]
    pub fn new(source: InputId) -> Self {
        Self {
            source,
            visible: true,
            opacity: 1.0,
            transform: Transform2D3D::default(),
            crop: CropRect::default(),
            border: BorderConfig::default(),
        }
    }

    /// Validates opacity, transform, crop, and border parameters.
    pub fn validate(&self) -> Result<(), CoreError> {
        float_range("opacity", self.opacity, 0.0, 1.0)?;
        self.transform.validate()?;
        self.crop.validate()?;
        self.border.validate()
    }
}

/// Fixed 10-slot `MultiView` layer stack (index 0 = L1, index 9 = L10).
/// TOML-safe serde: serialized as a deterministic sparse `BTreeMap<String, LayerConfig>`
/// keyed by `"L1"`..`"L10"` (omitting `None` slots) so both JSON and TOML round-trip cleanly.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LayerStack {
    #[serde(with = "layer_slots_serde")]
    pub slots: [Option<LayerConfig>; 10],
}

impl LayerStack {
    /// Layer configured at `slot`, if any.
    #[must_use]
    pub fn get(&self, slot: LayerSlot) -> Option<&LayerConfig> {
        self.slots[slot.index()].as_ref()
    }

    /// Iterates populated slots bottom (`L1`) to top (`L10`).
    pub fn iter(&self) -> impl Iterator<Item = (LayerSlot, &LayerConfig)> {
        LayerSlot::ALL
            .iter()
            .zip(&self.slots)
            .filter_map(|(slot, layer)| layer.as_ref().map(|layer| (*slot, layer)))
    }

    /// True when no slot is populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }
}

/// Sparse `"L1"`..`"L10"` map encoding for `[Option<LayerConfig>; 10]`.
pub mod layer_slots_serde {
    use std::collections::BTreeMap;

    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::LayerConfig;
    use crate::ids::LayerSlot;

    /// Serializes populated slots as a `BTreeMap` keyed by `"L1"`..`"L10"`.
    pub fn serialize<S>(slots: &[Option<LayerConfig>; 10], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let map: BTreeMap<&'static str, &LayerConfig> = LayerSlot::ALL
            .iter()
            .zip(slots)
            .filter_map(|(slot, layer)| layer.as_ref().map(|layer| (slot.key(), layer)))
            .collect();
        map.serialize(serializer)
    }

    /// Deserializes a sparse `"L1"`..`"L10"` map, rejecting unknown keys.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<[Option<LayerConfig>; 10], D::Error>
    where
        D: Deserializer<'de>,
    {
        let map = BTreeMap::<String, LayerConfig>::deserialize(deserializer)?;
        let mut slots: [Option<LayerConfig>; 10] = Default::default();
        for (key, layer) in map {
            let slot = LayerSlot::from_key(&key).ok_or_else(|| {
                D::Error::custom(format!("unknown layer slot key '{key}' (expected L1..L10)"))
            })?;
            slots[slot.index()] = Some(layer);
        }
        Ok(slots)
    }
}

/// Chroma key settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ChromaKeyConfig {
    pub enabled: bool,
    /// Default `[0, 177, 64]`.
    pub key_color_rgb: [u8; 3],
    /// `0.0..=1.0`, default `0.25`.
    pub similarity: f32,
    /// `0.0..=1.0`, default `0.10`.
    pub smoothness: f32,
    /// `0.0..=1.0`, default `0.20`.
    pub spill_suppression: f32,
}

impl Default for ChromaKeyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            key_color_rgb: [0, 177, 64],
            similarity: 0.25,
            smoothness: 0.10,
            spill_suppression: 0.20,
        }
    }
}

impl ChromaKeyConfig {
    /// Validates every normalized parameter.
    pub fn validate(&self) -> Result<(), CoreError> {
        finite("chroma_key.similarity", self.similarity)?;
        finite("chroma_key.smoothness", self.smoothness)?;
        finite("chroma_key.spill_suppression", self.spill_suppression)?;
        float_range("chroma_key.similarity", self.similarity, 0.0, 1.0)?;
        float_range("chroma_key.smoothness", self.smoothness, 0.0, 1.0)?;
        float_range(
            "chroma_key.spill_suppression",
            self.spill_suppression,
            0.0,
            1.0,
        )
    }
}

/// Luma key settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LumaKeyConfig {
    pub enabled: bool,
    /// `0.0..=1.0`, default `0.0`.
    pub threshold_min: f32,
    /// `0.0..=1.0`, default `0.15`.
    pub threshold_max: f32,
    /// `0.0..=1.0`, default `0.05`.
    pub smoothness: f32,
    pub invert: bool,
}

impl Default for LumaKeyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_min: 0.0,
            threshold_max: 0.15,
            smoothness: 0.05,
            invert: false,
        }
    }
}

impl LumaKeyConfig {
    /// Validates thresholds (`threshold_min <= threshold_max`) and smoothness.
    pub fn validate(&self) -> Result<(), CoreError> {
        finite("luma_key.threshold_min", self.threshold_min)?;
        finite("luma_key.threshold_max", self.threshold_max)?;
        finite("luma_key.smoothness", self.smoothness)?;
        float_range("luma_key.threshold_min", self.threshold_min, 0.0, 1.0)?;
        float_range("luma_key.threshold_max", self.threshold_max, 0.0, 1.0)?;
        float_range("luma_key.smoothness", self.smoothness, 0.0, 1.0)?;
        if self.threshold_min > self.threshold_max {
            return Err(CoreError::InvalidParameter {
                field: "luma_key.threshold_min",
                detail: format!(
                    "threshold_min {} must not exceed threshold_max {}",
                    self.threshold_min, self.threshold_max
                ),
            });
        }
        Ok(())
    }
}

/// Lift / gamma / gain color correction.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColorCorrectionConfig {
    pub enabled: bool,
    /// `-1.0..=+1.0` RGB shadow offset, default `[0.0; 3]`.
    pub lift: [f32; 3],
    /// `0.1..=4.0` RGB midtone gamma, default `[1.0; 3]`.
    pub gamma: [f32; 3],
    /// `0.0..=4.0` RGB highlight gain, default `[1.0; 3]`.
    pub gain: [f32; 3],
    /// `-1.0..=+1.0`, default `0.0`.
    pub brightness: f32,
    /// `0.0..=4.0`, default `1.0`.
    pub contrast: f32,
    /// `0.0..=4.0`, default `1.0`.
    pub saturation: f32,
    /// `-180.0..=+180.0`, default `0.0`.
    pub hue_deg: f32,
}

impl Default for ColorCorrectionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            lift: [0.0; 3],
            gamma: [1.0; 3],
            gain: [1.0; 3],
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            hue_deg: 0.0,
        }
    }
}

impl ColorCorrectionConfig {
    /// Validates every channel and scalar parameter.
    pub fn validate(&self) -> Result<(), CoreError> {
        for value in self.lift {
            finite("color_correction.lift", value)?;
        }
        for value in self.gamma {
            finite("color_correction.gamma", value)?;
        }
        for value in self.gain {
            finite("color_correction.gain", value)?;
        }
        finite("color_correction.brightness", self.brightness)?;
        finite("color_correction.contrast", self.contrast)?;
        finite("color_correction.saturation", self.saturation)?;
        finite("color_correction.hue_deg", self.hue_deg)?;
        float3_range("color_correction.lift", self.lift, -1.0, 1.0)?;
        float3_range("color_correction.gamma", self.gamma, 0.1, 4.0)?;
        float3_range("color_correction.gain", self.gain, 0.0, 4.0)?;
        float_range("color_correction.brightness", self.brightness, -1.0, 1.0)?;
        float_range("color_correction.contrast", self.contrast, 0.0, 4.0)?;
        float_range("color_correction.saturation", self.saturation, 0.0, 4.0)?;
        float_range("color_correction.hue_deg", self.hue_deg, -180.0, 180.0)
    }
}
