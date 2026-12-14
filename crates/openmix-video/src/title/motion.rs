//! Animation timing and SVG group transforms in template viewBox coordinates.
use openmix_core::{
    TitleAnimationConfig, TitleAnimationKind as Kind, TitleEasing, TitlePlaybackPhase as Phase,
};
use roxmltree::Node;
use std::fmt::Write as _;
use svgtypes::ViewBox;

use super::{VideoError, parse_tree, template};

#[derive(Clone, Copy, Debug)]
pub(super) struct Motion {
    pub kind: Kind,
    pub easing: TitleEasing,
    pub elapsed_ms: f64,
    pub duration_ms: f64,
    pub outro: bool,
}

impl Motion {
    pub fn new(config: &TitleAnimationConfig, phase: Phase, elapsed_us: u64) -> Option<Self> {
        let (kind, ms) = match phase {
            Phase::Intro => (config.intro_kind, config.intro_ms),
            Phase::Outro => (config.outro_kind, config.outro_ms),
            _ => return None,
        };
        if kind == Kind::None || elapsed_us >= u64::from(ms) * 1000 {
            return None;
        }
        Some(Self {
            kind,
            easing: config.easing,
            elapsed_ms: f64::from(u32::try_from(elapsed_us).ok()?) / 1000.0,
            duration_ms: f64::from(ms),
            outro: phase == Phase::Outro,
        })
    }

    fn progress(self, delay: f64, max_delay: f64) -> f64 {
        // Compress excessive delays into the configured duration, preserving order.
        let stagger = max_delay.min(self.duration_ms * 0.8);
        let delay = delay * stagger / max_delay.max(1.0);
        let start = if self.outro { stagger - delay } else { delay };
        let t = ((self.elapsed_ms - start) / (self.duration_ms - stagger)).clamp(0.0, 1.0);
        let eased = match self.easing {
            TitleEasing::Linear => t,
            TitleEasing::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
            TitleEasing::EaseInOutCubic if t < 0.5 => 4.0 * t.powi(3),
            TitleEasing::EaseInOutCubic => 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0,
            TitleEasing::BackOut => 1.0 + 2.70158 * (t - 1.0).powi(3) + 1.70158 * (t - 1.0).powi(2),
        };
        if self.outro { 1.0 - eased } else { eased }
    }

    fn spatial_group(self, view: ViewBox, progress: f64, id: usize) -> String {
        if progress <= 0.0 {
            return r#"<g display="none">"#.to_owned();
        }
        let (w, h) = (view.w, view.h);
        let distance = if self.outro {
            progress - 1.0
        } else {
            1.0 - progress
        };
        let transform = match self.kind {
            Kind::SlideLeft => format!("translate({} 0)", w * distance),
            Kind::SlideRight => format!("translate({} 0)", -w * distance),
            Kind::SlideUp => format!("translate(0 {})", h * distance),
            Kind::SlideDown => format!("translate(0 {})", -h * distance),
            Kind::ScalePop => {
                let (x, y) = (view.x + w / 2.0, view.y + h / 2.0);
                format!(
                    "translate({x} {y}) scale({}) translate({} {})",
                    0.82 + 0.18 * progress,
                    -x,
                    -y
                )
            }
            Kind::WipeLeft | Kind::WipeRight => {
                let width = w * progress.min(1.0);
                let x = if (self.kind == Kind::WipeLeft) ^ self.outro {
                    view.x + w - width
                } else {
                    view.x
                };
                return clip(view, x, width, id, "wipe");
            }
            Kind::None | Kind::Fade => unreachable!("non-spatial motion"),
        };
        format!(r#"<g transform="{transform}">"#)
    }

    fn target_opacity(self, delay: f64, max_delay: f64) -> Option<f64> {
        if delay == 0.0 && matches!(self.kind, Kind::WipeLeft | Kind::WipeRight) {
            None
        } else {
            Some(self.progress(delay, max_delay))
        }
    }
}

fn clip(view: ViewBox, x: f64, width: f64, id: usize, label: &str) -> String {
    format!(
        r#"<defs><clipPath id="om-{label}-{id}"><rect x="{x}" y="{}" width="{width}" height="{}"/></clipPath></defs><g clip-path="url(#om-{label}-{id})">"#,
        view.y, view.h
    )
}

fn delay(node: Node<'_, '_>) -> f64 {
    node.attribute("data-openmix-delay-ms")
        .and_then(|s| s.parse::<u32>().ok())
        .map_or(0.0, f64::from)
}

fn renderable(node: &Node<'_, '_>) -> bool {
    node.is_element()
        && !matches!(
            node.tag_name().name(),
            "defs" | "style" | "clipPath" | "mask" | "metadata" | "title" | "desc"
        )
}

// Walk renderable subtrees in document order. Text is a single target, since
// inserting a group around its spans would break SVG text layout.
fn motion_nodes<'a, 'input>(root: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    std::iter::successors(Some(root), move |node| {
        if renderable(node)
            && node.tag_name().name() != "text"
            && let Some(child) = node.first_element_child()
        {
            return Some(child);
        }
        node.ancestors()
            .take_while(|n| *n != root)
            .find_map(|n| n.next_sibling_element())
    })
    .skip(1)
    .filter(renderable)
}

#[derive(Debug)]
pub(super) struct Marquee {
    pub start: usize,
    pub x: f64,
    pub width: f64,
    pub period: f64,
}

/// Cached geometry, measured after font shaping, so long headlines never overlap.
#[derive(Debug)]
pub(super) struct Layout {
    pub view: ViewBox,
    max_delay: f64,
    pub marquees: Vec<Marquee>,
}

impl Layout {
    pub fn new(svg: &str) -> Result<Self, VideoError> {
        let doc = template::parse(svg)?;
        let root = doc.root_element();
        let view = root
            .attribute("viewBox")
            .and_then(|s| s.parse::<ViewBox>().ok())
            .unwrap_or_else(|| {
                let size = |key: &str| {
                    root.attribute(key)
                        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v > 0.0)
                };
                ViewBox {
                    x: 0.0,
                    y: 0.0,
                    w: size("width").unwrap_or(1280.0),
                    h: size("height").unwrap_or(720.0),
                }
            });
        let mut marquees = Vec::new();
        let mut max_delay = 0.0_f64;
        let mut measured = None;
        for node in motion_nodes(root) {
            max_delay = max_delay.max(delay(node));
            if node.has_attribute("data-openmix-ticker")
                && node.attribute("display") != Some("none")
            {
                if measured.is_none() {
                    measured = Some(parse_tree(svg)?);
                }
                let tree = measured.as_ref().unwrap();
                let x = node
                    .attribute("x")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(view.x);
                let width = (view.x + view.w - x).max(1.0);
                let text_width = node
                    .attribute("id")
                    .and_then(|id| tree.node_by_id(id))
                    .map_or(width, |n| {
                        f64::from(n.abs_bounding_box().width()) * view.w
                            / f64::from(tree.size().width())
                    });
                marquees.push(Marquee {
                    start: node.range().start,
                    x,
                    width,
                    period: width.max(text_width + 72.0),
                });
            }
        }
        Ok(Self {
            view,
            max_delay,
            marquees,
        })
    }

    pub fn has_ticker(&self) -> bool {
        !self.marquees.is_empty()
    }

    pub fn render(
        &self,
        svg: &str,
        motion: Option<Motion>,
        scroll: f64,
    ) -> Result<String, VideoError> {
        if motion.is_none() && !self.has_ticker() {
            return Ok(svg.to_owned());
        }
        let doc = template::parse(svg)?;
        let root = doc.root_element();
        let mut out = String::with_capacity(svg.len() + 512);
        let mut cursor = 0;
        let base_progress = motion.map_or(1.0, |m| m.progress(0.0, 0.0));
        let spatial = motion.filter(|m| !matches!(m.kind, Kind::None | Kind::Fade));
        for child in root.children().filter(renderable) {
            let range = child.range();
            out.push_str(&svg[cursor..range.start]);
            // Apply geometry in viewBox coordinates, outside any template transforms.
            if let Some(m) = spatial {
                out.push_str(&m.spatial_group(self.view, base_progress, range.start));
            }
            self.render_targets(&mut out, svg, child, motion, scroll);
            if spatial.is_some() {
                out.push_str("</g>");
            }
            cursor = range.end;
        }
        out.push_str(&svg[cursor..]);
        Ok(out)
    }

    fn render_targets(
        &self,
        out: &mut String,
        svg: &str,
        root: Node<'_, '_>,
        motion: Option<Motion>,
        scroll: f64,
    ) {
        let mut cursor = root.range().start;
        for node in std::iter::once(root).chain(motion_nodes(root)) {
            let range = node.range();
            if range.start < cursor {
                continue;
            }
            let ticker = self.marquees.iter().find(|m| m.start == range.start);
            // Descend through container groups when a child owns a stagger or ticker.
            if ticker.is_none()
                && motion_nodes(node).any(|n| {
                    n.has_attribute("data-openmix-delay-ms")
                        || n.has_attribute("data-openmix-ticker")
                })
            {
                continue;
            }
            out.push_str(&svg[cursor..range.start]);
            let raw = &svg[range.clone()];
            let opacity = motion.and_then(|m| m.target_opacity(delay(node), self.max_delay));
            if let Some(opacity) = opacity {
                if opacity <= 0.0 {
                    out.push_str(r#"<g display="none">"#);
                } else {
                    write!(out, r#"<g opacity="{}">"#, opacity.min(1.0)).unwrap();
                }
            }
            if let Some(m) = ticker {
                // The bound text may already have id="om-ticker-{start}".
                out.push_str(&clip(self.view, m.x, m.width, m.start, "ticker-clip"));
                let shift = scroll.rem_euclid(m.period);
                for x in [-shift, m.period - shift] {
                    write!(out, r#"<g transform="translate({x} 0)">{raw}</g>"#).unwrap();
                }
                out.push_str("</g>");
            } else {
                out.push_str(raw);
            }
            if opacity.is_some() {
                out.push_str("</g>");
            }
            cursor = range.end;
        }
        out.push_str(&svg[cursor..root.range().end]);
    }
}
