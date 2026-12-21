//! Worker-local quad decode cache and fixed-size composition scratch.

use image::{ImageDecoder as _, codecs::jpeg::JpegDecoder};
use std::io::{self, Cursor};

use super::{ReplayHub, codec::ReplayFrameCodec, storage::Entry};

const EMPTY: [u8; 4] = [16, 19, 24, 255];
const SELECTED: [u8; 4] = [100, 166, 184, 255];

#[derive(Debug)]
pub(super) struct Quad {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
    lanes: [[Tile; 2]; 4],
    jpeg: Vec<u8>,
    decoded: Vec<u8>,
}

#[derive(Debug)]
struct Tile {
    timestamp: Option<u64>,
    rgba: Vec<u8>,
}

impl Quad {
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width as usize, height as usize);
        Self {
            width,
            height,
            pixels: vec![0; width * height * 4],
            lanes: std::array::from_fn(|_| {
                std::array::from_fn(|_| Tile {
                    timestamp: None,
                    rgba: vec![0; width.div_ceil(2) * height.div_ceil(2) * 4],
                })
            }),
            jpeg: Vec::new(),
            decoded: Vec::new(),
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "replay timestamps are bounded by the session and blend factors by the byte range"
    )]
    pub fn render(
        &mut self,
        hub: &ReplayHub,
        configured: [bool; 4],
        playhead_ms: f64,
        active_camera: usize,
        blend: bool,
    ) -> Option<&[u8]> {
        let frames: [_; 4] = {
            // Copy segment leases under a short lock, then decode and read independently.
            let store = hub.store.try_lock()?;
            std::array::from_fn(|camera| {
                configured[camera]
                    .then(|| store.lanes[camera].quad_around(playhead_ms as u64))
                    .flatten()
            })
        };
        let (width, height) = (self.width, self.height);
        let tile_stride = width.div_ceil(2);
        let tile_rows = height.div_ceil(2);
        for (camera, frames) in frames.into_iter().enumerate() {
            let tiles = &mut self.lanes[camera];
            let mut alpha = 0.0;
            let mut available = false;
            if let Some((mut first, second)) = frames {
                let mut blend_with = None;
                if let Some(second) = second
                    && second.ms > first.ms
                {
                    let fraction = ((playhead_ms - first.ms as f64)
                        / (second.ms - first.ms) as f64)
                        .clamp(0.0, 1.0);
                    if blend && fraction > 0.0 && first.format == second.format {
                        alpha = fraction;
                        blend_with = Some(second);
                    } else if fraction >= 0.5 {
                        first = second;
                    }
                }
                if tiles[1].timestamp == Some(first.ms) {
                    tiles.swap(0, 1);
                }
                available = tiles[0]
                    .load(
                        &first,
                        tile_stride,
                        tile_rows,
                        &mut self.jpeg,
                        &mut self.decoded,
                    )
                    .is_ok();
                if blend_with.is_none_or(|frame| {
                    tiles[1]
                        .load(
                            &frame,
                            tile_stride,
                            tile_rows,
                            &mut self.jpeg,
                            &mut self.decoded,
                        )
                        .is_err()
                }) {
                    alpha = 0.0;
                }
            }
            let x0 = (camera % 2) * (width / 2);
            let y0 = (camera / 2) * (height / 2);
            let w = if camera % 2 == 0 {
                width / 2
            } else {
                width - x0
            };
            let h = if camera / 2 == 0 {
                height / 2
            } else {
                height - y0
            };
            let border = (w.min(h) / 120).clamp(1, 3);
            for y in 0..h {
                let row = ((y0 + y) * width + x0) * 4;
                let src = y * tile_stride * 4;
                let dst = &mut self.pixels[row..row + w * 4];
                if available {
                    let left = &tiles[0].rgba[src..src + w * 4];
                    dst.copy_from_slice(left);
                    if alpha > 0.0 {
                        for (out, &right) in dst.iter_mut().zip(&tiles[1].rgba[src..src + w * 4]) {
                            let left = f64::from(*out);
                            *out = (f64::from(right) - left).mul_add(alpha, left).round() as u8;
                        }
                    }
                }
                for (x, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    if camera == active_camera
                        && (y < border || y + border >= h || x < border || x + border >= w)
                    {
                        *px = SELECTED;
                    } else if !available {
                        *px = EMPTY;
                    }
                }
            }
        }
        Some(&self.pixels)
    }
}

impl Tile {
    fn load(
        &mut self,
        frame: &Entry,
        width: usize,
        height: usize,
        jpeg: &mut Vec<u8>,
        decoded: &mut Vec<u8>,
    ) -> io::Result<()> {
        if self.timestamp == Some(frame.ms) {
            return Ok(());
        }
        self.timestamp = None;
        let bytes = frame.read_video(jpeg)?;
        let stride = match frame.format.codec {
            ReplayFrameCodec::Jpeg { .. } => {
                let jpeg_reader = JpegDecoder::new(Cursor::new(bytes)).map_err(io::Error::other)?;
                let stride = usize::from(jpeg_reader.color_type().bytes_per_pixel());
                decoded.resize(
                    usize::try_from(jpeg_reader.total_bytes()).map_err(io::Error::other)?,
                    0,
                );
                jpeg_reader.read_image(decoded).map_err(io::Error::other)?;
                stride
            }
            #[cfg(test)]
            ReplayFrameCodec::RawRgba => {
                decoded.clear();
                decoded.extend_from_slice(bytes);
                4
            }
        };
        let (sw, sh) = (frame.format.width as usize, frame.format.height as usize);
        if sw * sh * stride != decoded.len() || sw == 0 || sh == 0 {
            return Err(io::Error::other("invalid replay quad frame"));
        }
        for (y, row) in self.rgba.chunks_exact_mut(width * 4).enumerate() {
            let sy = (2 * y + 1) * sh / (2 * height);
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let sx = (2 * x + 1) * sw / (2 * width);
                let start = (sy * sw + sx) * stride;
                let rgb = if stride >= 3 {
                    [decoded[start], decoded[start + 1], decoded[start + 2]]
                } else {
                    [decoded[start]; 3]
                };
                *pixel = [rgb[0], rgb[1], rgb[2], 255];
            }
        }
        self.timestamp = Some(frame.ms);
        Ok(())
    }
}
