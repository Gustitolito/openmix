use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use base64::Engine as _;
use openmix_core::{FrameRate, InputDynamicFields, InputId, InputState, ProductionSettings};
use resvg::{tiny_skia, usvg};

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

const LOWER_THIRD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 720" width="1280" height="720">
    <rect x="48" y="550" width="895" height="118" fill="#141b27"/>
    <rect x="48" y="550" width="12" height="118" fill="#29a6df" data-openmix-fill="accent"/>
    <text x="86" y="622" font-size="46" font-family="sans-serif" fill="#ffffff" data-openmix-text="headline">OpenMix</text>
</svg>"##;
const SCOREBOARD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 720" width="1280" height="720">
    <rect x="460" y="24" width="360" height="70" fill="#141b27" data-openmix-fill="accent"/>
    <text x="640" y="72" text-anchor="middle" font-size="36" fill="#ffffff" data-openmix-text="headline">0 — 0</text>
</svg>"##;
const BUG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 720" width="1280" height="720">
    <rect x="1072" y="32" width="176" height="52" rx="6" fill="#141b27" data-openmix-fill="accent"/>
    <text x="1160" y="66" text-anchor="middle" font-size="25" fill="#ffffff" data-openmix-text="headline">LIVE</text>
</svg>"##;
const SLATE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 720" width="1280" height="720">
    <rect width="1280" height="720" fill="#141b27" data-openmix-fill="accent"/>
    <text x="640" y="365" text-anchor="middle" font-size="74" fill="#ffffff" data-openmix-text="headline">OpenMix</text>
</svg>"##;

#[derive(Debug)]
pub struct TitleSource {
    id: InputId,
    template: String,
    directory: Option<PathBuf>,
    fields: InputDynamicFields,
    pool: Arc<FrameBufferPool>,
    production: ProductionSettings,
    frame: Option<Arc<VideoFrame>>,
    rasterizations: u64,
}

static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();

impl TitleSource {
    pub fn open(
        id: InputId,
        path: &str,
        production: ProductionSettings,
        pool: Arc<FrameBufferPool>,
        fields: InputDynamicFields,
    ) -> Result<Self, VideoError> {
        let (template, directory) = match path {
            "builtin://lower-third-clean" => (LOWER_THIRD.to_owned(), None),
            "builtin://scoreboard" => (SCOREBOARD.to_owned(), None),
            "builtin://corner-bug" => (BUG.to_owned(), None),
            "builtin://full-slate" => (SLATE.to_owned(), None),
            _ => (
                fs::read_to_string(path).map_err(|_| title_error("template could not be read"))?,
                Path::new(path).parent().map(Path::to_owned),
            ),
        };
        let mut source = Self {
            id,
            template,
            directory,
            fields: InputDynamicFields::default(),
            pool,
            production,
            frame: None,
            rasterizations: 0,
        };
        source.update(fields)?;
        Ok(source)
    }

    #[must_use]
    pub const fn rasterizations(&self) -> u64 {
        self.rasterizations
    }

    fn update(&mut self, fields: InputDynamicFields) -> Result<(), VideoError> {
        if self.frame.is_some() && self.fields == fields {
            return Ok(());
        }
        let svg = bind_svg(&self.template, &fields, self.directory.as_deref())?;

        let fontdb = FONTS.get_or_init(|| {
            let mut fonts = usvg::fontdb::Database::new();
            fonts.load_system_fonts();
            for family in ["Arial", "DejaVu Sans", "Liberation Sans", "Segoe UI"] {
                if fonts
                    .faces()
                    .any(|face| face.families.iter().any(|(name, _)| name == family))
                {
                    fonts.set_sans_serif_family(family);
                    break;
                }
            }
            Arc::new(fonts)
        });
        let options = usvg::Options {
            resources_dir: self.directory.clone(),
            fontdb: fontdb.clone(),
            ..usvg::Options::default()
        };
        let tree = usvg::Tree::from_str(&svg, &options).map_err(|_| title_error("invalid SVG"))?;
        let (width, height) = (self.production.width, self.production.height);
        let mut pixmap = tiny_skia::Pixmap::new(width, height)
            .ok_or_else(|| title_error("invalid raster size"))?;
        #[allow(clippy::cast_precision_loss)]
        let transform = tiny_skia::Transform::from_scale(
            width as f32 / tree.size().width(),
            height as f32 / tree.size().height(),
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        self.frame = Some(rgba_frame(
            &self.pool,
            self.id,
            width,
            height,
            pixmap.data(),
            AlphaMode::Premultiplied,
            self.rasterizations,
        )?);
        self.fields = fields;
        self.rasterizations += 1;
        Ok(())
    }
}

fn title_error(reason: &str) -> VideoError {
    VideoError::TitleRenderError {
        reason: reason.into(),
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn color_string([r, g, b, _]: [u8; 4]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn image_href(path: &str, directory: Option<&Path>) -> Result<String, VideoError> {
    if path.starts_with("data:image/") {
        return Ok(xml_escape(path));
    }
    let path = directory.unwrap_or_else(|| Path::new(".")).join(path);
    let image = image::open(path).map_err(|_| title_error("dynamic image could not be read"))?;
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|_| title_error("dynamic image could not be encoded"))?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    ))
}

fn bind_svg(
    template: &str,
    fields: &InputDynamicFields,
    directory: Option<&Path>,
) -> Result<String, VideoError> {
    let mut svg = template.to_owned();
    let document = roxmltree::Document::parse(template)
        .map_err(|_| title_error("invalid SVG template XML"))?;
    let mut edits = Vec::new();
    for node in document.descendants().filter(roxmltree::Node::is_element) {
        if let Some(text) = node
            .attribute("data-openmix-text")
            .and_then(|key| fields.text.get(key))
        {
            let range = node.range();
            if let (Some(open), Some(close)) = (
                template[range.clone()].find('>'),
                template[range.clone()].rfind("</"),
            ) {
                edits.push((
                    range.start + open + 1..range.start + close,
                    xml_escape(text),
                ));
            }
        }
        let mut attrs = vec![];
        if let Some(color) = node
            .attribute("data-openmix-fill")
            .and_then(|key| fields.color.get(key))
        {
            attrs.push(("fill", color_string(*color)));
            let [_, _, _, alpha] = *color;
            attrs.push(("fill-opacity", (f32::from(alpha) / 255.0).to_string()));
        }
        if let Some(image) = node
            .attribute("data-openmix-image")
            .and_then(|key| fields.image.get(key))
        {
            attrs.push(("href", image_href(image, directory)?));
        }
        for (name, value) in attrs {
            if let Some(attribute) = node.attributes().find(|attr| attr.name() == name) {
                edits.push((attribute.range_value(), value));
            } else {
                let name_start = node.range().start + 1;
                let name_len = template[name_start..]
                    .find(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '/' | '>'))
                    .expect("parsed SVG element has a tag delimiter");
                let insert = name_start + name_len;
                edits.push((insert..insert, format!(" {name}=\"{value}\"")));
            }
        }
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut end = svg.len();
    for (range, value) in edits {
        if range.end <= end {
            end = range.start;
            svg.replace_range(range, &value);
        }
    }
    let mut output = String::new();
    let mut remaining = svg.as_str();
    while let Some((before, token)) = remaining.split_once("{{") {
        output.push_str(before);
        let Some((name, after)) = token.split_once("}}") else {
            output.push_str("{{");
            remaining = token;
            break;
        };
        if let Some(value) = fields.text.get(name) {
            output.push_str(&xml_escape(value));
        } else if let Some(value) = fields.color.get(name) {
            output.push_str(&color_string(*value));
        } else if let Some(value) = fields.image.get(name) {
            output.push_str(&image_href(value, directory)?);
        }
        remaining = after;
    }
    output.push_str(remaining);
    Ok(output)
}

#[test]
fn binds_missing_attributes_on_prefixed_svg_elements() {
    let template = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:svg="http://www.w3.org/2000/svg"><svg:rect data-openmix-fill="accent"/></svg>"#;
    let mut fields = InputDynamicFields::default();
    fields.color.insert("accent".into(), [1, 2, 3, 255]);
    let bound = bind_svg(template, &fields, None).unwrap();
    let document = roxmltree::Document::parse(&bound).unwrap();
    let rect = document.root_element().first_element_child().unwrap();
    assert_eq!(rect.tag_name().name(), "rect");
    assert_eq!(
        rect.tag_name().namespace(),
        Some("http://www.w3.org/2000/svg")
    );
    assert_eq!(rect.attribute("fill"), Some("#010203"));
    assert_eq!(rect.attribute("fill-opacity"), Some("1"));
}

impl VideoSource for TitleSource {
    fn id(&self) -> InputId {
        self.id
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(false, false)
    }
    fn control(&mut self, control: SourceControl) -> Result<(), VideoError> {
        if let SourceControl::UpdateDynamicFields(fields) = control {
            self.update(fields)
        } else {
            Err(self.unsupported("title transport"))
        }
    }
    fn poll_frame(&mut self, _: ClockTick) -> Option<Arc<VideoFrame>> {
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
    }
}
