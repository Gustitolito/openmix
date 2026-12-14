//! Fast path for a single foreground marquee. Cache shaped pixels for one
//! period and move them across the same clip rectangle used by SVG motion.
//! Nested, multi-layer, live or oversize marquees use the vector path.
use super::{TitleSource, VideoError, VideoFrame, parse_tree, template};
use resvg::tiny_skia::{Mask, Pixmap, PixmapMut, PixmapPaint, Transform};
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct Strip {
    base: Arc<VideoFrame>,
    ink: Pixmap,
    mask: Mask,
    top: usize,
    left: i32,
    scale: f64,
}

impl Strip {
    // Dimensions are bounded by the frame size and a 32 MiB strip budget.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    pub fn prepare(source: &TitleSource) -> Option<Self> {
        let scene = &source.scene;
        let [ticker] = scene.layout.marquees.as_slice() else {
            return None;
        };
        let doc = template::parse(&scene.svg).ok()?;
        let node = doc.root_element().last_element_child()?;
        if node.range().start != ticker.start
            || node.tag_name().name() != "text"
            || node.has_attribute("transform")
        {
            return None;
        }
        let view = scene.layout.view;
        let width = source.production.width;
        let height = source.production.height;
        let scale = f64::from(width) / view.w;
        let period = (ticker.period * scale).ceil();
        let style = &source.config.typography;
        let x = (ticker.x - view.x) * scale;
        let left = (x + f64::from(style.offset_x) * f64::from(width)).round() as i32;
        if left < 0 || left >= i32::try_from(width).ok()? || period > 32768.0 {
            return None;
        }
        let measured = parse_tree(&scene.svg).ok()?;
        let text = measured.node_by_id(node.attribute("id")?)?;
        let bounds = text.abs_layer_bounding_box()?;
        let sx = width as f32 / measured.size().width();
        let sy = height as f32 / measured.size().height();
        if bounds.x() * sx < x as f32 {
            return None;
        }
        let top = (bounds.y() * sy + style.offset_y * height as f32).floor() - 1.0;
        let rows = (bounds.height() * sy).ceil() + 3.0;
        if top < 0.0 || top + rows > height as f32 || period * f64::from(rows) > 8_388_608.0 {
            return None;
        }
        let mut ink = Pixmap::new(period as u32, rows as u32)?;
        let transform = Transform::from_scale(sx, sy).post_translate(
            bounds.x() * sx - x as f32,
            bounds.y() * sy + style.offset_y * height as f32 - top,
        );
        resvg::render_node(text, transform, &mut ink.as_mut())?;

        let mut backdrop = scene.svg.clone();
        backdrop.replace_range(node.range(), "");
        let base = source.render(Some(&parse_tree(&backdrop).ok()?)).ok()?;
        let pitch = base.cpu_planes()?.plane_layout(0)?.stride_bytes / 4;
        let mut mask = Mask::new(u32::try_from(pitch).ok()?, ink.height())?;
        let right = (left as usize + (ticker.width * scale).round() as usize).min(width as usize);
        for row in mask.data_mut().chunks_exact_mut(pitch) {
            row[left as usize..right].fill(255);
        }
        Some(Self {
            base,
            ink,
            mask,
            top: top as usize,
            left,
            scale,
        })
    }

    pub fn scroll(&self, source: &TitleSource) -> Result<Arc<VideoFrame>, VideoError> {
        let period = i32::try_from(self.ink.width()).unwrap();
        #[allow(clippy::cast_possible_truncation)]
        let shift = (source.distance * self.scale)
            .round()
            .rem_euclid(f64::from(period)) as i32;
        source.pool.render_frame(source.frame_info(), |planes| {
            let stride = planes.plane_layout(0).unwrap().stride_bytes;
            let pixels = planes.plane_bytes_mut(0).unwrap();
            pixels.copy_from_slice(self.base.cpu_planes().unwrap().plane_bytes(0).unwrap());
            let mut band = PixmapMut::from_bytes(
                &mut pixels[self.top * stride..],
                self.mask.width(),
                self.mask.height(),
            )
            .unwrap();
            for x in [self.left - shift, self.left - shift + period] {
                band.draw_pixmap(
                    x,
                    0,
                    self.ink.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    Some(&self.mask),
                );
            }
            Ok(())
        })
    }
}
