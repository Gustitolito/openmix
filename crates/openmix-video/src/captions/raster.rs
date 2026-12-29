//! Off-thread, cached rasterization of open-caption overlays.
#![forbid(unsafe_code)]

use std::{
    fmt::Write as _,
    hash::{Hash, Hasher},
    sync::Arc,
};

use openmix_core::{
    CaptionAlignment, CaptionConfig, CaptionPosition, CaptionRuntimeState, VerticalSafeAreaPreset,
};
use resvg::tiny_skia;

use crate::VideoError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionSurface {
    pub width: u32,
    pub height: u32,
    /// Linear-light premultiplied RGBA8, ready for alpha-over GPU composition.
    pub pixels: Arc<[u8]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    revision: u64,
    style_hash: u64,
    width: u32,
    height: u32,
    enabled: bool,
    insets: [u32; 4],
}

#[derive(Debug, Default)]
pub struct CaptionRasterizer {
    cached: Option<(CacheKey, Arc<CaptionSurface>)>,
}

impl CaptionRasterizer {
    pub fn rasterize(
        &mut self,
        config: &CaptionConfig,
        runtime: &CaptionRuntimeState,
        canvas_width: u32,
        canvas_height: u32,
    ) -> Result<Option<Arc<CaptionSurface>>, VideoError> {
        self.rasterize_with_insets(config, runtime, canvas_width, canvas_height, [0.0; 4])
    }

    pub fn rasterize_vertical(
        &mut self,
        config: &CaptionConfig,
        runtime: &CaptionRuntimeState,
        canvas_width: u32,
        canvas_height: u32,
        safe_area: VerticalSafeAreaPreset,
    ) -> Result<Option<Arc<CaptionSurface>>, VideoError> {
        let mut insets = [0.0_f32; 4];
        for guide in safe_area.guides() {
            for i in 0..4 {
                insets[i] = insets[i].max(guide[i]);
            }
        }
        self.rasterize_with_insets(config, runtime, canvas_width, canvas_height, insets)
    }

    fn rasterize_with_insets(
        &mut self,
        config: &CaptionConfig,
        runtime: &CaptionRuntimeState,
        canvas_width: u32,
        canvas_height: u32,
        insets: [f32; 4],
    ) -> Result<Option<Arc<CaptionSurface>>, VideoError> {
        let enabled =
            config.enabled && config.open_captions_enabled && !runtime.active_lines.is_empty();
        let key = CacheKey {
            revision: runtime.revision,
            style_hash: style_hash(config),
            width: canvas_width,
            height: canvas_height,
            enabled,
            insets: insets.map(f32::to_bits),
        };
        if let Some((old, surface)) = &self.cached
            && old == &key
        {
            return Ok(enabled.then(|| Arc::clone(surface)));
        }
        if !enabled || canvas_width == 0 || canvas_height == 0 {
            self.cached = None;
            return Ok(None);
        }
        let svg = build_svg(config, runtime, canvas_width, canvas_height, insets);
        let tree = crate::title::parse_tree(&svg)?;
        let mut pixmap = tiny_skia::Pixmap::new(canvas_width, canvas_height)
            .ok_or_else(|| render_error("caption canvas is too large"))?;
        resvg::render(
            &tree,
            tiny_skia::Transform::identity(),
            &mut pixmap.as_mut(),
        );
        let mut pixels = pixmap.take();
        srgb_premultiplied_to_linear(&mut pixels);
        let surface = Arc::new(CaptionSurface {
            width: canvas_width,
            height: canvas_height,
            pixels: Arc::from(pixels),
        });
        self.cached = Some((key, Arc::clone(&surface)));
        Ok(Some(surface))
    }

    pub fn clear(&mut self) {
        self.cached = None;
    }
}

fn render_error(reason: &str) -> VideoError {
    VideoError::TitleRenderError {
        reason: reason.into(),
    }
}

fn style_hash(config: &CaptionConfig) -> u64 {
    let style = &config.style;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    style.position.hash(&mut h);
    style.custom_y_pct.to_bits().hash(&mut h);
    style.alignment.hash(&mut h);
    style.font_size_px.hash(&mut h);
    style.max_lines.hash(&mut h);
    style.max_chars_per_line.hash(&mut h);
    style.text_color.hash(&mut h);
    style.background_color.hash(&mut h);
    style.background_opacity.to_bits().hash(&mut h);
    style.safe_margin_pct.to_bits().hash(&mut h);
    h.finish()
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn build_svg(
    config: &CaptionConfig,
    runtime: &CaptionRuntimeState,
    width: u32,
    height: u32,
    insets: [f32; 4],
) -> String {
    let s = &config.style;
    let scale = width.min(height) as f32 / 1080.0;
    let mut font = (f32::from(s.font_size_px) * scale).clamp(1.0, (height as f32 / 5.0).max(1.0));
    let margin = (s.safe_margin_pct.clamp(0.0, 0.25) * width.min(height) as f32)
        .max(font * 0.30)
        .min(width.min(height) as f32 * 0.20);
    let left = margin.max(insets[0].clamp(0.0, 0.8) * width as f32);
    let top = margin.max(insets[1].clamp(0.0, 0.8) * height as f32);
    let right = margin.max(insets[2].clamp(0.0, 0.8) * width as f32);
    let bottom = margin.max(insets[3].clamp(0.0, 0.8) * height as f32);
    let available_width = (width as f32 - left - right).max(1.0);
    let available_height = (height as f32 - top - bottom).max(1.0);
    let wrapped;
    let lines = if width < height {
        let capacity = ((available_width / font - 1.0) / 0.68).floor().max(1.0) as usize;
        wrapped = wrap_vertical_lossless(
            &runtime.active_lines.join(" "),
            capacity.min(usize::from(s.max_chars_per_line)).max(1),
            usize::from(s.max_lines).max(1),
        );
        &wrapped
    } else {
        &runtime.active_lines
    };
    let longest = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or_default() as f32;
    font = font
        .min(available_width / (longest * 0.72 + 1.0))
        .min(available_height / (lines.len() as f32 * 1.28 + 0.62));
    let line_height = font * 1.28;
    let bar_width = (longest * font * 0.72 + font).min(available_width).max(1.0);
    let bar_height = (lines.len() as f32 * line_height + font * 0.62).min(available_height);
    let y = match s.position {
        CaptionPosition::Bottom => (height as f32 - bottom - bar_height).max(0.0),
        CaptionPosition::Top => top,
        CaptionPosition::CustomY => {
            let min_y = top.min((height as f32 - bar_height).max(0.0));
            let max_y = (height as f32 - bottom - bar_height).max(min_y);
            (s.custom_y_pct.clamp(0.05, 0.95) * height as f32 - bar_height / 2.0)
                .clamp(min_y, max_y)
        }
    };
    let (x, anchor, text_x) = match s.alignment {
        CaptionAlignment::Left => (left, "start", left + font * 0.5),
        CaptionAlignment::Right => (
            width as f32 - right - bar_width,
            "end",
            width as f32 - right - font * 0.5,
        ),
        CaptionAlignment::Center => (
            left + (available_width - bar_width) / 2.0,
            "middle",
            left + available_width / 2.0,
        ),
    };
    let text = color(&s.text_color, "#FFFFFF");
    let background = color(&s.background_color, "#000000");
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"><rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{bar_width:.2}\" height=\"{bar_height:.2}\" rx=\"{r:.2}\" fill=\"{background}\" fill-opacity=\"{opacity:.4}\"/>",
        r = font * 0.28,
        opacity = s.background_opacity.clamp(0.0, 1.0)
    );
    for (index, line) in lines.iter().enumerate() {
        let baseline = y + font * 1.08 + index as f32 * line_height;
        let escaped = escape(line);
        let _ = write!(
            svg,
            "<text x=\"{:.2}\" y=\"{:.2}\" text-anchor=\"{anchor}\" font-family=\"sans-serif\" font-size=\"{font:.2}\" font-weight=\"700\" fill=\"#000000\" fill-opacity=\"0.65\">{escaped}</text><text x=\"{text_x:.2}\" y=\"{baseline:.2}\" text-anchor=\"{anchor}\" font-family=\"sans-serif\" font-size=\"{font:.2}\" font-weight=\"700\" fill=\"{text}\">{escaped}</text>",
            text_x + font * 0.045,
            baseline + font * 0.055
        );
    }
    svg.push_str("</svg>");
    svg
}

fn wrap_vertical_lossless(text: &str, preferred_chars: usize, max_lines: usize) -> Vec<String> {
    let words: Vec<&str> = text
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() || max_lines == 0 {
        return Vec::new();
    }
    let joined = words.join(" ");
    let preferred = preferred_chars.max(1);
    let initial = openmix_core::wrap_caption_lines(&joined, preferred, usize::MAX);
    if initial.len() <= max_lines {
        return initial;
    }
    let total_chars = joined.chars().count();
    let mut lo = preferred.saturating_add(1);
    let mut hi = total_chars.max(lo);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if openmix_core::wrap_caption_lines(&joined, mid, usize::MAX).len() <= max_lines {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    openmix_core::wrap_caption_lines(&joined, lo, max_lines)
}

fn color<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.starts_with('#')
        && (value.len() == 7 || value.len() == 9)
        && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        value
    } else {
        fallback
    }
}
fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\"', "&quot;")
        .replace('\'', "&apos;")
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn srgb_premultiplied_to_linear(pixels: &mut [u8]) {
    for rgba in pixels.as_chunks_mut::<4>().0 {
        if rgba[3] == 0 || rgba[..3] == [0; 3] {
            continue;
        }
        let alpha = f32::from(rgba[3]) / 255.0;
        for channel in &mut rgba[..3] {
            let straight = if alpha > 0.0 {
                (f32::from(*channel) / 255.0 / alpha).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let linear = if straight <= 0.04045 {
                straight / 12.92
            } else {
                ((straight + 0.055) / 1.055).powf(2.4)
            } * alpha;
            *channel = (linear * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_linear_alpha_and_unpremultiplies_before_transfer() {
        let mut pixels = [64, 128, 0, 128, 0, 0, 0, 199, 255, 255, 255, 255];
        srgb_premultiplied_to_linear(&mut pixels);
        assert_eq!(pixels, [27, 128, 0, 128, 0, 0, 0, 199, 255, 255, 255, 255]);
    }

    #[test]
    fn caches_by_revision_and_nonresident_when_disabled() {
        let mut r = CaptionRasterizer::default();
        let mut c = CaptionConfig {
            enabled: true,
            ..CaptionConfig::default()
        };
        let state = CaptionRuntimeState {
            revision: 2,
            active_lines: vec!["Olá, mundo".into()],
            ..CaptionRuntimeState::default()
        };
        let a = r.rasterize(&c, &state, 640, 360).unwrap().unwrap();
        let b = r.rasterize(&c, &state, 640, 360).unwrap().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        c.enabled = false;
        assert!(r.rasterize(&c, &state, 640, 360).unwrap().is_none());
    }

    #[test]
    fn renders_bright_text_in_addition_to_the_backdrop() {
        let mut r = CaptionRasterizer::default();
        let config = CaptionConfig {
            enabled: true,
            ..CaptionConfig::default()
        };
        let state = CaptionRuntimeState {
            revision: 1,
            active_lines: vec!["CAPTION".into()],
            ..CaptionRuntimeState::default()
        };
        let surface = r.rasterize(&config, &state, 640, 360).unwrap().unwrap();
        assert!(
            surface
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] > 220 && p[1] > 220 && p[2] > 220 && p[3] > 0)
        );
    }

    #[test]
    fn vertical_canvas_preserves_every_word_without_truncation() {
        let config = CaptionConfig {
            enabled: true,
            ..CaptionConfig::default()
        };
        let state = CaptionRuntimeState {
            revision: 3,
            active_lines: vec!["TESTE ACENTUAÇÃO PT-BR".into()],
            ..CaptionRuntimeState::default()
        };
        for safe_area in [
            VerticalSafeAreaPreset::None,
            VerticalSafeAreaPreset::Reels,
            VerticalSafeAreaPreset::TikTok,
        ] {
            let mut insets = [0.0_f32; 4];
            for guide in safe_area.guides() {
                for i in 0..4 {
                    insets[i] = insets[i].max(guide[i]);
                }
            }
            let svg = build_svg(&config, &state, 1080, 1920, insets);
            assert!(
                svg.contains("TESTE") && svg.contains("ACENTUAÇÃO") && svg.contains("PT-BR"),
                "9:16 SVG dropped words under {safe_area:?}: {svg}"
            );
        }
        // Even a longer two-line caption must retain both the first and last words in 9:16.
        let long = CaptionRuntimeState {
            revision: 4,
            active_lines: vec![
                "PRIMEIRA PALAVRA DA LEGENDA LONGA".into(),
                "ULTIMA PALAVRA VISIVEL".into(),
            ],
            ..CaptionRuntimeState::default()
        };
        let svg = build_svg(&config, &long, 1080, 1920, [0.06, 0.14, 0.14, 0.25]);
        assert!(svg.contains("PRIMEIRA"), "missing first word: {svg}");
        assert!(svg.contains("VISIVEL"), "missing last word: {svg}");
    }
}
