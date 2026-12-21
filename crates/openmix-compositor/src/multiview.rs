//! Multiview layouts, gap-free integer cell partitioning, the embedded procedural
//! 5x7 glyph atlas, and allocation-free HUD quad primitives.

use openmix_core::{
    AudioBusId, InputId, InputRecord, InputSourceConfig, InputState, MixId, RundownStatus,
    StereoMeterReading,
};

use crate::color::hex_to_linear;
use crate::uniforms::HudInstanceRecord;

/// Maximum number of cells of any layout (`TopPreviewProgram16`).
pub const MAX_CELLS: usize = 18;
/// Pre-allocated HUD instance capacity.
pub const HUD_CAPACITY: usize = 4096;

/// Broadcast red (Program tally, peak meter segments).
pub const COLOR_PROGRAM_RED: u32 = 0x00E5_3935;
/// Broadcast green (Preview tally).
pub const COLOR_PREVIEW_GREEN: u32 = 0x002E_7D32;
/// Idle tally charcoal.
pub const COLOR_IDLE: u32 = 0x002A_2D34;
/// Label text.
pub const COLOR_LABEL_TEXT: u32 = 0x00F1_F3F5;
/// Meter segment colors.
pub const COLOR_METER_GREEN: u32 = 0x0043_A047;
pub const COLOR_METER_YELLOW: u32 = 0x00FD_D835;
pub const COLOR_METER_RED: u32 = 0x00E5_3935;
/// Overlay channel badge colors (`Ch1..Ch4`).
pub const COLOR_OVERLAY: [u32; 8] = [
    0x00FB_8C00,
    0x001E_88E5,
    0x0000_ACC1,
    0x008E_24AA,
    0x00A8_C642,
    0x00E4_76A6,
    0x00DA_B94F,
    0x007B_93E8,
];
/// Broadcast amber for a held rundown status badge.
pub const COLOR_RUNDOWN_HOLD: u32 = 0x00D9_7706;
/// Maximum sanitized ASCII characters copied from a rundown cue title into the HUD strip.
pub const MAX_RUNDOWN_HUD_TITLE_CHARS: usize = 48;

/// Multiview monitor wall arrangement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MultiviewLayout {
    /// Top: Preview + Program; bottom: 2x4 inputs.
    #[default]
    TopPreviewProgram8,
    /// Top: Preview + Program; bottom: 2x5 inputs.
    TopPreviewProgram10,
    /// Top: Preview + Program; bottom: 2x8 inputs.
    TopPreviewProgram16,
    Grid2x2,
    Grid3x3,
    Grid4x4,
    /// Side-by-side Preview (left) + Program (right).
    PreviewProgramSplit,
    /// Full-screen Main Program monitor.
    ProgramOnly,
}

impl MultiviewLayout {
    /// Every layout.
    pub const ALL: [Self; 8] = [
        Self::TopPreviewProgram8,
        Self::TopPreviewProgram10,
        Self::TopPreviewProgram16,
        Self::Grid2x2,
        Self::Grid3x3,
        Self::Grid4x4,
        Self::PreviewProgramSplit,
        Self::ProgramOnly,
    ];

    /// Number of cells.
    #[must_use]
    pub const fn cell_count(self) -> usize {
        match self {
            Self::TopPreviewProgram8 => 10,
            Self::TopPreviewProgram10 => 12,
            Self::TopPreviewProgram16 => 18,
            Self::Grid2x2 => 4,
            Self::Grid3x3 => 9,
            Self::Grid4x4 => 16,
            Self::PreviewProgramSplit => 2,
            Self::ProgramOnly => 1,
        }
    }

    /// Writes the cell rectangles for a `width x height` raster; returns the count.
    pub fn cells(self, width: u32, height: u32, out: &mut [CellRect; MAX_CELLS]) -> usize {
        let full = CellRect {
            x0: 0,
            y0: 0,
            x1: width,
            y1: height,
        };
        let mut n = 0;
        let mut grid = |region: CellRect, cols: u32, rows: u32| {
            for r in 0..rows {
                for c in 0..cols {
                    out[n] = region.subdivide(c, r, cols, rows);
                    n += 1;
                }
            }
        };
        match self {
            Self::TopPreviewProgram8 | Self::TopPreviewProgram10 | Self::TopPreviewProgram16 => {
                let mid = height / 2;
                grid(
                    CellRect {
                        x0: 0,
                        y0: 0,
                        x1: width,
                        y1: mid,
                    },
                    2,
                    1,
                );
                let cols = match self {
                    Self::TopPreviewProgram8 => 4,
                    Self::TopPreviewProgram10 => 5,
                    _ => 8,
                };
                grid(
                    CellRect {
                        x0: 0,
                        y0: mid,
                        x1: width,
                        y1: height,
                    },
                    cols,
                    2,
                );
            }
            Self::Grid2x2 => grid(full, 2, 2),
            Self::Grid3x3 => grid(full, 3, 3),
            Self::Grid4x4 => grid(full, 4, 4),
            Self::PreviewProgramSplit => grid(full, 2, 1),
            Self::ProgramOnly => grid(full, 1, 1),
        }
        n
    }

    /// True when the layout reserves cells 0/1 for Preview/Program.
    #[must_use]
    pub const fn has_monitor_row(self) -> bool {
        matches!(
            self,
            Self::TopPreviewProgram8
                | Self::TopPreviewProgram10
                | Self::TopPreviewProgram16
                | Self::PreviewProgramSplit
                | Self::ProgramOnly
        )
    }
}

/// Source displayed by one multiview cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MultiviewCellSource {
    Program(MixId),
    Preview(MixId),
    Input(InputId),
    Empty,
}

/// Multiview layout, routing overrides, and HUD visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiviewConfig {
    pub layout: MultiviewLayout,
    /// Explicit per-cell routing overrides indexed by cell order. Unspecified cells default
    /// to `[Preview(Main), Program(Main)]` on monitor rows and ascending rack slots after.
    pub cell_overrides: Vec<MultiviewCellSource>,
    pub show_labels: bool,
    pub show_audio_meters: bool,
    pub show_tally_borders: bool,
    pub show_safe_guides: bool,
    /// Shows the live show rundown HUD strip while a rundown is active (`Running` or `Held`).
    pub show_rundown: bool,
    pub program_meter_bus: AudioBusId,
}

impl Default for MultiviewConfig {
    fn default() -> Self {
        Self {
            layout: MultiviewLayout::default(),
            cell_overrides: Vec::new(),
            show_labels: true,
            show_audio_meters: true,
            show_tally_borders: true,
            show_safe_guides: true,
            show_rundown: true,
            program_meter_bus: AudioBusId::Master,
        }
    }
}

/// Half-open integer pixel rectangle `[x0, x1) x [y0, y1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl CellRect {
    /// Gap-free subdivision: column `c` spans `[x0 + floor(c * w / cols), x0 + floor((c + 1) * w / cols))`.
    #[must_use]
    pub fn subdivide(self, c: u32, r: u32, cols: u32, rows: u32) -> Self {
        let w = u64::from(self.x1 - self.x0);
        let h = u64::from(self.y1 - self.y0);
        let edge = |origin: u32, span: u64, i: u32, n: u32| {
            origin + u32::try_from(u64::from(i) * span / u64::from(n)).unwrap_or(0)
        };
        Self {
            x0: edge(self.x0, w, c, cols),
            x1: edge(self.x0, w, c + 1, cols),
            y0: edge(self.y0, h, r, rows),
            y1: edge(self.y0, h, r + 1, rows),
        }
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.x1 - self.x0
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.y1 - self.y0
    }

    /// Letterboxed rectangle (floating point) of a `src_aspect` picture centered in this cell.
    #[must_use]
    pub fn letterbox(&self, src_aspect: f32) -> [f32; 4] {
        let w = self.width() as f32;
        let h = self.height() as f32;
        let (fw, fh) = if w / h.max(1.0) > src_aspect {
            (h * src_aspect, h)
        } else {
            (w, w / src_aspect.max(1e-6))
        };
        let x = self.x0 as f32 + 0.5 * (w - fw);
        let y = self.y0 as f32 + 0.5 * (h - fh);
        [x, y, x + fw, y + fh]
    }
}

/// Converts a linear meter amplitude to a normalized bar height in `[0, 1]`
/// (`-60 dBFS -> 0`, `0 dBFS -> 1`; `NaN` treated as silence).
#[must_use]
pub fn meter_level(amplitude: f32) -> f32 {
    (amplitude_to_dbfs(amplitude) + 60.0) / 60.0
}

/// Linear amplitude to dBFS clamped to `[-60, 0]`.
#[must_use]
pub fn amplitude_to_dbfs(amplitude: f32) -> f32 {
    if amplitude.is_nan() {
        return -60.0;
    }
    (20.0 * amplitude.max(1e-6).log10()).clamp(-60.0, 0.0)
}

/// Segment color for a dBFS level.
#[must_use]
pub fn meter_color_hex(dbfs: f32) -> u32 {
    if dbfs < -18.0 {
        COLOR_METER_GREEN
    } else if dbfs < -6.0 {
        COLOR_METER_YELLOW
    } else {
        COLOR_METER_RED
    }
}

/// Formats a media countdown (`MM:SS`, or `H:MM:SS` at or above one hour) into `buf`.
/// The hours field is capped at 999,999.
pub fn format_countdown(rem_s: u64, buf: &mut [u8; 12]) -> usize {
    let h = (rem_s / 3600).min(999_999);
    let m = (rem_s / 60) % 60;
    let s = rem_s % 60;
    let mut n = 0;
    let mut push = |b: u8| {
        if n < buf.len() {
            buf[n] = b;
            n += 1;
        }
    };
    let digit = |v: u64| b'0' + u8::try_from(v % 10).unwrap_or(0);
    if h > 0 {
        let mut tmp = [0_u8; 8];
        let len = write_decimal(h, &mut tmp);
        for &b in &tmp[..len] {
            push(b);
        }
        push(b':');
    }
    push(digit(m / 10));
    push(digit(m));
    push(b':');
    push(digit(s / 10));
    push(digit(s));
    n
}

/// Writes `value` in decimal into `buf`, returning the length.
pub fn write_decimal(mut value: u64, buf: &mut [u8; 8]) -> usize {
    let mut rev = [0_u8; 20];
    let mut n = 0;
    loop {
        rev[n] = b'0' + u8::try_from(value % 10).unwrap_or(0);
        n += 1;
        value /= 10;
        if value == 0 || n == rev.len() {
            break;
        }
    }
    let len = n.min(buf.len());
    for i in 0..len {
        buf[i] = rev[n - 1 - i];
    }
    len
}

/// Remaining playable milliseconds for a media input (honoring active playlist
/// entry precedence, `mark_in_ms`, `mark_out_ms`, and `skip_segments`), or `None`
/// when the input has no bounded end point.
#[must_use]
pub fn media_playable_remaining_ms(record: &InputRecord) -> Option<u64> {
    let duration_ms = match &record.source {
        InputSourceConfig::Playlist { items, .. } => {
            if record.playback.duration_ms > 0 {
                record.playback.duration_ms
            } else {
                let index = record.playback.active_playlist_index.unwrap_or(0);
                items.get(index).map_or(0, |entry| entry.duration_ms)
            }
        }
        _ => record.playback.duration_ms,
    };
    let view = record.active_trim_view();
    let (in_ms, out_ms) = view.bounds(duration_ms);
    if out_ms == 0 {
        return None;
    }
    if record.playback.state == InputState::Completed || record.playback.position_ms >= out_ms {
        return Some(0);
    }
    let pos = record.playback.position_ms.max(in_ms);
    let skipped = view
        .skip_segments
        .iter()
        .map(|s| s.end_ms.min(out_ms).saturating_sub(s.start_ms.max(pos)))
        .fold(0_u64, u64::saturating_add);
    Some((out_ms - pos).saturating_sub(skipped))
}

/// Short ASCII status badge label (`RUN`, `HOLD`, or `IDLE`) for a `RundownStatus`.
#[must_use]
pub const fn rundown_status_label(status: RundownStatus) -> &'static [u8] {
    match status {
        RundownStatus::Running => b"RUN",
        RundownStatus::Held => b"HOLD",
        RundownStatus::Idle => b"IDLE",
    }
}

/// Formats signed milliseconds as `+MM:SS` / `-MM:SS` (or `+H:MM:SS` / `-H:MM:SS`
/// at or above one hour) into `buf` without heap allocation.
pub fn format_signed_duration(ms: i64, buf: &mut [u8; 13]) -> usize {
    buf[0] = if ms < 0 { b'-' } else { b'+' };
    let mut time = [0_u8; 12];
    let len = format_countdown(ms.unsigned_abs() / 1000, &mut time);
    buf[1..=len].copy_from_slice(&time[..len]);
    len + 1
}

/// Formats the active rundown cue timer into `buf` without heap allocation:
/// `REM MM:SS` when remaining >= 0, `+OVR MM:SS` when overtime, or `ELP MM:SS`
/// when untimed. Returns `(len, is_overtime)`.
pub fn format_rundown_cue_timer(
    cue_remaining_ms: Option<i64>,
    cue_elapsed_ms: u64,
    buf: &mut [u8; 18],
) -> (usize, bool) {
    let (prefix, secs, overtime): (&[u8], u64, bool) = match cue_remaining_ms {
        Some(rem) if rem < 0 => (b"+OVR ", rem.unsigned_abs() / 1000, true),
        Some(rem) => (b"REM ", rem.unsigned_abs().div_ceil(1000), false),
        None => (b"ELP ", cue_elapsed_ms / 1000, false),
    };
    let mut time = [0_u8; 12];
    let time_len = format_countdown(secs, &mut time);
    let prefix_len = prefix.len();
    buf[..prefix_len].copy_from_slice(prefix);
    buf[prefix_len..prefix_len + time_len].copy_from_slice(&time[..time_len]);
    (prefix_len + time_len, overtime)
}

/// Sanitizes arbitrary Unicode text into bounded printable ASCII (`0x20..=0x7E`)
/// without heap allocation, collapsing whitespace runs and folding common Latin
/// diacritics. Returns `(written_len, truncated)`.
pub fn sanitize_ascii(input: &str, out: &mut [u8]) -> (usize, bool) {
    let mut len = 0;
    let mut prev_space = true;
    for ch in input.trim().chars() {
        let Some(byte) = ascii_fold_char(ch) else {
            continue;
        };
        if byte == b' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if len == out.len() {
            while len > 0 && out[len - 1] == b' ' {
                len -= 1;
            }
            return (len, true);
        }
        out[len] = byte;
        len += 1;
    }
    while len > 0 && out[len - 1] == b' ' {
        len -= 1;
    }
    (len, false)
}

fn ascii_fold_char(ch: char) -> Option<u8> {
    match ch {
        '\t' | '\n' | '\r' | ' ' | '\u{00A0}' => Some(b' '),
        c if c.is_ascii_graphic() => Some(c as u8),
        c if c.is_control() => None,
        'Á' | 'À' | 'Â' | 'Ã' | 'Ä' | 'Å' => Some(b'A'),
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => Some(b'a'),
        'É' | 'È' | 'Ê' | 'Ë' => Some(b'E'),
        'é' | 'è' | 'ê' | 'ë' => Some(b'e'),
        'Í' | 'Ì' | 'Î' | 'Ï' => Some(b'I'),
        'í' | 'ì' | 'î' | 'ï' => Some(b'i'),
        'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => Some(b'O'),
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => Some(b'o'),
        'Ú' | 'Ù' | 'Û' | 'Ü' => Some(b'U'),
        'ú' | 'ù' | 'û' | 'ü' => Some(b'u'),
        'Ç' => Some(b'C'),
        'ç' => Some(b'c'),
        'Ñ' => Some(b'N'),
        'ñ' => Some(b'n'),
        'Ý' | 'Ÿ' => Some(b'Y'),
        'ý' | 'ÿ' => Some(b'y'),
        '–' | '—' | '−' => Some(b'-'),
        '‘' | '’' => Some(b'\''),
        '“' | '”' => Some(b'"'),
        '…' => Some(b'.'),
        _ => Some(b'?'),
    }
}

// --- Procedural glyph atlas -------------------------------------------------------------

/// Glyph cell width in atlas texels (5 + 1 padding).
pub const GLYPH_CELL_W: u32 = 6;
/// Glyph cell height in atlas texels (7 + 1 padding).
pub const GLYPH_CELL_H: u32 = 8;
/// Glyph bitmap width.
pub const GLYPH_W: u32 = 5;
/// Glyph bitmap height.
pub const GLYPH_H: u32 = 7;
/// Atlas width (16 columns).
pub const ATLAS_W: u32 = 16 * GLYPH_CELL_W;
/// Atlas height (6 rows covering codes `0x20..=0x7F`).
pub const ATLAS_H: u32 = 6 * GLYPH_CELL_H;
/// Atlas code used for the Unicode ellipsis.
pub const ELLIPSIS_CODE: u8 = 0x7F;

/// 5x7 bitmap rows (bit 4 = leftmost column) for an atlas code.
#[must_use]
pub fn glyph_rows(code: u8) -> [u8; 7] {
    let c = code.to_ascii_uppercase();
    match c {
        b' ' => [0; 7],
        b'!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        b'"' => [0x0A, 0x0A, 0, 0, 0, 0, 0],
        b'#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        b'%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        b'&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        b'\'' => [0x04, 0x04, 0, 0, 0, 0, 0],
        b'(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        b')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        b'*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        b'+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        b',' => [0, 0, 0, 0, 0x0C, 0x04, 0x08],
        b'-' => [0, 0, 0, 0x1F, 0, 0, 0],
        b'.' => [0, 0, 0, 0, 0, 0x0C, 0x0C],
        b'/' => [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x00],
        b'0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        b'1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        b'3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        b'4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        b'5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        b'6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        b'7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        b'8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        b'9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        b':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        b';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        b'<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        b'=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        b'>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        b'@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0F],
        b'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        b'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        b'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        b'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        b'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        b'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        b'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        b'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        b'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        b'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        b'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        b'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        b'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        b'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        b'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        b'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        b'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        b'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        b'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        b'Y' => [0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04],
        b'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        b'[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        b'\\' => [0x00, 0x10, 0x08, 0x04, 0x02, 0x01, 0x00],
        b']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        b'_' => [0, 0, 0, 0, 0, 0, 0x1F],
        b'|' => [0x04; 7],
        ELLIPSIS_CODE => [0, 0, 0, 0, 0, 0, 0x15],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
    }
}

/// Builds the `ATLAS_W x ATLAS_H` `R8Unorm` coverage atlas for codes `0x20..=0x7F`.
#[must_use]
pub fn build_glyph_atlas() -> Vec<u8> {
    let mut texels = vec![0_u8; (ATLAS_W * ATLAS_H) as usize];
    for code in 0x20_u8..=0x7F {
        let [x0, y0] = glyph_origin(code);
        for (row, bits) in glyph_rows(code).iter().enumerate() {
            for col in 0..GLYPH_W {
                if bits & (0x10 >> col) != 0 {
                    let x = x0 + col;
                    let y = y0 + row as u32;
                    texels[(y * ATLAS_W + x) as usize] = 255;
                }
            }
        }
    }
    texels
}

/// Atlas texel origin of a glyph code (unsupported codes map to `'?'`).
#[must_use]
pub fn glyph_origin(code: u8) -> [u32; 2] {
    let code = if (0x20..=0x7F).contains(&code) {
        code
    } else {
        b'?'
    };
    let index = u32::from(code - 0x20);
    [(index % 16) * GLYPH_CELL_W, (index / 16) * GLYPH_CELL_H]
}

// --- HUD quad builder -------------------------------------------------------------------

/// Allocation-free appender of HUD quads into a pre-sized instance buffer.
#[derive(Debug)]
pub struct HudBuilder<'a> {
    out: &'a mut Vec<HudInstanceRecord>,
}

impl<'a> HudBuilder<'a> {
    /// Wraps an instance buffer and limits appends to its capacity and `HUD_CAPACITY`.
    pub fn new(out: &'a mut Vec<HudInstanceRecord>) -> Self {
        Self { out }
    }

    fn push(&mut self, record: HudInstanceRecord) {
        if self.out.len() < self.out.capacity().min(HUD_CAPACITY) {
            self.out.push(record);
        }
    }

    /// Solid premultiplied-color rectangle.
    pub fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [f32; 4]) {
        if x1 <= x0 || y1 <= y0 || color[3] <= 0.0 {
            return;
        }
        self.push(HudInstanceRecord {
            rect: [x0, y0, x1, y1],
            color,
            glyph: [0.0; 4],
            reserved: [0.0; 4],
        });
    }

    /// Inside rectangular outline of `thickness` pixels.
    pub fn frame(&mut self, r: [f32; 4], thickness: f32, color: [f32; 4]) {
        let t = thickness;
        self.rect(r[0], r[1], r[2], r[1] + t, color);
        self.rect(r[0], r[3] - t, r[2], r[3], color);
        self.rect(r[0], r[1] + t, r[0] + t, r[3] - t, color);
        self.rect(r[2] - t, r[1] + t, r[2], r[3] - t, color);
    }

    /// One glyph at pixel origin `(x, y)` scaled by integer factor `scale`.
    pub fn glyph(&mut self, x: f32, y: f32, scale: f32, code: u8, color: [f32; 4]) {
        if code == b' ' {
            return;
        }
        let [gx, gy] = glyph_origin(code);
        self.push(HudInstanceRecord {
            rect: [x, y, x + GLYPH_W as f32 * scale, y + GLYPH_H as f32 * scale],
            color,
            glyph: [
                gx as f32,
                gy as f32,
                (gx + GLYPH_W) as f32,
                (gy + GLYPH_H) as f32,
            ],
            reserved: [0.0; 4],
        });
    }

    /// Glyph advance in pixels at `scale`.
    #[must_use]
    pub fn advance(scale: f32) -> f32 {
        GLYPH_CELL_W as f32 * scale
    }

    /// Left-aligned text clipped to `max_width`, truncated on glyph boundaries with an
    /// ellipsis. `parts` are concatenated without allocation. Returns the drawn width.
    pub fn text(
        &mut self,
        x: f32,
        y: f32,
        scale: f32,
        parts: &[&[u8]],
        max_width: f32,
        color: [f32; 4],
    ) -> f32 {
        let adv = Self::advance(scale);
        let total: usize = parts.iter().map(|p| p.len()).sum();
        let fit = if adv > 0.0 {
            (max_width / adv).floor().max(0.0) as usize
        } else {
            0
        };
        let (count, ellipsis) = if total <= fit {
            (total, false)
        } else {
            (fit.saturating_sub(1), fit > 0)
        };
        let mut drawn = 0;
        'outer: for part in parts {
            for &code in *part {
                if drawn == count {
                    break 'outer;
                }
                self.glyph(x + drawn as f32 * adv, y, scale, code, color);
                drawn += 1;
            }
        }
        if ellipsis {
            self.glyph(x + drawn as f32 * adv, y, scale, ELLIPSIS_CODE, color);
            drawn += 1;
        }
        drawn as f32 * adv
    }

    /// One vertical segmented meter bar (bottom at `y1`, full height `h`).
    #[allow(clippy::too_many_arguments)]
    pub fn meter_bar(
        &mut self,
        x0: f32,
        width: f32,
        y1: f32,
        h: f32,
        segment: f32,
        gap: f32,
        reading_rms: f32,
        reading_peak: f32,
        clip: bool,
    ) {
        let rms_h = meter_level(reading_rms) * h;
        let step = (segment + gap).max(1.0);
        let mut y = 0.0;
        while y + segment <= rms_h + 1e-3 && y < h {
            let db = (y + 0.5 * segment) / h * 60.0 - 60.0;
            let color = hex_to_linear(meter_color_hex(db), 1.0);
            self.rect(x0, y1 - y - segment, x0 + width, y1 - y, color);
            y += step;
        }
        let peak_level = meter_level(reading_peak);
        if peak_level > 0.0 {
            let py = y1 - peak_level * h;
            let db = peak_level * 60.0 - 60.0;
            let color = hex_to_linear(meter_color_hex(db), 1.0);
            self.rect(x0, py.max(y1 - h), x0 + width, (py + 1.0).min(y1), color);
        }
        if clip || reading_peak > 1.0 {
            let red = hex_to_linear(COLOR_METER_RED, 1.0);
            self.rect(x0, y1 - h, x0 + width, y1 - h + segment, red);
        }
    }

    /// Stereo meter pair from a reading.
    #[allow(clippy::too_many_arguments)]
    pub fn stereo_meter(
        &mut self,
        right_edge: f32,
        bar_w: f32,
        bar_gap: f32,
        y1: f32,
        h: f32,
        segment: f32,
        seg_gap: f32,
        reading: &StereoMeterReading,
    ) {
        let left_x = right_edge - 2.0 * bar_w - bar_gap;
        let right_x = right_edge - bar_w;
        self.meter_bar(
            left_x,
            bar_w,
            y1,
            h,
            segment,
            seg_gap,
            reading.rms_left,
            reading.peak_left,
            reading.clip,
        );
        self.meter_bar(
            right_x,
            bar_w,
            y1,
            h,
            segment,
            seg_gap,
            reading.rms_right,
            reading.peak_right,
            reading.clip,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_partition_without_gaps() {
        for (w, h) in [(1920, 1080), (641, 361)] {
            for layout in MultiviewLayout::ALL {
                let mut cells = [CellRect::default(); MAX_CELLS];
                let n = layout.cells(w, h, &mut cells);
                assert_eq!(n, layout.cell_count());
                let area: u64 = cells[..n]
                    .iter()
                    .map(|c| u64::from(c.width()) * u64::from(c.height()))
                    .sum();
                assert_eq!(area, u64::from(w) * u64::from(h), "{layout:?} {w}x{h}");
            }
        }
    }

    #[test]
    fn meter_levels_map_dbfs() {
        assert_eq!(meter_level(0.0), 0.0);
        assert_eq!(meter_level(f32::NAN), 0.0);
        assert!((meter_level(1.0) - 1.0).abs() < 1e-6);
        assert!((amplitude_to_dbfs(0.1) + 20.0).abs() < 1e-4);
        assert_eq!(meter_color_hex(-20.0), COLOR_METER_GREEN);
        assert_eq!(meter_color_hex(-10.0), COLOR_METER_YELLOW);
        assert_eq!(meter_color_hex(-4.0), COLOR_METER_RED);
    }

    #[test]
    fn countdown_formats() {
        let mut buf = [0_u8; 12];
        let n = format_countdown(75, &mut buf);
        assert_eq!(&buf[..n], b"01:15");
        let n = format_countdown(3725, &mut buf);
        assert_eq!(&buf[..n], b"1:02:05");
    }

    #[test]
    fn countdown_clamps_large_hours() {
        let mut buf = [0_u8; 12];
        let n = format_countdown(u64::MAX / 1000, &mut buf);
        assert_eq!(&buf[..n], b"999999:25:51");
        let n = format_countdown(3_600_000_000, &mut buf);
        assert_eq!(&buf[..n], b"999999:00:00");
    }

    #[test]
    fn hud_builder_caps_instances() {
        let mut out = Vec::with_capacity(HUD_CAPACITY + 1);
        let mut hud = HudBuilder::new(&mut out);
        for _ in 0..=HUD_CAPACITY {
            hud.rect(0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        }
        assert_eq!(out.len(), HUD_CAPACITY);
    }

    #[test]
    fn text_truncates_with_ellipsis() {
        let mut out = Vec::with_capacity(64);
        let mut hud = HudBuilder::new(&mut out);
        let w = hud.text(0.0, 0.0, 1.0, &[b"ABCDEFGH"], 30.0, [1.0; 4]);
        assert_eq!(w, 30.0);
        assert_eq!(out.len(), 5);
        assert_eq!(out[4].glyph[1], glyph_origin(ELLIPSIS_CODE)[1] as f32);
    }

    #[test]
    fn atlas_has_glyph_coverage() {
        let atlas = build_glyph_atlas();
        let [x, y] = glyph_origin(b'A');
        // Top row of 'A' is 0x0E -> columns 1..=3 lit.
        assert_eq!(atlas[(y * ATLAS_W + x + 1) as usize], 255);
        assert_eq!(atlas[(y * ATLAS_W + x) as usize], 0);
    }

    #[test]
    fn multiview_config_defaults_show_rundown_true() {
        assert!(MultiviewConfig::default().show_rundown);
    }

    #[test]
    fn rundown_status_and_timer_formatting() {
        assert_eq!(rundown_status_label(RundownStatus::Running), b"RUN");
        assert_eq!(rundown_status_label(RundownStatus::Held), b"HOLD");
        assert_eq!(rundown_status_label(RundownStatus::Idle), b"IDLE");

        let mut timer = [0_u8; 18];
        let (n, ovr) = format_rundown_cue_timer(Some(65_001), 0, &mut timer);
        assert_eq!(&timer[..n], b"REM 01:06");
        assert!(!ovr);
        let (n, ovr) = format_rundown_cue_timer(Some(0), 10_000, &mut timer);
        assert_eq!(&timer[..n], b"REM 00:00");
        assert!(!ovr);
        let (n, ovr) = format_rundown_cue_timer(Some(-1), 10_001, &mut timer);
        assert_eq!(&timer[..n], b"+OVR 00:00");
        assert!(ovr);
        let (n, ovr) = format_rundown_cue_timer(Some(-65_000), 75_000, &mut timer);
        assert_eq!(&timer[..n], b"+OVR 01:05");
        assert!(ovr);
        let (n, ovr) = format_rundown_cue_timer(Some(i64::MIN), 0, &mut timer);
        assert!(n > 5 && ovr);
        let (n, ovr) = format_rundown_cue_timer(None, 125_000, &mut timer);
        assert_eq!(&timer[..n], b"ELP 02:05");
        assert!(!ovr);

        let mut signed = [0_u8; 13];
        let n = format_signed_duration(0, &mut signed);
        assert_eq!(&signed[..n], b"+00:00");
        let n = format_signed_duration(75_000, &mut signed);
        assert_eq!(&signed[..n], b"+01:15");
        let n = format_signed_duration(-75_000, &mut signed);
        assert_eq!(&signed[..n], b"-01:15");
        let n = format_signed_duration(-3_665_000, &mut signed);
        assert_eq!(&signed[..n], b"-1:01:05");
        let n = format_signed_duration(i64::MIN, &mut signed);
        assert_eq!(signed[0], b'-');
        assert!(n <= signed.len());
    }

    #[test]
    fn sanitize_ascii_folds_unicode_drops_controls_and_truncates() {
        let mut buf = [0_u8; 48];
        assert_eq!(sanitize_ascii("   \t\n ", &mut buf), (0, false));

        let (n, trunc) = sanitize_ascii("  Abertura — Ao Vivo: Edição  ", &mut buf);
        assert_eq!(&buf[..n], b"Abertura - Ao Vivo: Edicao");
        assert!(!trunc);

        let (n, trunc) = sanitize_ascii("Intro\x00\x1B  🎬 日本語\x7F", &mut buf);
        assert_eq!(&buf[..n], b"Intro ? ???");
        assert!(!trunc);
        assert!(buf[..n].iter().all(|b| (0x20..=0x7E).contains(b)));

        let mut small = [0_u8; 8];
        let (n, trunc) = sanitize_ascii("Segment Alpha Beta", &mut small);
        assert_eq!(&small[..n], b"Segment");
        assert!(trunc);
    }

    #[test]
    fn media_playable_remaining_ms_honors_trims_skips_and_playlist() {
        use openmix_core::{
            CoreCommand, InputCategory, PlaylistEntry, ProductionSettings, SkipSegment,
            StudioEngine,
        };

        let mut studio = StudioEngine::new(ProductionSettings::default());
        let video_id = InputId(uuid::Uuid::from_u128(1));
        studio
            .apply(CoreCommand::AddInput {
                id: Some(video_id),
                title: "Clip".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::VideoFile {
                    path: "clip.mp4".into(),
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        let mut snapshot = studio.snapshot();
        let rec = std::sync::Arc::make_mut(&mut snapshot.inputs[0]);
        assert_eq!(media_playable_remaining_ms(rec), None);

        rec.playback.duration_ms = 10_000;
        rec.playback.mark_in_ms = Some(1_000);
        rec.playback.mark_out_ms = Some(9_000);
        rec.playback.skip_segments = vec![SkipSegment {
            start_ms: 2_000,
            end_ms: 4_000,
            label: None,
        }];
        rec.playback.position_ms = 0;
        assert_eq!(media_playable_remaining_ms(rec), Some(6_000));
        rec.playback.position_ms = 1_500;
        assert_eq!(media_playable_remaining_ms(rec), Some(5_500));
        rec.playback.position_ms = 2_000;
        assert_eq!(media_playable_remaining_ms(rec), Some(5_000));
        rec.playback.position_ms = 3_000;
        assert_eq!(media_playable_remaining_ms(rec), Some(5_000));
        rec.playback.position_ms = 4_000;
        assert_eq!(media_playable_remaining_ms(rec), Some(5_000));
        rec.playback.position_ms = 9_000;
        assert_eq!(media_playable_remaining_ms(rec), Some(0));
        rec.playback.position_ms = 8_999;
        rec.playback.state = InputState::Completed;
        assert_eq!(media_playable_remaining_ms(rec), Some(0));

        // Stale bounds after relinking to a shorter asset clamp without panicking.
        rec.playback.state = InputState::Running;
        rec.playback.duration_ms = 3_000;
        rec.playback.mark_in_ms = Some(5_000);
        rec.playback.mark_out_ms = Some(9_000);
        rec.playback.position_ms = 0;
        assert_eq!(media_playable_remaining_ms(rec), Some(0));
        rec.playback.skip_segments[0].end_ms = 2_500;
        assert_eq!(media_playable_remaining_ms(rec), Some(1));

        // Playlist entry precedence and fallback to input-level marks.
        let mut e0 = PlaylistEntry::new("a.mp4", "A", 12_000);
        e0.mark_in_ms = Some(1_000);
        e0.mark_out_ms = Some(11_000);
        e0.skip_segments = vec![SkipSegment {
            start_ms: 4_000,
            end_ms: 7_000,
            label: None,
        }];
        let e1 = PlaylistEntry::new("b.mp4", "B", 10_000);
        let pl_id = InputId(uuid::Uuid::from_u128(2));
        studio
            .apply(CoreCommand::AddInput {
                id: Some(pl_id),
                title: "Playlist".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::Playlist {
                    items: vec![e0, e1],
                    shuffle: false,
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        let mut pl_snap = studio.snapshot();
        let pl_rec = std::sync::Arc::make_mut(&mut pl_snap.inputs[1]);
        pl_rec.playback.mark_in_ms = Some(2_000);
        pl_rec.playback.mark_out_ms = Some(8_000);
        pl_rec.playback.active_playlist_index = Some(0);
        pl_rec.playback.duration_ms = 12_000;
        pl_rec.playback.position_ms = 1_000;
        // Entry 0 owns [1000, 11000) minus [4000, 7000) = 7000 ms.
        assert_eq!(media_playable_remaining_ms(pl_rec), Some(7_000));

        pl_rec.playback.active_playlist_index = Some(1);
        pl_rec.playback.duration_ms = 10_000;
        pl_rec.playback.position_ms = 2_000;
        // Entry 1 has no marks, so it inherits input-level [2000, 8000) = 6000 ms.
        assert_eq!(media_playable_remaining_ms(pl_rec), Some(6_000));
    }
}
