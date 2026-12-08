use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use crate::{FramePayload, PixelFormat, VideoError, VideoFrame};

pub const ROW_PITCH_ALIGNMENT: usize = 256;
pub const SIMD_PLANE_PADDING: usize = 64;

#[must_use]
pub const fn align_stride_256(bytes: usize) -> usize {
    bytes.saturating_add(255) & !255
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlaneLayout {
    pub offset_bytes: usize,
    pub stride_bytes: usize,
    pub width_samples: u32,
    pub height_rows: u32,
}

#[derive(Debug)]
struct Slab {
    data: Box<[u8]>,
    start: usize,
}

#[derive(Debug, Default)]
struct Bucket {
    free: Vec<Slab>,
    count: usize,
}

#[derive(Debug, Default)]
struct Slabs {
    buckets: HashMap<usize, Bucket>,
    allocated: usize,
    checked_out: usize,
}

#[derive(Debug)]
struct PoolInner {
    max_bytes: usize,
    slabs: Mutex<Slabs>,
}

#[derive(Debug)]
pub struct FrameBufferPool {
    inner: Arc<PoolInner>,
    frames: Mutex<Vec<Arc<VideoFrame>>>,
}

impl Default for FrameBufferPool {
    fn default() -> Self {
        Self::new(512 * 1024 * 1024)
    }
}

impl FrameBufferPool {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(PoolInner {
                max_bytes,
                slabs: Mutex::default(),
            }),
            frames: Mutex::default(),
        }
    }

    #[must_use]
    pub fn allocated_bytes(&self) -> usize {
        self.inner.slabs.lock().allocated
    }

    #[must_use]
    pub fn in_use_buffers(&self) -> usize {
        let frames = self.frames.lock();
        self.inner.slabs.lock().checked_out
            - frames
                .iter()
                .filter(|frame| {
                    Arc::strong_count(frame) == 1 && Arc::strong_count(&frame.payload) == 1
                })
                .count()
    }

    pub fn acquire(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<PooledFramePlanes, VideoError> {
        let (layouts, row_bytes, count, bytes) =
            layouts(width, height, format).ok_or(VideoError::InvalidDimensions {
                width,
                height,
                format,
            })?;
        let charge = bytes
            .checked_add(255)
            .filter(|n| *n <= self.inner.max_bytes)
            .ok_or(VideoError::PoolExhausted {
                max_bytes: self.inner.max_bytes,
            })?;
        let mut slabs = self.inner.slabs.lock();
        if slabs
            .buckets
            .get(&bytes)
            .is_none_or(|bucket| bucket.free.is_empty())
            && charge > self.inner.max_bytes - slabs.allocated
        {
            drop(slabs);
            self.frames.lock().retain(|frame| {
                Arc::strong_count(frame) > 1 || Arc::strong_count(&frame.payload) > 1
            });
            slabs = self.inner.slabs.lock();
        }
        let slab = slabs
            .buckets
            .get_mut(&bytes)
            .and_then(|bucket| bucket.free.pop());
        let slab = if let Some(slab) = slab {
            slab
        } else {
            while charge > self.inner.max_bytes - slabs.allocated {
                let Some((&size, bucket)) = slabs
                    .buckets
                    .iter_mut()
                    .find(|(_, bucket)| !bucket.free.is_empty())
                else {
                    return Err(VideoError::PoolExhausted {
                        max_bytes: self.inner.max_bytes,
                    });
                };
                bucket.free.pop();
                bucket.count -= 1;
                slabs.allocated -= size + 255;
            }
            let mut data = Vec::new();
            data.try_reserve_exact(charge)
                .map_err(|_| VideoError::PoolExhausted {
                    max_bytes: self.inner.max_bytes,
                })?;
            data.resize(charge, 0);
            let data = data.into_boxed_slice();
            let start = data.as_ptr().align_offset(256);
            let bucket = slabs.buckets.entry(bytes).or_default();
            bucket.count += 1;
            bucket.free.reserve(bucket.count - bucket.free.len());
            slabs.allocated += charge;
            Slab { data, start }
        };
        slabs.checked_out += 1;
        drop(slabs);
        Ok(PooledFramePlanes {
            slab: Some(slab),
            layouts,
            row_bytes,
            count,
            bytes,
            pool: Arc::downgrade(&self.inner),
        })
    }

    /// Reuse both reference-counted headers and pixel storage after all consumers release them.
    pub fn render_frame(
        &self,
        info: crate::FrameInfo,
        render: impl FnOnce(&mut PooledFramePlanes) -> Result<(), VideoError>,
    ) -> Result<Arc<VideoFrame>, VideoError> {
        let reused = {
            let mut frames = self.frames.lock();
            let index = frames.iter_mut().position(|frame| {
                Arc::get_mut(frame).is_some_and(|unique| {
                    (unique.width, unique.height, unique.format)
                        == (info.width, info.height, info.format)
                        && Arc::get_mut(&mut unique.payload).is_some()
                })
            });
            index.map(|index| frames.swap_remove(index))
        };
        let mut frame = if let Some(frame) = reused {
            frame
        } else {
            let planes = self.acquire(info.width, info.height, info.format)?;
            Arc::new(info.with_planes(planes))
        };
        let unique = Arc::get_mut(&mut frame).expect("private frame");
        info.apply(unique);
        let FramePayload::Cpu(planes) = Arc::get_mut(&mut unique.payload).expect("private payload")
        else {
            unreachable!("pool only stores CPU frames");
        };
        let result = render(planes);
        self.frames.lock().push(Arc::clone(&frame));
        result.map(|()| frame)
    }
}

type Layouts = ([PlaneLayout; 3], [usize; 3], usize, usize);

fn layouts(width: u32, height: u32, format: PixelFormat) -> Option<Layouts> {
    if width == 0 || height == 0 {
        return None;
    }
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let specs: &[(u32, u32, usize)] = match format {
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => &[(width, height, 4)],
        PixelFormat::Nv12 => &[(width, height, 1), (cw, ch, 2)],
        PixelFormat::Yuv420p => &[(width, height, 1), (cw, ch, 1), (cw, ch, 1)],
        PixelFormat::Uyvy | PixelFormat::Yuy2 => &[(cw, height, 4)],
        PixelFormat::P010Le => &[(width, height, 2), (cw, ch, 4)],
    };
    let mut layouts = [PlaneLayout::default(); 3];
    let mut row_bytes = [0; 3];
    let mut end = 0usize;
    for (i, &(samples, rows, bytes)) in specs.iter().enumerate() {
        row_bytes[i] = (samples as usize).checked_mul(bytes)?;
        let stride = align_stride_256(row_bytes[i]);
        let offset = align_stride_256(end);
        layouts[i] = PlaneLayout {
            offset_bytes: offset,
            stride_bytes: stride,
            width_samples: samples,
            height_rows: rows,
        };
        end = offset
            .checked_add(stride.checked_mul(rows as usize)?)?
            .checked_add(SIMD_PLANE_PADDING)?;
    }
    Some((layouts, row_bytes, specs.len(), end))
}

pub(crate) fn tight_size(width: u32, height: u32, format: PixelFormat) -> Option<usize> {
    let (planes, row_bytes, count, _) = layouts(width, height, format)?;
    (0..count).try_fold(0usize, |size, i| {
        size.checked_add(row_bytes[i].checked_mul(planes[i].height_rows as usize)?)
    })
}

#[derive(Debug)]
pub struct PooledFramePlanes {
    slab: Option<Slab>,
    layouts: [PlaneLayout; 3],
    row_bytes: [usize; 3],
    count: usize,
    bytes: usize,
    pool: Weak<PoolInner>,
}

impl PooledFramePlanes {
    #[must_use]
    pub const fn plane_count(&self) -> usize {
        self.count
    }

    #[must_use]
    pub fn plane_layout(&self, index: usize) -> Option<PlaneLayout> {
        self.layouts[..self.count].get(index).copied()
    }

    #[must_use]
    pub fn row_bytes(&self, index: usize) -> Option<usize> {
        self.row_bytes[..self.count].get(index).copied()
    }

    /// Aligned backing bytes addressed by the offsets in `PlaneLayout`.
    #[must_use]
    pub fn slab_bytes(&self) -> &[u8] {
        let slab = self.slab.as_ref().expect("owned plane slab");
        &slab.data[slab.start..slab.start + self.bytes]
    }

    #[must_use]
    pub fn plane_bytes(&self, index: usize) -> Option<&[u8]> {
        let p = self.plane_layout(index)?;
        let slab = self.slab.as_ref()?;
        let start = slab.start + p.offset_bytes;
        Some(&slab.data[start..start + p.stride_bytes * p.height_rows as usize])
    }

    pub fn plane_bytes_mut(&mut self, index: usize) -> Option<&mut [u8]> {
        let p = self.plane_layout(index)?;
        let slab = self.slab.as_mut()?;
        let start = slab.start + p.offset_bytes;
        Some(&mut slab.data[start..start + p.stride_bytes * p.height_rows as usize])
    }

    pub fn read_tight(&mut self, mut reader: impl std::io::Read) -> std::io::Result<()> {
        for index in 0..self.count {
            let stride = self.layouts[index].stride_bytes;
            let width = self.row_bytes[index];
            for row in self
                .plane_bytes_mut(index)
                .expect("valid plane")
                .chunks_exact_mut(stride)
            {
                reader.read_exact(&mut row[..width])?;
            }
        }
        Ok(())
    }

    pub fn write_tight(&self, mut writer: impl std::io::Write) -> std::io::Result<()> {
        for index in 0..self.count {
            let stride = self.layouts[index].stride_bytes;
            let width = self.row_bytes[index];
            for row in self
                .plane_bytes(index)
                .expect("valid plane")
                .chunks_exact(stride)
            {
                writer.write_all(&row[..width])?;
            }
        }
        Ok(())
    }
}

impl Drop for PooledFramePlanes {
    fn drop(&mut self) {
        if let (Some(pool), Some(slab)) = (self.pool.upgrade(), self.slab.take()) {
            let mut slabs = pool.slabs.lock();
            slabs
                .buckets
                .get_mut(&self.bytes)
                .expect("registered bucket")
                .free
                .push(slab);
            slabs.checked_out -= 1;
        }
    }
}
