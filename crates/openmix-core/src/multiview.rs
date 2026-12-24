//! Persisted `MultiView` routing, HUD settings, and layout geometry.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{AudioBusId, CoreError, InputId, MixId, ReplayChannel};

pub const MAX_CELLS: usize = 26;
pub(crate) const CELL_KEYS: [&str; MAX_CELLS] = [
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17",
    "18", "19", "20", "21", "22", "23", "24", "25", "26",
];

/// Multiview monitor wall arrangement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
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
    Grid6x4,
    /// Top: Preview + Program; bottom: 3x8 inputs.
    TopPreviewProgram24,
    /// Side-by-side Preview (left) + Program (right).
    PreviewProgramSplit,
    /// Full-screen Main Program monitor.
    ProgramOnly,
}

impl MultiviewLayout {
    /// Every layout.
    pub const ALL: [Self; 10] = [
        Self::TopPreviewProgram8,
        Self::TopPreviewProgram10,
        Self::TopPreviewProgram16,
        Self::Grid2x2,
        Self::Grid3x3,
        Self::Grid4x4,
        Self::Grid6x4,
        Self::TopPreviewProgram24,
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
            Self::Grid6x4 => 24,
            Self::TopPreviewProgram24 => 26,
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
            Self::TopPreviewProgram8
            | Self::TopPreviewProgram10
            | Self::TopPreviewProgram16
            | Self::TopPreviewProgram24 => {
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
                    if self == Self::TopPreviewProgram24 {
                        3
                    } else {
                        2
                    },
                );
            }
            Self::Grid2x2 => grid(full, 2, 2),
            Self::Grid3x3 => grid(full, 3, 3),
            Self::Grid4x4 => grid(full, 4, 4),
            Self::Grid6x4 => grid(full, 6, 4),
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
                | Self::TopPreviewProgram24
                | Self::PreviewProgramSplit
                | Self::ProgramOnly
        )
    }
}

/// Source displayed by one multiview cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum MultiviewCellSource {
    #[default]
    Auto,
    Program,
    VerticalProgram,
    Preview,
    Input(InputId),
    MixProgram(MixId),
    MixPreview(MixId),
    ReplayChannel(ReplayChannel),
    ReplayQuad(ReplayChannel),
    Blank,
}

/// Multiview layout, routing overrides, and HUD visibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MultiviewConfig {
    pub layout: MultiviewLayout,
    /// One-based cell keys. Unspecified cells use the layout’s default routing.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cell_overrides: BTreeMap<String, MultiviewCellSource>,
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
            cell_overrides: BTreeMap::new(),
            show_labels: true,
            show_audio_meters: true,
            show_tally_borders: true,
            show_safe_guides: true,
            show_rundown: true,
            program_meter_bus: AudioBusId::Master,
        }
    }
}

impl MultiviewConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    #[must_use]
    pub fn cell_override(&self, cell: usize) -> MultiviewCellSource {
        CELL_KEYS
            .get(cell)
            .and_then(|&key| self.cell_overrides.get(key))
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn validate(
        &self,
        mut require_input: impl FnMut(InputId) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        for (key, source) in &self.cell_overrides {
            if !CELL_KEYS.contains(&key.as_str()) {
                return Err(CoreError::InvalidParameter {
                    field: "cell_overrides",
                    detail: "expected cell keys 1 through 26".into(),
                });
            }
            if let MultiviewCellSource::Input(id) = *source {
                require_input(id)?;
            }
        }
        Ok(())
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
    #[allow(
        clippy::cast_precision_loss,
        reason = "Production raster sizes fit in f32"
    )]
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
