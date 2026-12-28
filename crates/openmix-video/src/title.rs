//! Animated SVG graphics. Binding, text shaping and rasterization run on the source worker.
#![forbid(unsafe_code)]

mod binding;
mod motion;
mod template;
pub(crate) use template::check_local_path;
#[cfg(test)]
mod tests;
mod ticker;

use crate::{
    AlphaMode, ClockTick, Colorimetry, FrameBufferPool, FrameInfo, PixelFormat, Rational,
    SourceCapabilities, SourceControl, SourceTelemetry, VideoError, VideoFrame, VideoSource,
    synthetic::ZERO_PTS,
};
use motion::{Layout, Motion};
use openmix_core::{
    InputDynamicFields, InputId, InputState, ProductionSettings, TitleConfig,
    TitlePlaybackPhase as Phase,
};
use resvg::{tiny_skia, usvg};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
pub use template::{
    BUILTIN_TITLE_TEMPLATES, BuiltinTitleTemplate, TitleTemplateSchema, inspect_title_template,
};
pub use template::{inspect_bound_title_images, inspect_local_title_images};
use usvg::fontdb::{Family, Query, Source, Weight};

fn title_error(reason: &str) -> VideoError {
    VideoError::TitleRenderError {
        reason: reason.into(),
    }
}

pub(crate) fn parse_tree(svg: &str) -> Result<usvg::Tree, VideoError> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fontdb = FONTS.get_or_init(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        for family in ["Arial", "DejaVu Sans", "Liberation Sans", "Segoe UI"] {
            if fonts
                .faces()
                .any(|face| face.families.iter().any(|(name, _)| name == family))
            {
                fonts.set_sans_serif_family(family);
                // Keep the two common broadcast faces resident. Reopening font files
                // for every shaped text run can exceed a 60 Hz frame budget.
                for weight in [Weight::NORMAL, Weight::BOLD] {
                    let query = Query {
                        families: &[Family::SansSerif],
                        weight,
                        ..Query::default()
                    };
                    if let Some(id) = fonts.query(&query)
                        && let Some(mut face) = fonts.face(id).cloned()
                        && let Some(bytes) = fonts.with_face_data(id, |data, _| data.to_vec())
                    {
                        face.source = Source::Binary(Arc::new(bytes));
                        fonts.remove_face(id);
                        fonts.push_face_info(face);
                    }
                }
                break;
            }
        }
        Arc::new(fonts)
    });
    let options = usvg::Options {
        fontdb: fontdb.clone(),
        font_family: "sans-serif".into(),
        // Binding already embedded every approved file. Never reopen arbitrary hrefs.
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            resolve_data: Box::new(|mime, data, _| match mime {
                "image/png" => Some(usvg::ImageKind::PNG(data)),
                "image/jpeg" => Some(usvg::ImageKind::JPEG(data)),
                "image/webp" => Some(usvg::ImageKind::WEBP(data)),
                _ => None,
            }),
        },
        ..usvg::Options::default()
    };
    usvg::Tree::from_str(svg, &options).map_err(|_| title_error("invalid SVG"))
}

#[derive(Debug)]
struct Scene {
    svg: String,
    layout: Layout,
    live: bool,
    ticker: OnceLock<Option<ticker::Strip>>,
}

impl Scene {
    fn new(
        template: &str,
        fields: &InputDynamicFields,
        directory: Option<&std::path::Path>,
        config: &TitleConfig,
    ) -> Result<Self, VideoError> {
        let svg = binding::bind_svg(template, fields, directory, &config.typography)?;
        let layout = Layout::new(&svg)?;
        let live = LIVE_MACROS.iter().any(|(pattern, _)| svg.contains(pattern));
        Ok(Self {
            svg,
            layout,
            live,
            ticker: OnceLock::new(),
        })
    }

    fn tree(
        &self,
        motion: Option<Motion>,
        distance: f64,
        second: i64,
    ) -> Result<usvg::Tree, VideoError> {
        let mut svg = self.layout.render(&self.svg, motion, distance)?;
        if self.live {
            expand_time(&mut svg, second);
        }
        parse_tree(&svg)
    }
}

const LIVE_MACROS: [(&str, &str); 3] = [
    ("{{clock:HH:MM:SS}}", "%H:%M:%S"),
    ("{{clock:HH:MM}}", "%H:%M"),
    ("{{date:YYYY-MM-DD}}", "%Y-%m-%d"),
];

/// Broadcast clock macros use UTC, matching the recording timestamps.
fn expand_time(svg: &mut String, second: i64) {
    if let Some(now) = chrono::DateTime::from_timestamp(second, 0) {
        for (pattern, format) in LIVE_MACROS {
            if svg.contains(pattern) {
                *svg = svg.replace(pattern, &now.format(format).to_string());
            }
        }
    }
}

#[derive(Debug)]
pub struct TitleSource {
    id: InputId,
    template: String,
    directory: Option<PathBuf>,
    fields: InputDynamicFields,
    config: TitleConfig,
    pool: Arc<FrameBufferPool>,
    production: ProductionSettings,
    scene: Scene,
    frame: Option<Arc<VideoFrame>>,
    transparent: Option<Arc<VideoFrame>>,
    rasterizations: u64,
    phase: Phase,
    elapsed_us: u64,
    distance: f64,
    second: i64,
    dirty: bool,
    on_air: bool,
}

impl TitleSource {
    pub fn open(
        id: InputId,
        path: &str,
        production: ProductionSettings,
        pool: Arc<FrameBufferPool>,
        fields: InputDynamicFields,
    ) -> Result<Self, VideoError> {
        let (template, directory) = template::load(path)?;
        let config = TitleConfig::default();
        let scene = Scene::new(&template, &fields, directory.as_deref(), &config)?;
        let mut source = Self {
            id,
            template,
            directory,
            fields,
            config,
            pool,
            production,
            scene,
            frame: None,
            transparent: None,
            rasterizations: 0,
            phase: Phase::Hold,
            elapsed_us: 0,
            distance: 0.0,
            second: 0,
            dirty: true,
            on_air: false,
        };
        source.advance(0)?;
        Ok(source)
    }

    #[must_use]
    pub const fn rasterizations(&self) -> u64 {
        self.rasterizations
    }

    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    fn trigger(&mut self, phase: Phase) {
        self.phase = phase;
        self.elapsed_us = 0;
        self.dirty = true;
    }

    fn configure(&mut self, config: TitleConfig) -> Result<(), VideoError> {
        config
            .validate()
            .map_err(|_| title_error("invalid title configuration"))?;
        if self.config.typography != config.typography {
            self.scene = Scene::new(
                &self.template,
                &self.fields,
                self.directory.as_deref(),
                &config,
            )?;
            self.dirty = true;
        }
        if config.trigger_seq != self.config.trigger_seq {
            self.trigger(config.desired_phase);
        }
        self.config = config;
        Ok(())
    }

    fn advance(&mut self, dt_us: u64) -> Result<(), VideoError> {
        let animation = &self.config.animation;
        if animation.render_paused || (self.phase == Phase::Hidden && !self.dirty) {
            return Ok(());
        }
        let scrolling = self.scene.layout.has_ticker() && animation.ticker_speed_px_per_sec > 0.0;
        if self.phase == Phase::Hold && !self.dirty && !scrolling && !self.scene.live {
            return Ok(());
        }
        self.elapsed_us = self.elapsed_us.saturating_add(dt_us);
        let motion = Motion::new(animation, self.phase, self.elapsed_us);
        if motion.is_none() {
            self.phase = match self.phase {
                Phase::Intro => Phase::Hold,
                Phase::Outro => Phase::Hidden,
                other => other,
            };
        }
        if self.phase == Phase::Hidden {
            if self.transparent.is_none() {
                self.transparent = Some(self.render(None)?);
            }
            self.frame.clone_from(&self.transparent);
        } else {
            if scrolling {
                self.distance += Duration::from_micros(dt_us).as_secs_f64()
                    * f64::from(animation.ticker_speed_px_per_sec)
                    * self.scene.layout.view.w
                    / f64::from(self.production.width);
            }
            let second = if self.scene.live {
                chrono::Utc::now().timestamp()
            } else {
                0
            };
            if !self.dirty && !scrolling && motion.is_none() && self.second == second {
                return Ok(());
            }
            let strip = if motion.is_none() && scrolling && !self.scene.live {
                self.scene
                    .ticker
                    .get_or_init(|| ticker::Strip::prepare(self))
                    .as_ref()
            } else {
                None
            };
            self.frame = Some(if let Some(strip) = strip {
                strip.scroll(self)?
            } else {
                let tree = self.scene.tree(motion, self.distance, second)?;
                self.render(Some(&tree))?
            });
            self.rasterizations += 1;
            self.second = second;
        }
        self.dirty = motion.is_some();
        Ok(())
    }

    fn frame_info(&self) -> FrameInfo {
        FrameInfo {
            source_id: Some(self.id),
            sequence: self.rasterizations,
            pts: ZERO_PTS,
            duration: Rational::ZERO,
            width: self.production.width,
            height: self.production.height,
            format: PixelFormat::Rgba8,
            colorimetry: Colorimetry::SRGB_FULL,
            alpha: AlphaMode::Premultiplied,
        }
    }

    #[allow(clippy::cast_precision_loss)] // Production dimensions fit exactly in f32.
    fn render(&self, tree: Option<&usvg::Tree>) -> Result<Arc<VideoFrame>, VideoError> {
        let (width, height) = (self.production.width, self.production.height);
        self.pool.render_frame(self.frame_info(), |planes| {
            let stride = planes.plane_layout(0).unwrap().stride_bytes;
            let pixels = planes.plane_bytes_mut(0).unwrap();
            pixels.fill(0);
            if let Some(tree) = tree {
                // Render directly into the aligned RGBA slab, including row padding.
                let pitch = u32::try_from(stride / 4).map_err(|_| title_error("invalid stride"))?;
                let mut target = tiny_skia::PixmapMut::from_bytes(pixels, pitch, height)
                    .ok_or_else(|| title_error("invalid raster size"))?;
                let style = &self.config.typography;
                let transform = tiny_skia::Transform::from_scale(
                    width as f32 / tree.size().width(),
                    height as f32 / tree.size().height(),
                )
                .post_translate(
                    style.offset_x * width as f32,
                    style.offset_y * height as f32,
                );
                resvg::render(tree, transform, &mut target);
            }
            Ok(())
        })
    }
}

impl VideoSource for TitleSource {
    fn id(&self) -> InputId {
        self.id
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(false, false)
    }
    fn control(&mut self, control: SourceControl) -> Result<(), VideoError> {
        match control {
            SourceControl::UpdateDynamicFields(fields) => {
                if fields != self.fields {
                    self.scene = Scene::new(
                        &self.template,
                        &fields,
                        self.directory.as_deref(),
                        &self.config,
                    )?;
                    self.fields = fields;
                    self.dirty = true;
                }
            }
            SourceControl::UpdateTitleConfig(config) => self.configure(config)?,
            SourceControl::SetTitleOnAir(on_air) => {
                if on_air != self.on_air && self.config.animation.auto_animate_on_air {
                    self.trigger(if on_air { Phase::Intro } else { Phase::Outro });
                }
                self.on_air = on_air;
            }
            _ => return Err(self.unsupported("title transport")),
        }
        Ok(())
    }
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        // Retain the last good frame if the pool is temporarily exhausted.
        let _ = self.advance(tick.dt_us);
        self.frame.clone()
    }
    fn telemetry(&self) -> SourceTelemetry {
        SourceTelemetry {
            state: InputState::Running,
            frames_decoded: self.rasterizations,
            width: self.production.width,
            height: self.production.height,
            ..SourceTelemetry::default()
        }
    }
    fn shutdown(&mut self) {
        self.frame = None;
        self.transparent = None;
    }
}
