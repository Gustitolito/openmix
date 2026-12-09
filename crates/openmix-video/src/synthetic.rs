use std::sync::Arc;

use openmix_core::{FrameRate, InputId, InputState, ProductionSettings, TestPatternKind};

use crate::{
    AlphaMode, AudioIngestStream, ClockTick, Colorimetry, FrameBufferPool, FrameInfo, PixelFormat,
    Rational, RationalTimestamp, SourceCapabilities, SourceControl, SourceTelemetry, VideoError,
    VideoFrame, VideoSource,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Generator {
    Color([u8; 4]),
    Pattern(TestPatternKind),
}

#[derive(Debug)]
pub struct SyntheticSource {
    id: InputId,
    production: ProductionSettings,
    pool: Arc<FrameBufferPool>,
    initial: Generator,
    generator: Generator,
    animated: bool,
    cached: Option<Arc<VideoFrame>>,
    sweep_base: Option<Vec<u8>>,
    audio: Option<Box<dyn AudioIngestStream>>,
    audio_scratch: Vec<f32>,
    last_audio_tick: Option<u64>,
    decoded: u64,
    presented: u64,
    format: PixelFormat,
}

pub type BlankSource = SyntheticSource;
pub type SolidColorSource = SyntheticSource;
pub type TestPatternSource = SyntheticSource;

impl SyntheticSource {
    fn new(
        id: InputId,
        production: ProductionSettings,
        pool: Arc<FrameBufferPool>,
        generator: Generator,
    ) -> Self {
        Self {
            id,
            production,
            pool,
            initial: generator,
            generator,
            animated: false,
            cached: None,
            sweep_base: None,
            audio: None,
            audio_scratch: Vec::new(),
            last_audio_tick: None,
            decoded: 0,
            presented: 0,
            format: PixelFormat::Rgba8,
        }
    }

    #[must_use]
    pub fn blank(id: InputId, production: ProductionSettings, pool: Arc<FrameBufferPool>) -> Self {
        Self::color(id, production, pool, [0; 4])
    }

    #[must_use]
    pub fn color(
        id: InputId,
        production: ProductionSettings,
        pool: Arc<FrameBufferPool>,
        color: [u8; 4],
    ) -> Self {
        Self::new(id, production, pool, Generator::Color(color))
    }

    #[must_use]
    pub fn pattern(
        id: InputId,
        production: ProductionSettings,
        pool: Arc<FrameBufferPool>,
        pattern: TestPatternKind,
        animated: bool,
    ) -> Self {
        let mut source = Self::new(id, production, pool, Generator::Pattern(pattern));
        source.animated = animated;
        source
    }

    #[must_use]
    pub fn with_audio(mut self, audio: Box<dyn AudioIngestStream>) -> Self {
        self.audio = Some(audio);
        self.last_audio_tick = None;
        self
    }

    #[must_use]
    pub fn with_format(mut self, format: PixelFormat) -> Self {
        if self.format != format {
            self.cached = None;
            self.sweep_base = None;
        }
        self.format = format;
        self
    }

    #[allow(clippy::too_many_lines)]
    fn render(&mut self, tick: ClockTick) -> Result<Arc<VideoFrame>, VideoError> {
        let (width, height) = (self.production.width, self.production.height);
        let packed = matches!(self.format, PixelFormat::Rgba8 | PixelFormat::Bgra8);
        let alpha = if matches!(self.generator, Generator::Color([_, _, _, a]) if a < 255) {
            AlphaMode::Premultiplied
        } else {
            AlphaMode::Opaque
        };
        let info = FrameInfo {
            source_id: Some(self.id),
            sequence: self.decoded,
            pts: tick.pts,
            duration: Rational::frame_period(self.production.frame_rate),
            width,
            height,
            format: self.format,
            alpha,
            colorimetry: if packed {
                Colorimetry::SRGB_FULL
            } else {
                Colorimetry::HD_BT709_LIMITED
            },
        };
        let index = if self.animated { tick.tick_index } else { 0 };
        let flash = self.animated && clapper_tick(index, self.production.frame_rate);
        let generator = self.generator;
        let pixel = |x, y| match generator {
            Generator::Color(rgba) => premultiply(rgba),
            Generator::Pattern(pattern) => {
                pattern_pixel(pattern, x, y, width, height, index, flash)
            }
        };
        self.pool.render_frame(info, |planes| {
            match self.format {
                PixelFormat::Rgba8 | PixelFormat::Bgra8 => {
                    let stride = planes.plane_layout(0).expect("RGBA plane").stride_bytes;
                    let plane = planes.plane_bytes_mut(0).expect("RGBA plane");
                    let bgra = self.format == PixelFormat::Bgra8;
                    if generator == Generator::Pattern(TestPatternKind::MovingSweep) {
                        let base = self.sweep_base.get_or_insert_with(|| {
                            moving_sweep_base(plane.len(), stride, width, bgra)
                        });
                        plane.copy_from_slice(base);
                        draw_moving_sweep(plane, stride, width, index, flash);
                        return Ok(());
                    }
                    for (y, row) in plane.chunks_exact_mut(stride).enumerate() {
                        for (x, dst) in row[..width as usize * 4]
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .enumerate()
                        {
                            let mut rgba = pixel(u32_index(x), u32_index(y));
                            if bgra {
                                rgba.swap(0, 2);
                            }
                            dst.copy_from_slice(&rgba);
                        }
                    }
                }
                PixelFormat::Nv12 | PixelFormat::Yuv420p => {
                    for plane in 0..planes.plane_count() {
                        let layout = planes.plane_layout(plane).expect("YUV plane");
                        let n = if plane == 1 && self.format == PixelFormat::Nv12 {
                            2
                        } else {
                            1
                        };
                        for (y, row) in planes
                            .plane_bytes_mut(plane)
                            .expect("YUV plane")
                            .chunks_exact_mut(layout.stride_bytes)
                            .enumerate()
                        {
                            for (x, dst) in row[..layout.width_samples as usize * n]
                                .chunks_exact_mut(n)
                                .enumerate()
                            {
                                let x = u32_index(x);
                                let y = u32_index(y);
                                if plane == 0 {
                                    dst[0] = bt709(pixel(x, y))[0];
                                } else {
                                    let mut sum = [0u16; 2];
                                    for dy in 0..2 {
                                        for dx in 0..2 {
                                            let [_, cb, cr] = bt709(pixel(
                                                (x * 2 + dx).min(width - 1),
                                                (y * 2 + dy).min(height - 1),
                                            ));
                                            sum[0] += u16::from(cb);
                                            sum[1] += u16::from(cr);
                                        }
                                    }
                                    let average =
                                        sum.map(|v| u8::try_from((v + 2) / 4).unwrap_or(255));
                                    dst[0] = average[plane - 1];
                                    if n == 2 {
                                        dst[1] = average[1];
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {
                    return Err(VideoError::InvalidDimensions {
                        width,
                        height,
                        format: self.format,
                    });
                }
            }
            Ok(())
        })
    }
}

impl VideoSource for SyntheticSource {
    fn id(&self) -> InputId {
        self.id
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(self.audio.is_some(), self.animated)
    }

    fn control(&mut self, cmd: SourceControl) -> Result<(), VideoError> {
        let next = match cmd {
            SourceControl::UpdateColor(rgba) if matches!(self.initial, Generator::Color(_)) => {
                Generator::Color(rgba)
            }
            SourceControl::UpdateDynamicFields(fields) => match self.initial {
                Generator::Color(rgba) => {
                    Generator::Color(fields.color.get("color").copied().unwrap_or(rgba))
                }
                pattern @ Generator::Pattern(_) => pattern,
            },
            _ => return Err(self.unsupported("transport")),
        };
        if next != self.generator {
            self.cached = None;
            self.generator = next;
        }
        Ok(())
    }

    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        if self.animated
            && let (Some(audio), Generator::Pattern(pattern)) = (&mut self.audio, self.generator)
            && self
                .last_audio_tick
                .is_none_or(|last| last < tick.tick_index)
        {
            const MAX_AUDIO_CATCH_UP_TICKS: u64 = 16;
            let first = self
                .last_audio_tick
                .map_or(tick.tick_index, |last| last + 1)
                .max(tick.tick_index.saturating_sub(MAX_AUDIO_CATCH_UP_TICKS - 1));
            for index in first..=tick.tick_index {
                synthetic_audio(
                    pattern,
                    index,
                    self.production.frame_rate,
                    &mut self.audio_scratch,
                );
                let _ = audio.push_interleaved(&self.audio_scratch);
            }
            self.last_audio_tick = Some(tick.tick_index);
        }
        if (self.animated || self.cached.is_none())
            && let Ok(frame) = self.render(tick)
        {
            self.cached = Some(frame);
            self.decoded += 1;
        }
        self.presented += u64::from(self.cached.is_some());
        self.cached.clone()
    }

    fn telemetry(&self) -> SourceTelemetry {
        SourceTelemetry {
            state: InputState::Running,
            width: self.production.width,
            height: self.production.height,
            nominal_fps: Some(self.production.frame_rate),
            frames_decoded: self.decoded,
            frames_presented: self.presented,
            ..SourceTelemetry::default()
        }
    }

    fn shutdown(&mut self) {
        self.cached = None;
        self.audio = None;
    }
}

fn u32_index(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

pub(crate) fn premultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    let [r, g, b] = [r, g, b].map(|v| u8::try_from(u16::from(v) * u16::from(a) / 255).unwrap_or(0));
    [r, g, b, a]
}

const BLACK: [u8; 4] = [0, 0, 0, 255];
const WHITE: [u8; 4] = [255; 4];
const BARS: [[u8; 4]; 7] = [
    [191, 191, 191, 255],
    [191, 191, 0, 255],
    [0, 191, 191, 255],
    [0, 191, 0, 255],
    [191, 0, 191, 255],
    [191, 0, 0, 255],
    [0, 0, 191, 255],
];

fn bar(x: u32, width: u32, count: u32) -> usize {
    usize::try_from(u64::from(x) * u64::from(count) / u64::from(width)).unwrap_or(0)
}

fn sweep_gradient(position: u32, extent: u32) -> u8 {
    u8::try_from(u64::from(position) * 180 / u64::from(extent)).unwrap_or(180)
}

fn sweep_position(tick: u64, width: u32, y: u32) -> u32 {
    let width = u64::from(width);
    u32::try_from((tick % width * 8 + u64::from(y / 2)) % width).unwrap_or_default()
}

fn stamp_pixel(tick: u64, x: u32) -> [u8; 4] {
    if tick & (1 << (31 - x / 8)) == 0 {
        BLACK
    } else {
        WHITE
    }
}

fn moving_sweep_base(len: usize, stride: usize, width: u32, bgra: bool) -> Vec<u8> {
    let mut base = vec![0; len];
    let mut first_row = vec![0; stride];
    for (x, pixel) in (0..width).zip(first_row.as_chunks_mut::<4>().0) {
        let red = sweep_gradient(x, width);
        *pixel = if bgra {
            [70, 0, red, 255]
        } else {
            [red, 0, 70, 255]
        };
    }
    let height = u32_index(len / stride);
    for (y, row) in (0..height).zip(base.chunks_exact_mut(stride)) {
        row.copy_from_slice(&first_row);
        let green = sweep_gradient(y, height);
        for channel in row[1..width as usize * 4].iter_mut().step_by(4) {
            *channel = green;
        }
    }
    base
}

fn draw_moving_sweep(plane: &mut [u8], stride: usize, width: u32, tick: u64, flash: bool) {
    let height = u32_index(plane.len() / stride);
    for (y, row) in (0..height).zip(plane.chunks_exact_mut(stride)) {
        let pixels = row[..width as usize * 4].as_chunks_mut::<4>().0;
        let sweep = sweep_position(tick, width, y);
        let start = sweep.saturating_sub(7) as usize;
        let end = sweep.saturating_add(8).min(width) as usize;
        pixels[start..end].fill(WHITE);
        if flash {
            if y < 2 || y >= height.saturating_sub(2) {
                pixels.fill(WHITE);
            } else {
                pixels[..width.min(2) as usize].fill(WHITE);
                pixels[width.saturating_sub(2) as usize..].fill(WHITE);
            }
        }
        // The stamp takes precedence wherever it overlaps the bar or border.
        if y < 8 {
            for (bit, group) in pixels[..width.min(256) as usize].chunks_mut(8).enumerate() {
                group.fill(stamp_pixel(tick, u32_index(bit * 8)));
            }
        }
    }
}

fn pattern_pixel(
    pattern: TestPatternKind,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    tick: u64,
    flash: bool,
) -> [u8; 4] {
    match pattern {
        TestPatternKind::SmpteBars if y * 3 < h * 2 => BARS[bar(x, w, 7)],
        TestPatternKind::SmpteBars if y * 4 < h * 3 => {
            [BARS[6], BLACK, BARS[4], BLACK, BARS[2], BLACK, BARS[0]][bar(x, w, 7)]
        }
        TestPatternKind::SmpteBars => {
            let sub = bar(x, w, 28);
            match sub {
                0..=4 => [0, 34, 66, 255],
                5..=9 => WHITE,
                10..=14 => [48, 0, 75, 255],
                21 => [5, 5, 5, 255],
                22 => [10, 10, 10, 255],
                _ => BLACK,
            }
        }
        TestPatternKind::ColorBars75 => [
            WHITE, BARS[1], BARS[2], BARS[3], BARS[4], BARS[5], BARS[6], BLACK,
        ][bar(x, w, 8)],
        TestPatternKind::Checkerboard => {
            if ((u64::from(x) + tick % 64 * 2) / 64 + u64::from(y / 64)).is_multiple_of(2) {
                [36, 36, 40, 255]
            } else {
                [72, 72, 80, 255]
            }
        }
        TestPatternKind::Grid => grid(x, y, w, h),
        TestPatternKind::MovingSweep if y < 8 && x < 256 => stamp_pixel(tick, x),
        TestPatternKind::MovingSweep => {
            if x.abs_diff(sweep_position(tick, w, y)) < 8
                || (flash
                    && (x < 2 || y < 2 || x >= w.saturating_sub(2) || y >= h.saturating_sub(2)))
            {
                WHITE
            } else {
                [sweep_gradient(x, w), sweep_gradient(y, h), 70, 255]
            }
        }
    }
}

fn grid(x: u32, y: u32, w: u32, h: u32) -> [u8; 4] {
    let margin_x = x.min(w - x - 1);
    let margin_y = y.min(h - y - 1);
    let edge = |div: u32| {
        (margin_x == w / div && margin_y >= h / div) || (margin_y == h / div && margin_x >= w / div)
    };
    let radius = i64::from(w.min(h) * 2 / 5);
    let dx = i64::from(x) - i64::from(w / 2);
    let dy = i64::from(y) - i64::from(h / 2);
    let circle = (dx * dx + dy * dy - radius * radius).abs() <= radius;
    if x == w / 2 || y == h / 2 || edge(10) || edge(20) || circle {
        WHITE
    } else if x.is_multiple_of(64) || y.is_multiple_of(64) {
        [100, 100, 100, 255]
    } else {
        BLACK
    }
}

fn bt709(pixel: [u8; 4]) -> [u8; 3] {
    const REFERENCE: [[u8; 3]; 7] = [
        [180, 128, 128],
        [168, 44, 136],
        [145, 147, 44],
        [133, 63, 52],
        [63, 193, 204],
        [51, 109, 212],
        [28, 212, 120],
    ];
    if let Some(i) = BARS.iter().position(|bar| *bar == pixel) {
        return REFERENCE[i];
    }
    let [r, g, b, _] = pixel.map(i32::from);
    let y = 2_126 * r + 7_152 * g + 722 * b;
    let rounded = |value: i32, denominator: i32| (value + denominator / 2).div_euclid(denominator);
    [
        16 + rounded(y * 219, 2_550_000),
        128 + rounded((10_000 * b - y) * 112, 2_365_890),
        128 + rounded((10_000 * r - y) * 112, 2_007_870),
    ]
    .map(|v| u8::try_from(v.clamp(0, 255)).unwrap_or_default())
}

fn clapper_tick(tick: u64, rate: FrameRate) -> bool {
    if tick == 0 {
        return true;
    }
    let seconds = |t| u128::from(t) * u128::from(rate.den) / u128::from(rate.num.max(1));
    seconds(tick) != seconds(tick - 1)
}

pub fn synthetic_audio(
    pattern: TestPatternKind,
    tick: u64,
    rate: FrameRate,
    samples: &mut Vec<f32>,
) {
    let sample_at =
        |index| u128::from(index) * 48_000 * u128::from(rate.den) / u128::from(rate.num.max(1));
    let start = sample_at(tick);
    let mut last_flash = tick;
    // Only the tail of a clap can overlap a preceding tick.
    while last_flash > 0 && !clapper_tick(last_flash, rate) && start - sample_at(last_flash) < 960 {
        last_flash -= 1;
    }
    let clap_start = sample_at(last_flash);
    samples.clear();
    for sample in start..sample_at(tick.saturating_add(1)) {
        let active = pattern == TestPatternKind::SmpteBars
            || (pattern == TestPatternKind::MovingSweep
                && clapper_tick(last_flash, rate)
                && sample - clap_start < 960);
        let phase =
            f32::from(u8::try_from(sample % 48).unwrap_or(0)) * std::f32::consts::TAU / 48.0;
        let value = if active { phase.sin() * 0.1 } else { 0.0 };
        samples.extend_from_slice(&[value, value]);
    }
}

#[must_use]
pub fn frame_stamp(frame: &VideoFrame) -> Option<u32> {
    if frame.width < 256 || frame.height < 8 {
        return None;
    }
    let planes = frame.cpu_planes()?;
    let stride = planes.plane_layout(0)?.stride_bytes;
    let bytes = planes.plane_bytes(0)?;
    let step = match frame.format {
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => 4,
        PixelFormat::Nv12 | PixelFormat::Yuv420p => 1,
        _ => return None,
    };
    Some((0..32).fold(0, |stamp, bit| {
        (stamp << 1) | u32::from(bytes[4 * stride + (bit * 8 + 4) * step] > 128)
    }))
}

pub(crate) const ZERO_PTS: RationalTimestamp = RationalTimestamp::from_micros(0);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioBridgeFactory, iso_audio::IsoAudioBridge};

    fn tick(tick_index: u64) -> ClockTick {
        ClockTick {
            tick_index,
            pts: ZERO_PTS,
            dt_us: 0,
            missed_ticks: 0,
        }
    }

    #[test]
    fn packed_moving_sweep_matches_pattern_pixel_and_stamp() {
        let rate = FrameRate::new(60, 1);
        let pattern = TestPatternKind::MovingSweep;
        for (width, height) in [(1920, 1080), (259, 13), (3, 1)] {
            let production = ProductionSettings {
                width,
                height,
                frame_rate: rate,
                ..ProductionSettings::default()
            };
            let mut source = SyntheticSource::pattern(
                InputId::new(),
                production,
                Arc::new(FrameBufferPool::default()),
                pattern,
                true,
            );
            for format in [PixelFormat::Rgba8, PixelFormat::Bgra8] {
                source = source.with_format(format);
                for (index, flash) in [(0xa589_f125, false), (0xa589_f148, true)] {
                    assert_eq!(clapper_tick(index, rate), flash);
                    let frame = source.poll_frame(tick(index)).unwrap();
                    let planes = frame.cpu_planes().unwrap();
                    let stride = planes.plane_layout(0).unwrap().stride_bytes;
                    let rows = planes.plane_bytes(0).unwrap().chunks_exact(stride);
                    for (y, row) in (0..height).zip(rows) {
                        let pixels = row.as_chunks::<4>().0;
                        for (x, actual) in (0..width).zip(pixels) {
                            let mut expected =
                                pattern_pixel(pattern, x, y, width, height, index, flash);
                            if format == PixelFormat::Bgra8 {
                                expected.swap(0, 2);
                            }
                            assert_eq!(
                                *actual, expected,
                                "pixel ({x}, {y}), {format:?}, tick {index}"
                            );
                        }
                    }
                    let stamp =
                        (width >= 256 && height >= 8).then(|| u32::try_from(index).unwrap());
                    assert_eq!(frame_stamp(&frame), stamp);
                }
            }
        }
    }

    #[test]
    fn synthetic_audio_recovers_elapsed_ticks_in_order_with_a_bounded_burst() {
        let bridge = IsoAudioBridge {
            upstream: None,
            relay: Arc::default(),
        };
        let id = InputId::new();
        let rate = FrameRate::new(60, 1);
        let production = ProductionSettings {
            width: 8,
            height: 8,
            frame_rate: rate,
            ..ProductionSettings::default()
        };
        let pattern = TestPatternKind::MovingSweep;
        let mut source = SyntheticSource::pattern(id, production, Arc::default(), pattern, true)
            .with_audio(bridge.attach_input_ingest(id, 48_000, 2).unwrap());

        for (index, expected_ticks) in [(58, 58..=58), (62, 59..=62), (120, 105..=120)] {
            source.poll_frame(tick(index)).unwrap();
            source.poll_frame(tick(index)).unwrap();
            let mut block = Vec::new();
            let mut expected = Vec::new();
            for generated in expected_ticks {
                synthetic_audio(pattern, generated, rate, &mut block);
                expected.extend_from_slice(&block);
            }
            let mut actual = vec![-1.0; expected.len() + 2];
            bridge.relay.read(id, &mut actual);
            assert_eq!(&actual[..expected.len()], expected);
            assert_eq!(&actual[expected.len()..], [-1.0; 2]);
        }
    }
}
