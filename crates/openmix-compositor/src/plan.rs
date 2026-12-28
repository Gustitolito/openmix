//! `CompositorPlan`: pure-Rust render-graph scheduling.
//!
//! [`CompositorPlan::prepare_tick`] turns an immutable [`StudioSnapshot`] into a
//! fixed-capacity list of [`PassPacket`]s / [`DrawPacket`]s plus one packed uniform
//! arena and HUD instance buffer. After warm-up it performs **zero heap allocations**
//! (verified by `tests/zero_alloc_tick.rs`); the GPU executor merely replays packets.

use std::collections::HashMap;

use bytemuck::Pod;
use openmix_core::{
    AspectFitMode, AudioMeterFrame, FullscreenState, InputId, InputRecord, InputSourceConfig,
    MixId, OutputRoutingSource, OverlayChannelState, OverlayState, RundownState, RundownStatus,
    StudioSnapshot, TestPatternKind, TransitionKind,
};

use crate::color::hex_to_linear;
use crate::config::{CompositorConfig, ReadbackFormat};
use crate::format::{ColorRange, CompositorPixelFormat, FrameColorInfo};
use crate::multiview::{
    COLOR_IDLE, COLOR_LABEL_TEXT, COLOR_METER_GREEN, COLOR_OVERLAY, COLOR_PREVIEW_GREEN,
    COLOR_PROGRAM_RED, COLOR_RUNDOWN_HOLD, CellRect, ELLIPSIS_CODE, GLYPH_H, GLYPH_W, HUD_CAPACITY,
    HudBuilder, MAX_CELLS, MAX_RUNDOWN_HUD_TITLE_CHARS, MultiviewCellSource, MultiviewConfig,
    format_countdown, format_rundown_cue_timer, format_signed_duration,
    media_playable_remaining_ms, rundown_status_label, sanitize_ascii, write_decimal,
};
use crate::transform::Placement;
use crate::transition::{
    MERGE_SIDE_CAPACITY, MergeDraw, MergeRecord, TransitionOptions, fly_rotate_placement,
    plan_merge, slide_dir, transition_params, wipe_angle,
};
use crate::uniforms::{
    BlitUniforms, GradeKeyUniforms, HudInstanceRecord, HudUniforms, NormalizeUniforms,
    PlaceDrawUniforms, source_mode,
};

/// Maximum passes per tick.
pub const MAX_PASSES: usize = 2048;
/// Maximum draws per tick.
pub const MAX_DRAWS: usize = 8192;
/// Maximum uniform records per tick.
pub const MAX_UNIFORM_RECORDS: usize = 4096;

const WHITE: u8 = 0;
const GRAY: u8 = 1;
const BLACK: u8 = 2;
const INPUT_EDGES: u8 = 12;
const AUX_EDGES: u8 = 5;
const TALLY_OFF: u8 = 0;
const TALLY_PROGRAM: u8 = 1;
const TALLY_PREVIEW: u8 = 2;

const TRANSPARENT: [f32; 4] = [0.0, 0.0, 0.0, 0.0];
const OPAQUE_BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub(crate) fn fullscreen_inputs(state: &FullscreenState) -> [(u8, Option<InputId>); 2] {
    [
        (1, state.active, state.source_1),
        (2, state.output_2_active, state.source_2),
    ]
    .map(|(index, active, source)| {
        let input = match (active, source) {
            (true, OutputRoutingSource::Input(id)) => Some(id),
            _ => None,
        };
        (index, input)
    })
}

/// Ring-buffered output surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputSlot {
    VerticalProgram,
    ProgramMain,
    PreviewMain,
    Multiview,
    External,
    /// `0..3` = `Mix2..Mix4`.
    AuxProgram(u8),
    /// `0..3` = `Mix2..Mix4`.
    AuxPreview(u8),
}

impl OutputSlot {
    /// Number of output rings.
    pub const COUNT: usize = 11;

    /// Dense ring index.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::VerticalProgram => 10,
            Self::ProgramMain => 0,
            Self::PreviewMain => 1,
            Self::Multiview => 2,
            Self::External => 3,
            Self::AuxProgram(i) => 4 + i as usize,
            Self::AuxPreview(i) => 7 + i as usize,
        }
    }

    /// Inverse of [`Self::index`].
    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            10 => Some(Self::VerticalProgram),
            0 => Some(Self::ProgramMain),
            1 => Some(Self::PreviewMain),
            2 => Some(Self::Multiview),
            3 => Some(Self::External),
            4..=6 => Some(Self::AuxProgram((index - 4) as u8)),
            7..=9 => Some(Self::AuxPreview((index - 7) as u8)),
            _ => None,
        }
    }

    /// Program output of a mix bus.
    #[must_use]
    pub const fn program(mix: MixId) -> Self {
        match mix {
            MixId::Main => Self::ProgramMain,
            other => Self::AuxProgram(other as u8 - 1),
        }
    }

    /// Preview output of a mix bus.
    #[must_use]
    pub const fn preview(mix: MixId) -> Self {
        match mix {
            MixId::Main => Self::PreviewMain,
            other => Self::AuxPreview(other as u8 - 1),
        }
    }
}

/// Texture sampled by a draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TexRef {
    VerticalBus,
    VerticalLayer(usize),
    /// Linear-premultiplied off-thread open-caption surface for the primary program.
    OpenCaptions,
    /// Linear-premultiplied off-thread open-caption surface for the vertical program.
    VerticalOpenCaptions,
    /// Shared `1x1 (0, 0, 0, 0)`.
    Transparent,
    /// Shared `1x1 (0, 0, 0, 1)`.
    OpaqueBlack,
    GlyphAtlas,
    /// Uploaded producer plane of a pool entry.
    Plane {
        handle: u32,
        plane: u8,
    },
    /// Phase-2 normalized linear premultiplied surface.
    Norm(u32),
    /// Phase-3 composed input canvas.
    Canvas(u32),
    BusProgram(MixId),
    BusPreview(MixId),
    Multiview,
    /// Current tick's write slot of an output ring.
    Output(OutputSlot),
}

/// Render pass color attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetRef {
    VerticalBus,
    VerticalOverlay,
    VerticalLayer(usize),
    Norm(u32),
    Canvas(u32),
    Thumb(u32),
    BusProgram(MixId),
    BusPreview(MixId),
    Multiview,
    Output(OutputSlot),
    /// Stable fullscreen texture, which has no ring or readback consumer.
    Fullscreen(u8),
    Nv12Luma,
    Nv12Chroma,
}

/// Render pipeline variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PipelineKind {
    Normalize,
    Place,
    Transition,
    Blit,
    Resolve,
    Hud,
    Nv12Luma,
    Nv12Chroma,
}

/// One pre-built draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawPacket {
    pub pipeline: PipelineKind,
    pub textures: [TexRef; 3],
    /// Dynamic offset into the uniform arena.
    pub uniform_offset: u32,
    /// `[x, y, w, h]` viewport in target pixels.
    pub viewport: Option<[f32; 4]>,
    /// `[x, y, w, h]` scissor in target pixels.
    pub scissor: Option<[u32; 4]>,
    pub vertex_count: u32,
    /// HUD instance range `[start, end)`.
    pub instances: [u32; 2],
}

/// One render pass (always cleared to `clear`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassPacket {
    pub target: TargetRef,
    pub clear: [f32; 4],
    /// Draw range `[start, end)`.
    pub draws: [u32; 2],
}

/// What the GPU pool currently holds for an input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResidentSource {
    /// No uploaded frame yet.
    Empty,
    /// Planes of the latest complete frame are resident.
    Frames {
        width: u32,
        height: u32,
        color: FrameColorInfo,
    },
}

/// Pool residency of one input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputResidency {
    pub handle: u32,
    pub source: ResidentSource,
}

/// Extent of an input's Phase-2 normalized surface, or `None` when it has no picture.
#[must_use]
pub fn norm_extent(
    source: &InputSourceConfig,
    resident: ResidentSource,
    canvas: [u32; 2],
) -> Option<[u32; 2]> {
    match (source, resident) {
        (
            InputSourceConfig::Blank
            | InputSourceConfig::AudioFile { .. }
            | InputSourceConfig::AudioDevice { .. },
            _,
        ) => None,
        (InputSourceConfig::Color { .. }, _) => Some([1, 1]),
        (_, ResidentSource::Frames { width, height, .. }) => Some([width, height]),
        (
            InputSourceConfig::TestPattern { .. }
            | InputSourceConfig::Virtual { .. }
            | InputSourceConfig::Mix { .. },
            ResidentSource::Empty,
        ) => Some(canvas),
        (_, ResidentSource::Empty) => None,
    }
}

/// Planner configuration.
#[derive(Debug, Clone)]
pub struct PlanConfig {
    pub width: u32,
    pub height: u32,
    pub thumbnail_width: u32,
    pub thumbnail_height: u32,
    /// `limits.min_uniform_buffer_offset_alignment`.
    pub uniform_alignment: u32,
    pub max_inputs: usize,
    pub enable_aux: [bool; 3],
    pub readback: Option<ReadbackFormat>,
    pub external_route: OutputRoutingSource,
    pub multiview: MultiviewConfig,
}

impl PlanConfig {
    /// Derives planner settings from the compositor configuration.
    #[must_use]
    pub fn from_compositor(config: &CompositorConfig, uniform_alignment: u32) -> Self {
        Self {
            width: config.width,
            height: config.height,
            thumbnail_width: config.thumbnail_width,
            thumbnail_height: config.thumbnail_height,
            uniform_alignment,
            max_inputs: config.max_inputs_capacity,
            enable_aux: config.enable_aux_mixes,
            readback: config.readback_format,
            external_route: config.external_route,
            multiview: config.multiview.clone(),
        }
    }

    fn mix_enabled(&self, mix: MixId) -> bool {
        mix == MixId::Main || self.enable_aux[mix.index() - 1]
    }
}

/// Per-tick planner statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlanStats {
    pub passes: u32,
    pub draws: u32,
    pub uniform_bytes: u32,
    pub hud_instances: u32,
    pub cyclic_edges_suppressed: u32,
    pub dropped_draws: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct NodeInfo {
    handle: Option<u32>,
    has_norm: bool,
}

/// Allocation-free render-graph planner.
#[derive(Debug)]
pub struct CompositorPlan {
    vertical_size: Option<[f32; 2]>,
    composing_vertical: bool,
    open_captions_resident: bool,
    vertical_open_captions_resident: bool,
    config: PlanConfig,
    stride: usize,
    residency: HashMap<InputId, InputResidency>,
    passes: Vec<PassPacket>,
    draws: Vec<DrawPacket>,
    arena: Vec<u8>,
    hud: Vec<HudInstanceRecord>,
    node_index: HashMap<InputId, u16>,
    nodes: Vec<NodeInfo>,
    colors: Vec<u8>,
    stack: Vec<(u16, u8)>,
    order: Vec<u16>,
    suppressed: Vec<(u16, u8)>,
    tally: Vec<u8>,
    tally_stack: Vec<u16>,
    merge_a: Vec<MergeRecord>,
    merge_b: Vec<MergeRecord>,
    merge_out: Vec<MergeDraw>,
    merge_sources: [TexRef; 2 * MERGE_SIDE_CAPACITY],
    pass_start: u32,
    input_count: usize,
    stats: PlanStats,
}

impl CompositorPlan {
    /// Pre-sizes every scratch buffer for `config.max_inputs`.
    #[must_use]
    pub fn new(config: PlanConfig) -> Self {
        let stride = Self::stride(config.uniform_alignment);
        let nodes = config.max_inputs + 3;
        let records = Self::record_capacity(config.max_inputs);
        Self {
            vertical_size: None,
            composing_vertical: false,
            open_captions_resident: false,
            vertical_open_captions_resident: false,
            stride,
            residency: HashMap::with_capacity(config.max_inputs * 2),
            passes: Vec::with_capacity(MAX_PASSES.max(nodes * 3 + 64)),
            draws: Vec::with_capacity(MAX_DRAWS.max(records)),
            arena: Vec::with_capacity(records * stride),
            hud: Vec::with_capacity(HUD_CAPACITY),
            node_index: HashMap::with_capacity(nodes * 2),
            nodes: Vec::with_capacity(nodes),
            colors: Vec::with_capacity(nodes),
            stack: Vec::with_capacity(nodes + 1),
            order: Vec::with_capacity(nodes),
            suppressed: Vec::with_capacity(nodes * usize::from(INPUT_EDGES)),
            tally: Vec::with_capacity(nodes),
            tally_stack: Vec::with_capacity(nodes * 12),
            merge_a: Vec::with_capacity(MERGE_SIDE_CAPACITY),
            merge_b: Vec::with_capacity(MERGE_SIDE_CAPACITY),
            merge_out: Vec::with_capacity(2 * MERGE_SIDE_CAPACITY),
            merge_sources: [TexRef::Transparent; 2 * MERGE_SIDE_CAPACITY],
            pass_start: 0,
            input_count: 0,
            stats: PlanStats::default(),
            config,
        }
    }

    /// Planner configuration.
    #[must_use]
    pub fn config(&self) -> &PlanConfig {
        &self.config
    }

    /// Replaces the configuration, reserving scratch storage when capacity grows.
    pub fn set_config(&mut self, config: PlanConfig) {
        if config.max_inputs > self.config.max_inputs
            || config.uniform_alignment != self.config.uniform_alignment
        {
            let residency = std::mem::take(&mut self.residency);
            *self = Self::new(config);
            self.residency.extend(residency);
        } else {
            self.config = config;
        }
    }

    fn stride(alignment: u32) -> usize {
        let alignment = alignment.max(16) as usize;
        256_usize.div_ceil(alignment) * alignment
    }

    fn record_capacity(max_inputs: usize) -> usize {
        // One normalize, one base, ten layers and one thumbnail per input,
        // plus bus compositions, transitions, keyers, HUD and output resolves.
        MAX_UNIFORM_RECORDS.max(max_inputs.saturating_mul(13).saturating_add(192))
    }

    pub(crate) fn required_uniform_capacity(max_inputs: usize, alignment: u32) -> usize {
        Self::record_capacity(max_inputs).saturating_mul(Self::stride(alignment))
    }

    /// Uniform record stride (bytes).
    #[must_use]
    pub fn uniform_stride(&self) -> usize {
        self.stride
    }

    /// Arena capacity in bytes.
    #[must_use]
    pub fn uniform_capacity(&self) -> usize {
        self.arena.capacity()
    }

    /// Registers / updates pool residency for an input.
    pub fn set_residency(&mut self, id: InputId, residency: InputResidency) {
        self.residency.insert(id, residency);
    }

    /// Sets the residency of the independently-uploaded caption planes.  This is
    /// deliberately outside `PlanConfig`: toggling a caption must not clone the
    /// multiview configuration or resize planner scratch storage.
    pub fn set_open_captions_residency(&mut self, primary: bool, vertical: bool) {
        self.open_captions_resident = primary;
        self.vertical_open_captions_resident = vertical;
    }

    /// Forgets an input's residency.
    pub fn remove_residency(&mut self, id: InputId) {
        self.residency.remove(&id);
    }

    /// Current residency of an input.
    #[must_use]
    pub fn residency(&self, id: InputId) -> Option<&InputResidency> {
        self.residency.get(&id)
    }

    /// Passes of the last prepared tick.
    #[must_use]
    pub fn passes(&self) -> &[PassPacket] {
        &self.passes
    }

    /// Draws of the last prepared tick.
    #[must_use]
    pub fn draws(&self) -> &[DrawPacket] {
        &self.draws
    }

    /// Packed uniform arena of the last prepared tick.
    #[must_use]
    pub fn uniform_bytes(&self) -> &[u8] {
        &self.arena
    }

    /// HUD instances of the last prepared tick.
    #[must_use]
    pub fn hud_instances(&self) -> &[HudInstanceRecord] {
        &self.hud
    }

    /// Statistics of the last prepared tick.
    #[must_use]
    pub fn stats(&self) -> PlanStats {
        self.stats
    }

    /// Plans every render-graph phase (2..7) for one tick without heap allocation.
    pub fn prepare_tick(
        &mut self,
        snapshot: &StudioSnapshot,
        meters: &AudioMeterFrame,
    ) -> PlanStats {
        self.passes.clear();
        self.draws.clear();
        self.arena.clear();
        self.hud.clear();
        self.stats = PlanStats::default();

        self.vertical_size = snapshot
            .outputs
            .dual_canvas
            .extent()
            .map(|(w, h)| [w as f32, h as f32]);
        self.index_nodes(snapshot);
        self.topological_order(snapshot);
        self.compute_tally(snapshot);

        // Phases 2-4 (aux buses interleaved in dependency order).
        for i in 0..self.order.len() {
            let node = usize::from(self.order[i]);
            if node < self.input_count {
                self.emit_input(snapshot, node);
            } else {
                let mix = MixId::ALL[node - self.input_count + 1];
                if self.config.mix_enabled(mix) {
                    self.emit_bus(snapshot, mix, Some(node));
                }
            }
        }
        // Phase 4/5: Main buses + downstream overlays.
        self.emit_bus(snapshot, MixId::Main, None);
        // Output resolves.
        let ftb = snapshot.mix(MixId::Main).fade_to_black.progress;
        let ftb = if ftb.is_finite() {
            ftb.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.emit_resolve(
            TargetRef::Output(OutputSlot::ProgramMain),
            TexRef::BusProgram(MixId::Main),
            ftb,
        );
        self.emit_resolve(
            TargetRef::Output(OutputSlot::PreviewMain),
            TexRef::BusPreview(MixId::Main),
            0.0,
        );
        for mix in [MixId::Mix2, MixId::Mix3, MixId::Mix4] {
            if self.config.mix_enabled(mix) {
                self.emit_resolve(
                    TargetRef::Output(OutputSlot::program(mix)),
                    TexRef::BusProgram(mix),
                    0.0,
                );
                self.emit_resolve(
                    TargetRef::Output(OutputSlot::preview(mix)),
                    TexRef::BusPreview(mix),
                    0.0,
                );
            }
        }
        for (index, input) in fullscreen_inputs(&snapshot.outputs.fullscreen) {
            if let Some(id) = input {
                self.emit_resolve(TargetRef::Fullscreen(index), self.canvas_tex(Some(id)), 0.0);
            }
        }
        if self.vertical_size.is_some() {
            self.composing_vertical = true;
            self.emit_vertical(snapshot, ftb);
            self.composing_vertical = false;
        }
        // Phase 6: Multiview + external route.
        self.emit_quad_sources(snapshot);
        self.emit_multiview(snapshot, meters, ftb);
        // A vertical tap can copy the existing portrait resolve directly.
        if self.config.external_route == OutputRoutingSource::VerticalProgram {
            if self.vertical_size.is_some() && self.config.readback == Some(ReadbackFormat::Nv12) {
                self.composing_vertical = true;
                self.emit_nv12(if snapshot.outputs.dual_canvas.follow_main_program {
                    ftb
                } else {
                    0.
                });
                self.composing_vertical = false;
            }
        } else {
            self.emit_external(ftb);
            if self.config.readback == Some(ReadbackFormat::Nv12) {
                self.emit_nv12(ftb);
            }
        }

        self.stats.passes = self.passes.len() as u32;
        self.stats.draws = self.draws.len() as u32;
        self.stats.uniform_bytes = self.arena.len() as u32;
        self.stats.hud_instances = self.hud.len() as u32;
        self.stats.cyclic_edges_suppressed = self.suppressed.len() as u32;
        self.stats
    }

    // --- graph ---------------------------------------------------------------------------

    fn index_nodes(&mut self, snapshot: &StudioSnapshot) {
        self.node_index.clear();
        self.nodes.clear();
        self.input_count = snapshot.inputs.len().min(self.config.max_inputs);
        let canvas = [self.config.width, self.config.height];
        for (i, record) in snapshot.inputs.iter().take(self.input_count).enumerate() {
            self.node_index.insert(record.id, i as u16);
            let residency = self.residency.get(&record.id).copied();
            let has_norm =
                residency.is_some_and(|r| norm_extent(&record.source, r.source, canvas).is_some());
            self.nodes.push(NodeInfo {
                handle: residency.map(|r| r.handle),
                has_norm,
            });
        }
    }

    fn node_of(&self, id: InputId) -> Option<usize> {
        self.node_index.get(&id).map(|&n| usize::from(n))
    }

    fn aux_node(&self, mix: MixId) -> Option<usize> {
        (mix != MixId::Main && self.config.mix_enabled(mix))
            .then(|| self.input_count + mix.index() - 1)
    }

    fn edge_count(&self, node: usize) -> u8 {
        if node < self.input_count {
            INPUT_EDGES
        } else {
            AUX_EDGES
        }
    }

    fn edge_target(&self, snapshot: &StudioSnapshot, node: usize, edge: u8) -> Option<usize> {
        if node < self.input_count {
            let record = &snapshot.inputs[node];
            match edge {
                0..=9 => record.layers.slots[usize::from(edge)]
                    .as_ref()
                    .filter(|layer| layer.visible && layer.opacity > 0.0)
                    .and_then(|layer| self.node_of(layer.source)),
                10 => record
                    .source
                    .virtual_source()
                    .and_then(|id| self.node_of(id)),
                _ => match record.source {
                    InputSourceConfig::Mix { mix } => self.aux_node(mix),
                    _ => None,
                },
            }
        } else {
            let mix = MixId::ALL[node - self.input_count + 1];
            let bus = snapshot.mix(mix);
            let id = match edge {
                0 => bus.program,
                1 => bus.preview,
                2 => bus.active_transition.as_ref().and_then(|t| t.from),
                3 => bus.active_transition.as_ref().and_then(|t| t.to),
                _ => bus
                    .active_transition
                    .as_ref()
                    .and_then(|t| t.kind.stinger_slot())
                    .and_then(|slot| snapshot.transitions.stinger(slot).input_id),
            };
            id.and_then(|id| self.node_of(id))
        }
    }

    /// Iterative 3-color DFS producing a leaves-first order; back-edges are suppressed.
    fn topological_order(&mut self, snapshot: &StudioSnapshot) {
        let total = self.input_count + 3;
        self.colors.clear();
        self.colors.resize(total, WHITE);
        self.order.clear();
        self.stack.clear();
        self.suppressed.clear();
        for root in 0..total {
            if root >= self.input_count
                && self
                    .aux_node(MixId::ALL[root - self.input_count + 1])
                    .is_none()
            {
                continue;
            }
            if self.colors[root] != WHITE {
                continue;
            }
            self.colors[root] = GRAY;
            self.stack.push((root as u16, 0));
            while let Some(&(node, edge)) = self.stack.last() {
                let node_us = usize::from(node);
                if edge >= self.edge_count(node_us) {
                    self.stack.pop();
                    self.colors[node_us] = BLACK;
                    self.order.push(node);
                    continue;
                }
                if let Some(top) = self.stack.last_mut() {
                    top.1 += 1;
                }
                if let Some(target) = self.edge_target(snapshot, node_us, edge) {
                    match self.colors[target] {
                        WHITE => {
                            self.colors[target] = GRAY;
                            self.stack.push((target as u16, 0));
                        }
                        GRAY if self.suppressed.len() < self.suppressed.capacity() => {
                            self.suppressed.push((node, edge));
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn is_suppressed(&self, node: usize, edge: u8) -> bool {
        self.suppressed
            .iter()
            .any(|&(n, e)| usize::from(n) == node && e == edge)
    }

    /// Tally per node without allocation (`Program > Preview > Off`).
    fn compute_tally(&mut self, snapshot: &StudioSnapshot) {
        self.tally.clear();
        self.tally.resize(self.input_count, TALLY_OFF);
        self.tally_stack.clear();
        let main = snapshot.mix(MixId::Main);
        let push = |plan: &mut Self, id: Option<InputId>| {
            if let Some(node) = id.and_then(|id| plan.node_of(id))
                && plan.tally_stack.len() < plan.tally_stack.capacity()
            {
                plan.tally_stack.push(node as u16);
            }
        };
        let config = &snapshot.outputs.dual_canvas;
        if config.enabled && !config.follow_main_program {
            push(self, config.program_input);
        }
        push(self, main.program);
        if let Some(t) = &main.active_transition {
            push(self, t.from);
            push(self, t.to);
        }
        for overlay in &snapshot.overlays {
            if overlay.is_active() {
                push(self, overlay.input);
            }
        }
        let expand = snapshot.production.tally_includes_layers;
        while let Some(node) = self.tally_stack.pop() {
            let node = usize::from(node);
            if self.tally[node] == TALLY_PROGRAM {
                continue;
            }
            self.tally[node] = TALLY_PROGRAM;
            if expand {
                for layer in snapshot.inputs[node].layers.slots.iter().flatten() {
                    if layer.visible
                        && let Some(child) = self.node_of(layer.source)
                        && self.tally_stack.len() < self.tally_stack.capacity()
                    {
                        self.tally_stack.push(child as u16);
                    }
                }
            }
        }
        let mark_preview = |plan: &mut Self, id: Option<InputId>| {
            if let Some(node) = id.and_then(|id| plan.node_of(id))
                && plan.tally[node] == TALLY_OFF
            {
                plan.tally[node] = TALLY_PREVIEW;
            }
        };
        mark_preview(self, main.preview);
        for overlay in &snapshot.overlays {
            if overlay.state == OverlayState::Previewing {
                mark_preview(self, overlay.input);
            }
        }
    }

    // --- packet emission -----------------------------------------------------------------

    fn push_uniform<T: Pod>(&mut self, value: &T) -> Option<u32> {
        let offset = self.arena.len();
        if offset + self.stride > self.arena.capacity() {
            self.stats.dropped_draws += 1;
            return None;
        }
        self.arena.extend_from_slice(bytemuck::bytes_of(value));
        self.arena.resize(offset + self.stride, 0);
        Some(offset as u32)
    }

    fn begin_pass(&mut self, target: TargetRef, clear: [f32; 4]) -> bool {
        if self.passes.len() == self.passes.capacity() {
            self.stats.dropped_draws += 1;
            return false;
        }
        self.pass_start = self.draws.len() as u32;
        self.passes.push(PassPacket {
            target,
            clear,
            draws: [self.pass_start, self.pass_start],
        });
        true
    }

    fn end_pass(&mut self) {
        let end = self.draws.len() as u32;
        if let Some(pass) = self.passes.last_mut() {
            pass.draws[1] = end;
        }
    }

    fn push_draw<T: Pod>(
        &mut self,
        pipeline: PipelineKind,
        textures: [TexRef; 3],
        uniforms: &T,
        vertex_count: u32,
    ) -> Option<usize> {
        if self.draws.len() == self.draws.capacity() {
            self.stats.dropped_draws += 1;
            return None;
        }
        let offset = self.push_uniform(uniforms)?;
        self.draws.push(DrawPacket {
            pipeline,
            textures,
            uniform_offset: offset,
            viewport: None,
            scissor: None,
            vertex_count,
            instances: [0, 1],
        });
        Some(self.draws.len() - 1)
    }

    fn canvas_size(&self) -> [f32; 2] {
        if self.composing_vertical
            && let Some(size) = self.vertical_size
        {
            return size;
        }
        self.main_size()
    }

    fn main_size(&self) -> [f32; 2] {
        [self.config.width as f32, self.config.height as f32]
    }

    fn canvas_tex(&self, id: Option<InputId>) -> TexRef {
        id.and_then(|id| self.node_of(id))
            .and_then(|node| self.nodes[node].handle)
            .map_or(TexRef::Transparent, TexRef::Canvas)
    }

    fn place(
        &mut self,
        source: TexRef,
        second: Option<TexRef>,
        placement: &Placement,
        fx: [f32; 4],
    ) {
        if placement.is_empty() {
            return;
        }
        let uniforms = PlaceDrawUniforms {
            place: placement.to_uniforms(),
            fx,
            fx2: [
                if second.is_some() { 1.0 } else { 0.0 },
                self.canvas_size()[0],
                self.canvas_size()[1],
                0.0,
            ],
        };
        self.push_draw(
            PipelineKind::Place,
            [
                source,
                second.unwrap_or(TexRef::Transparent),
                TexRef::Transparent,
            ],
            &uniforms,
            6,
        );
    }

    fn base_placement(&self, record: &InputRecord) -> Placement {
        let canvas = self.canvas_size();
        let src = match self.residency.get(&record.id).map(|r| r.source) {
            Some(ResidentSource::Frames { width, height, .. }) => [width as f32, height as f32],
            _ => canvas,
        };
        Placement::new(
            &record.transform,
            &record.crop,
            record.fit_mode,
            src,
            canvas,
        )
    }

    fn emit_input(&mut self, snapshot: &StudioSnapshot, node: usize) {
        let Some(handle) = self.nodes[node].handle else {
            return;
        };
        let record = &snapshot.inputs[node];
        // Phase 2: normalize.
        let has_norm =
            self.nodes[node].has_norm && self.emit_normalize(snapshot, node, record, handle);
        self.nodes[node].has_norm = has_norm;
        // Phase 3: base + LayerStack.
        if !self.begin_pass(TargetRef::Canvas(handle), TRANSPARENT) {
            return;
        }
        if has_norm {
            let placement = self.base_placement(record);
            self.place(TexRef::Norm(handle), None, &placement, [0.0; 4]);
        }
        let canvas = self.canvas_size();
        for (slot, layer) in record.layers.slots.iter().enumerate() {
            let Some(layer) = layer else { continue };
            if !layer.visible || layer.opacity <= 0.0 || self.is_suppressed(node, slot as u8) {
                continue;
            }
            let source = self.canvas_tex(Some(layer.source));
            if source == TexRef::Transparent {
                continue;
            }
            let placement = Placement::new(
                &layer.transform,
                &layer.crop,
                AspectFitMode::Letterbox,
                canvas,
                canvas,
            )
            .with_border(&layer.border)
            .with_opacity(layer.opacity);
            self.place(source, None, &placement, [0.0; 4]);
        }
        self.end_pass();
        // Thumbnail.
        let thumb = CellRect {
            x0: 0,
            y0: 0,
            x1: self.config.thumbnail_width,
            y1: self.config.thumbnail_height,
        };
        let rect = thumb.letterbox(canvas[0] / canvas[1]);
        if self.begin_pass(TargetRef::Thumb(handle), OPAQUE_BLACK) {
            self.blit(
                PipelineKind::Resolve,
                TexRef::Canvas(handle),
                rect,
                None,
                0.0,
                [thumb.width() as f32, thumb.height() as f32],
            );
            self.end_pass();
        }
    }

    fn emit_normalize(
        &mut self,
        snapshot: &StudioSnapshot,
        node: usize,
        record: &InputRecord,
        handle: u32,
    ) -> bool {
        let canvas = self.canvas_size();
        let resident = self
            .residency
            .get(&record.id)
            .map_or(ResidentSource::Empty, |r| r.source);
        let mut uniforms = NormalizeUniforms {
            grade: GradeKeyUniforms::from_configs(
                &record.chroma_key,
                &record.luma_key,
                &record.color_correction,
            ),
            mode: [source_mode::RGBA, 0, 0, 0],
            mode2: [0; 4],
            color: [0.0; 4],
            params: [0.0, canvas[0], canvas[1], 0.0],
        };
        let mut textures = [TexRef::Transparent; 3];
        match (&record.source, resident) {
            (InputSourceConfig::Color { rgba }, _) => {
                uniforms.mode[0] = source_mode::COLOR;
                uniforms.color = rgba.map(|c| f32::from(c) / 255.0);
            }
            (InputSourceConfig::Virtual { .. }, ResidentSource::Empty) => {
                if self.is_suppressed(node, 10) {
                    return false;
                }
                let source = self.canvas_tex(record.source.virtual_source());
                if source == TexRef::Transparent {
                    return false;
                }
                uniforms.mode[0] = source_mode::LINEAR_PREMUL;
                textures[0] = source;
            }
            (InputSourceConfig::Mix { mix }, ResidentSource::Empty) => {
                if *mix == MixId::Main
                    || !self.config.mix_enabled(*mix)
                    || self.is_suppressed(node, 11)
                {
                    uniforms.mode[0] = source_mode::COLOR;
                    uniforms.color = OPAQUE_BLACK;
                } else {
                    uniforms.mode[0] = source_mode::LINEAR_PREMUL;
                    textures[0] = TexRef::BusProgram(*mix);
                }
            }
            (InputSourceConfig::TestPattern { pattern, animated }, ResidentSource::Empty) => {
                uniforms.mode[0] = source_mode::PATTERN;
                uniforms.mode2 = [0, pattern_id(*pattern), u32::from(*animated), 0];
                if *animated && *pattern == TestPatternKind::MovingSweep {
                    uniforms.params[0] = (snapshot.clock_us % 2_000_000) as f32 / 1e6;
                }
            }
            (
                _,
                ResidentSource::Frames {
                    width,
                    height,
                    color,
                },
            ) => {
                uniforms.mode = [
                    frame_source_mode(color.format),
                    color.matrix.shader_id(),
                    u32::from(color.range == ColorRange::Limited),
                    if color.format.is_yuv() {
                        0
                    } else {
                        color.alpha.shader_id()
                    },
                ];
                uniforms.mode2[0] =
                    u32::from(color.siting == crate::format::ChromaSiting::Centered);
                uniforms.params[1] = width as f32;
                uniforms.params[2] = height as f32;
                let planes = color.format.plane_count();
                for (plane, tex) in textures.iter_mut().enumerate().take(planes) {
                    *tex = TexRef::Plane {
                        handle,
                        plane: plane as u8,
                    };
                }
            }
            _ => return false,
        }
        if !self.begin_pass(TargetRef::Norm(handle), TRANSPARENT) {
            return false;
        }
        let ok = self
            .push_draw(PipelineKind::Normalize, textures, &uniforms, 3)
            .is_some();
        self.end_pass();
        ok
    }

    #[allow(clippy::too_many_arguments)]
    fn blit(
        &mut self,
        pipeline: PipelineKind,
        source: TexRef,
        rect: [f32; 4],
        scissor: Option<[u32; 4]>,
        ftb: f32,
        dst: [f32; 2],
    ) {
        let canvas = match source {
            TexRef::VerticalBus | TexRef::Output(OutputSlot::VerticalProgram) => {
                self.vertical_size.unwrap_or([1., 1.])
            }
            TexRef::Canvas(_)
            | TexRef::BusProgram(_)
            | TexRef::BusPreview(_)
            | TexRef::Multiview => self.canvas_size(),
            _ => [1.0, 1.0],
        };
        let vw = (rect[2] - rect[0]).max(1.0);
        let vh = (rect[3] - rect[1]).max(1.0);
        let taps = (canvas[0] / vw).max(canvas[1] / vh).ceil().clamp(1.0, 8.0);
        let uniforms = BlitUniforms {
            params: [ftb, taps, 1.0, 1.0],
            src_rect: [0.0, 0.0, 1.0, 1.0],
            matrix: [
                0.2126,
                0.0722,
                1.0,
                f32::from(source == TexRef::Output(OutputSlot::VerticalProgram)),
            ],
            size: [canvas[0], canvas[1], dst[0], dst[1]],
        };
        if let Some(index) = self.push_draw(
            pipeline,
            [source, TexRef::Transparent, TexRef::Transparent],
            &uniforms,
            3,
        ) {
            let draw = &mut self.draws[index];
            draw.viewport = Some([rect[0], rect[1], vw, vh]);
            draw.scissor = scissor;
        }
    }

    fn emit_resolve(&mut self, target: TargetRef, source: TexRef, ftb: f32) {
        if self.begin_pass(target, OPAQUE_BLACK) {
            let size = self.canvas_size();
            self.blit(
                PipelineKind::Resolve,
                source,
                [0.0, 0.0, size[0], size[1]],
                None,
                ftb,
                size,
            );
            self.end_pass();
        }
    }

    fn cut_draw(&mut self, source: TexRef) {
        if source == TexRef::Transparent {
            return;
        }
        let params = transition_params(TransitionKind::Cut, 0.0, &self.transition_options());
        self.push_draw(
            PipelineKind::Transition,
            [source, TexRef::Transparent, TexRef::Transparent],
            &params,
            3,
        );
    }

    fn transition_options(&self) -> TransitionOptions {
        let canvas = self.canvas_size();
        TransitionOptions {
            aspect: canvas[0] / canvas[1],
            ..TransitionOptions::default()
        }
    }

    fn bus_source(&self, aux_node: Option<usize>, edge: u8, id: Option<InputId>) -> TexRef {
        if aux_node.is_some_and(|node| self.is_suppressed(node, edge)) {
            return TexRef::Transparent;
        }
        self.canvas_tex(id)
    }

    /// Sample native footage before the horizontal fit. Synthetic and layered
    /// inputs already have a composed picture in the shared canvas pool.
    fn vertical_picture(
        &self,
        snapshot: &StudioSnapshot,
        id: InputId,
    ) -> Option<(TexRef, Placement)> {
        let node = self.node_of(id)?;
        let record = &snapshot.inputs[node];
        let handle = self.nodes[node].handle?;
        let (tex, src) = if self.nodes[node].has_norm
            && record.layers.slots.iter().all(Option::is_none)
            && !matches!(
                record.source,
                InputSourceConfig::Virtual { .. }
                    | InputSourceConfig::Mix { .. }
                    | InputSourceConfig::Color { .. }
                    | InputSourceConfig::TestPattern { .. }
            )
            && let ResidentSource::Frames { width, height, .. } = self.residency.get(&id)?.source
        {
            (TexRef::Norm(handle), [width as f32, height as f32])
        } else {
            (TexRef::Canvas(handle), self.main_size())
        };
        let f = snapshot.outputs.dual_canvas.framing_for_input(id);
        Some((
            tex,
            Placement::new(&f.transform, &f.crop, f.fit_mode, src, self.canvas_size()),
        ))
    }

    fn vertical_layer(
        &mut self,
        snapshot: &StudioSnapshot,
        id: Option<InputId>,
        slot: usize,
    ) -> TexRef {
        let Some((tex, placement)) = id.and_then(|id| self.vertical_picture(snapshot, id)) else {
            return TexRef::Transparent;
        };
        if !self.begin_pass(TargetRef::VerticalLayer(slot), TRANSPARENT) {
            return TexRef::Transparent;
        }
        self.place(tex, None, &placement, [0.; 4]);
        self.end_pass();
        TexRef::VerticalLayer(slot)
    }

    fn emit_vertical(&mut self, snapshot: &StudioSnapshot, ftb: f32) {
        let v = &snapshot.outputs.dual_canvas;
        let main = snapshot.mix(MixId::Main);
        if let Some(t) = main
            .active_transition
            .as_ref()
            .filter(|_| v.follow_main_program)
        {
            let stinger = t
                .kind
                .stinger_slot()
                .map(|slot| snapshot.transitions.stinger(slot));
            let a = self.vertical_layer(snapshot, t.from, 0);
            let b = self.vertical_layer(snapshot, t.to, 1);
            let s = self.vertical_layer(snapshot, stinger.and_then(|cfg| cfg.input_id), 2);
            let mut options = self.transition_options();
            if let Some(cfg) = stinger {
                options.stinger_cut_point = cfg.cut_point;
            }
            options.stinger_cut_executed = t.stinger_cut_executed;
            if self.begin_pass(TargetRef::VerticalBus, OPAQUE_BLACK) {
                self.emit_transition(
                    snapshot,
                    t.kind,
                    t.progress,
                    t.from,
                    t.to,
                    [a, b, s],
                    &options,
                );
                self.end_pass();
            }
        } else if self.begin_pass(TargetRef::VerticalBus, OPAQUE_BLACK) {
            let id = if v.follow_main_program {
                main.program
            } else {
                v.program_input
            };
            if let Some((tex, placement)) = id.and_then(|id| self.vertical_picture(snapshot, id)) {
                self.place(tex, None, &placement, [0.; 4]);
            }
            self.end_pass();
        }
        for overlay in &snapshot.overlays {
            if v.overlay_mask & (1 << overlay.channel.index()) == 0 || !overlay.is_active() {
                continue;
            }
            let envelope = if overlay.state == OverlayState::OnAir {
                1.
            } else {
                overlay.progress.clamp(0., 1.)
            };
            // Reuse transition scratch after the bus draw. A separate placement
            // keeps layout crop/rotation independent from source framing.
            let source = self.vertical_layer(snapshot, overlay.input, 0);
            if self.begin_pass(TargetRef::VerticalOverlay, TRANSPARENT) {
                self.draw_overlay(snapshot, overlay, envelope, true, source);
                self.end_pass();
            }
        }
        if v.enabled
            && snapshot.captions.config.enabled
            && snapshot.captions.config.open_captions_enabled
            && snapshot.captions.config.open_captions_vertical
            && self.vertical_open_captions_resident
            && self.begin_pass(TargetRef::VerticalOverlay, TRANSPARENT)
        {
            let size = self.vertical_size.unwrap_or([1.0, 1.0]);
            self.blit(
                PipelineKind::Blit,
                TexRef::VerticalOpenCaptions,
                [0.0, 0.0, size[0], size[1]],
                None,
                0.0,
                size,
            );
            self.end_pass();
        }
        self.emit_resolve(
            TargetRef::Output(OutputSlot::VerticalProgram),
            TexRef::VerticalBus,
            if v.follow_main_program { ftb } else { 0. },
        );
    }

    fn emit_bus(&mut self, snapshot: &StudioSnapshot, mix: MixId, aux_node: Option<usize>) {
        let bus = snapshot.mix(mix);
        // Program.
        if self.begin_pass(TargetRef::BusProgram(mix), OPAQUE_BLACK) {
            if let Some(t) = &bus.active_transition {
                let a = self.bus_source(aux_node, 2, t.from);
                let b = self.bus_source(aux_node, 3, t.to);
                let stinger = t
                    .kind
                    .stinger_slot()
                    .map(|slot| snapshot.transitions.stinger(slot))
                    .filter(|_| !aux_node.is_some_and(|node| self.is_suppressed(node, 4)));
                let s = self.canvas_tex(stinger.and_then(|cfg| cfg.input_id));
                let mut options = self.transition_options();
                if let Some(cfg) = stinger {
                    options.stinger_cut_point = cfg.cut_point;
                }
                options.stinger_cut_executed = t.stinger_cut_executed;
                self.emit_transition(
                    snapshot,
                    t.kind,
                    t.progress,
                    (!aux_node.is_some_and(|node| self.is_suppressed(node, 2)))
                        .then_some(t.from)
                        .flatten(),
                    (!aux_node.is_some_and(|node| self.is_suppressed(node, 3)))
                        .then_some(t.to)
                        .flatten(),
                    [a, b, s],
                    &options,
                );
            } else {
                let source = self.bus_source(aux_node, 0, bus.program);
                self.cut_draw(source);
            }
            if mix == MixId::Main {
                for overlay in &snapshot.overlays {
                    let envelope = match overlay.state {
                        OverlayState::OnAir => 1.0,
                        OverlayState::TransitionIn | OverlayState::TransitionOut => {
                            if overlay.progress.is_finite() {
                                overlay.progress.clamp(0.0, 1.0)
                            } else {
                                0.0
                            }
                        }
                        OverlayState::Off | OverlayState::Previewing => continue,
                    };
                    self.emit_overlay(snapshot, overlay, envelope, true);
                }
                if snapshot.captions.config.enabled
                    && snapshot.captions.config.open_captions_enabled
                    && self.open_captions_resident
                {
                    let size = self.canvas_size();
                    self.blit(
                        PipelineKind::Blit,
                        TexRef::OpenCaptions,
                        [0.0, 0.0, size[0], size[1]],
                        None,
                        0.0,
                        size,
                    );
                }
            }
            self.end_pass();
        }
        // Preview.
        if self.begin_pass(TargetRef::BusPreview(mix), OPAQUE_BLACK) {
            let source = self.bus_source(aux_node, 1, bus.preview);
            self.cut_draw(source);
            if mix == MixId::Main {
                for overlay in &snapshot.overlays {
                    if overlay.state == OverlayState::Previewing {
                        self.emit_overlay(snapshot, overlay, 1.0, false);
                    }
                }
            }
            self.end_pass();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_transition(
        &mut self,
        snapshot: &StudioSnapshot,
        kind: TransitionKind,
        progress: f32,
        from: Option<InputId>,
        to: Option<InputId>,
        textures: [TexRef; 3],
        options: &TransitionOptions,
    ) {
        let r = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let [a, b, _] = textures;
        if r <= 0.0 {
            self.cut_draw(a);
            return;
        }
        if r >= 1.0 {
            self.cut_draw(b);
            return;
        }
        let t = options.easing.apply(r);
        match kind {
            TransitionKind::Merge => {
                if !self.emit_merge(snapshot, from, to, t) {
                    let params = transition_params(TransitionKind::Fade, r, options);
                    self.push_draw(PipelineKind::Transition, textures, &params, 3);
                }
            }
            TransitionKind::FlyRotate => {
                let params = transition_params(kind, r, options);
                self.push_draw(PipelineKind::Transition, textures, &params, 3);
                let placement =
                    fly_rotate_placement(self.canvas_size(), t, options.spatial_reverse);
                if b != TexRef::Transparent {
                    self.place(b, None, &placement, [0.0; 4]);
                }
            }
            _ => {
                let params = transition_params(kind, r, options);
                self.push_draw(PipelineKind::Transition, textures, &params, 3);
            }
        }
    }

    /// Collects the flattened draw records of an input composition.
    fn merge_records(&mut self, snapshot: &StudioSnapshot, id: Option<InputId>, side_b: bool) {
        let canvas = self.canvas_size();
        let base = if side_b { MERGE_SIDE_CAPACITY } else { 0 };
        let mut records = std::mem::take(if side_b {
            &mut self.merge_b
        } else {
            &mut self.merge_a
        });
        records.clear();
        if let Some(node) = id.and_then(|id| self.node_of(id)) {
            let record = &snapshot.inputs[node];
            let base_id = record.source.virtual_source().unwrap_or(record.id);
            if self.composing_vertical {
                if let Some((tex, placement)) = self.vertical_picture(snapshot, record.id) {
                    self.merge_sources[base] = tex;
                    records.push(MergeRecord {
                        id: base_id,
                        rank: 0,
                        placement,
                        source: base as u32,
                    });
                }
            } else {
                let norm = match self.nodes[node].handle {
                    Some(handle) if self.nodes[node].has_norm => TexRef::Norm(handle),
                    _ => TexRef::Transparent,
                };
                self.merge_sources[base] = norm;
                records.push(MergeRecord {
                    id: base_id,
                    rank: 0,
                    placement: self.base_placement(record),
                    source: base as u32,
                });
                for (slot, layer) in record.layers.slots.iter().enumerate() {
                    let Some(layer) = layer else { continue };
                    if !layer.visible
                        || layer.opacity <= 0.0
                        || self.is_suppressed(node, slot as u8)
                    {
                        continue;
                    }
                    let key = base + records.len();
                    self.merge_sources[key] = self.canvas_tex(Some(layer.source));
                    records.push(MergeRecord {
                        id: layer.source,
                        rank: slot as u8 + 1,
                        placement: Placement::new(
                            &layer.transform,
                            &layer.crop,
                            AspectFitMode::Letterbox,
                            canvas,
                            canvas,
                        )
                        .with_border(&layer.border)
                        .with_opacity(layer.opacity),
                        source: key as u32,
                    });
                }
            }
        }
        if side_b {
            self.merge_b = records;
        } else {
            self.merge_a = records;
        }
    }

    fn emit_merge(
        &mut self,
        snapshot: &StudioSnapshot,
        from: Option<InputId>,
        to: Option<InputId>,
        t: f32,
    ) -> bool {
        self.merge_records(snapshot, from, false);
        self.merge_records(snapshot, to, true);
        let mut out = std::mem::take(&mut self.merge_out);
        let matched = plan_merge(&self.merge_a, &self.merge_b, t, &mut out);
        if matched > 0 {
            for draw in &out {
                let a = self.merge_sources[draw.source_a as usize];
                let b = draw.source_b.map(|key| self.merge_sources[key as usize]);
                if a == TexRef::Transparent && b.is_none() {
                    continue;
                }
                self.place(a, b, &draw.placement, [0.0, 0.0, 0.0, draw.mix_t]);
            }
        }
        self.merge_out = out;
        matched > 0
    }

    fn emit_overlay(
        &mut self,
        snapshot: &StudioSnapshot,
        overlay: &OverlayChannelState,
        envelope: f32,
        program: bool,
    ) {
        self.draw_overlay(
            snapshot,
            overlay,
            envelope,
            program,
            self.canvas_tex(overlay.input),
        );
    }

    fn draw_overlay(
        &mut self,
        snapshot: &StudioSnapshot,
        overlay: &OverlayChannelState,
        envelope: f32,
        program: bool,
        source: TexRef,
    ) {
        if source == TexRef::Transparent || envelope <= 0.0 {
            return;
        }
        let canvas = self.canvas_size();
        let mut placement = if overlay.layout.full_screen || overlay.zoomed {
            Placement::identity(canvas)
        } else {
            Placement::new(
                &overlay.layout.transform,
                &overlay.layout.crop,
                AspectFitMode::Letterbox,
                canvas,
                canvas,
            )
        };
        let mut fx = [0.0; 4];
        let stinger_slot = overlay.effect.stinger_slot().or(if overlay.is_stinger {
            overlay.stinger_slot
        } else {
            None
        });
        let e = if program { envelope } else { 1.0 };
        let mut stinger_media = None;
        if let Some(slot) = stinger_slot.filter(|_| program) {
            let cfg = snapshot.transitions.stinger(slot);
            if e < cfg.cut_point {
                placement.opacity = 0.0;
            }
            if e < 1.0 {
                stinger_media = cfg.input_id;
            }
        } else if program {
            match overlay.effect {
                TransitionKind::Cut => {}
                TransitionKind::Zoom => {
                    placement.zoom = [placement.zoom[0] * e, placement.zoom[1] * e];
                }
                TransitionKind::Slide
                | TransitionKind::SlideReverse
                | TransitionKind::VerticalSlide => {
                    let v = slide_dir(overlay.effect, false);
                    placement.pan = [
                        placement.pan[0] - 2.0 * (1.0 - e) * v[0],
                        placement.pan[1] - 2.0 * (1.0 - e) * v[1],
                    ];
                }
                TransitionKind::Wipe
                | TransitionKind::WipeReverse
                | TransitionKind::VerticalWipe => {
                    fx = [wipe_angle(overlay.effect, false), e, 1.0, 0.0];
                }
                _ => placement.opacity *= e,
            }
        }
        if placement.opacity > 0.0 {
            self.place(source, None, &placement, fx);
        }
        if let Some(id) = stinger_media {
            if self.composing_vertical {
                if let Some((tex, placement)) = self.vertical_picture(snapshot, id) {
                    self.place(tex, None, &placement, [0.; 4]);
                }
            } else {
                self.place(
                    self.canvas_tex(Some(id)),
                    None,
                    &Placement::identity(canvas),
                    [0.; 4],
                );
            }
        }
    }

    fn external_source(&self, ftb: f32) -> (TexRef, f32) {
        match self.config.external_route {
            OutputRoutingSource::Program | OutputRoutingSource::Mix(MixId::Main) => {
                (TexRef::BusProgram(MixId::Main), ftb)
            }
            OutputRoutingSource::VerticalProgram => (TexRef::VerticalBus, ftb),
            OutputRoutingSource::Preview => (TexRef::BusPreview(MixId::Main), 0.0),
            OutputRoutingSource::Multiview => (TexRef::Multiview, 0.0),
            OutputRoutingSource::Mix(mix) => {
                if self.config.mix_enabled(mix) {
                    (TexRef::BusProgram(mix), 0.0)
                } else {
                    (TexRef::OpaqueBlack, 0.0)
                }
            }
            OutputRoutingSource::Input(id) => (self.canvas_tex(Some(id)), 0.0),
        }
    }

    fn emit_external(&mut self, ftb: f32) {
        let (source, fade) = self.external_source(ftb);
        self.emit_resolve(TargetRef::Output(OutputSlot::External), source, fade);
    }

    fn emit_nv12(&mut self, ftb: f32) {
        let (source, fade) = self.external_source(ftb);
        let size = self.canvas_size();
        let chroma = [
            (size[0] / 2.0).floor().max(1.0),
            (size[1] / 2.0).floor().max(1.0),
        ];
        for (target, pipeline, dst) in [
            (TargetRef::Nv12Luma, PipelineKind::Nv12Luma, size),
            (TargetRef::Nv12Chroma, PipelineKind::Nv12Chroma, chroma),
        ] {
            if self.begin_pass(target, TRANSPARENT) {
                let uniforms = BlitUniforms {
                    params: [fade, 1.0, 0.0, 1.0],
                    src_rect: [0.0, 0.0, 1.0, 1.0],
                    matrix: [0.2126, 0.0722, 1.0, 0.0],
                    size: [size[0], size[1], dst[0], dst[1]],
                };
                self.push_draw(
                    pipeline,
                    [source, TexRef::Transparent, TexRef::Transparent],
                    &uniforms,
                    3,
                );
                self.end_pass();
            }
        }
    }

    // --- Phase 6: multiview --------------------------------------------------------------

    fn cell_source(&self, snapshot: &StudioSnapshot, cell: usize) -> MultiviewCellSource {
        match self.config.multiview.cell_override(cell) {
            MultiviewCellSource::Auto => {}
            MultiviewCellSource::Program => return MultiviewCellSource::MixProgram(MixId::Main),
            MultiviewCellSource::Preview => return MultiviewCellSource::MixPreview(MixId::Main),
            MultiviewCellSource::ReplayChannel(channel) => {
                // The replay input supplies the channel's current video frame.
                return snapshot.inputs.iter().find(|record| {
                    matches!(&record.source, openmix_core::InputSourceConfig::Replay(config) if config.channel == channel)
                }).map_or(MultiviewCellSource::Blank, |record| MultiviewCellSource::Input(record.id));
            }
            source => return source,
        }
        let layout = self.config.multiview.layout;
        let input_index = if layout.has_monitor_row() {
            match cell {
                0 if layout == crate::multiview::MultiviewLayout::ProgramOnly => {
                    return MultiviewCellSource::MixProgram(MixId::Main);
                }
                0 => return MultiviewCellSource::MixPreview(MixId::Main),
                1 => return MultiviewCellSource::MixProgram(MixId::Main),
                n => n - 2,
            }
        } else {
            cell
        };
        snapshot
            .inputs
            .get(input_index)
            .map_or(MultiviewCellSource::Blank, |record| {
                MultiviewCellSource::Input(record.id)
            })
    }

    fn emit_quad_sources(&mut self, snapshot: &StudioSnapshot) {
        for channel in openmix_core::ReplayChannel::ALL {
            let id = channel.quad_surface_id();
            if snapshot.contains_input(id) || !snapshot.wants_replay_quad(channel) {
                continue;
            }
            let Some(&InputResidency {
                handle,
                source:
                    ResidentSource::Frames {
                        width,
                        height,
                        color,
                    },
            }) = self.residency.get(&id)
            else {
                continue;
            };
            if color.format != CompositorPixelFormat::Rgba8 {
                continue;
            }
            let uniforms = NormalizeUniforms {
                grade: GradeKeyUniforms::neutral(),
                mode: [
                    source_mode::RGBA,
                    color.matrix.shader_id(),
                    0,
                    color.alpha.shader_id(),
                ],
                mode2: [0; 4],
                color: [0.0; 4],
                params: [0.0, width as f32, height as f32, 0.0],
            };
            if self.begin_pass(TargetRef::Norm(handle), TRANSPARENT) {
                self.push_draw(
                    PipelineKind::Normalize,
                    [
                        TexRef::Plane { handle, plane: 0 },
                        TexRef::Transparent,
                        TexRef::Transparent,
                    ],
                    &uniforms,
                    3,
                );
                self.end_pass();
            }
        }
    }

    fn cell_texture(&self, source: MultiviewCellSource) -> TexRef {
        match source {
            MultiviewCellSource::MixProgram(mix) if self.config.mix_enabled(mix) => {
                TexRef::BusProgram(mix)
            }
            MultiviewCellSource::MixPreview(mix) if self.config.mix_enabled(mix) => {
                TexRef::BusPreview(mix)
            }
            MultiviewCellSource::VerticalProgram if self.vertical_size.is_some() => {
                TexRef::Output(OutputSlot::VerticalProgram)
            }
            MultiviewCellSource::Input(id) => self.canvas_tex(Some(id)),
            MultiviewCellSource::ReplayQuad(channel) => self.residency.get(&channel.quad_surface_id())
                .filter(|r| matches!(r.source, ResidentSource::Frames { color, .. } if color.format == CompositorPixelFormat::Rgba8))
                .map_or(TexRef::Transparent, |r| TexRef::Norm(r.handle)),
            _ => TexRef::Transparent,
        }
    }

    fn emit_multiview(&mut self, snapshot: &StudioSnapshot, meters: &AudioMeterFrame, ftb: f32) {
        let (w, h) = (self.config.width, self.config.height);
        let mut cells = [CellRect::default(); MAX_CELLS];
        let count = self.config.multiview.layout.cells(w, h, &mut cells);
        let aspect = w as f32 / h as f32;
        if !self.begin_pass(TargetRef::Multiview, OPAQUE_BLACK) {
            return;
        }
        for (i, cell) in cells.iter().enumerate().take(count) {
            let source = self.cell_source(snapshot, i);
            let tex = if matches!(source, MultiviewCellSource::ReplayQuad(channel) if snapshot.contains_input(channel.quad_surface_id()))
            {
                TexRef::Transparent
            } else {
                self.cell_texture(source)
            };
            if tex != TexRef::Transparent && cell.width() > 0 && cell.height() > 0 {
                let rect = cell.letterbox(if source == MultiviewCellSource::VerticalProgram {
                    self.vertical_size.map_or(aspect, |[w, h]| w / h)
                } else {
                    aspect
                });
                self.blit(
                    PipelineKind::Blit,
                    tex,
                    rect,
                    Some([cell.x0, cell.y0, cell.width(), cell.height()]),
                    if source == MultiviewCellSource::MixProgram(MixId::Main) {
                        ftb
                    } else {
                        0.0
                    },
                    [w as f32, h as f32],
                );
            }
        }
        let start = self.hud.len() as u32;
        let mut hud = std::mem::take(&mut self.hud);
        for (i, cell) in cells.iter().enumerate().take(count) {
            let source = self.cell_source(snapshot, i);
            self.build_cell_hud(
                &mut HudBuilder::new(&mut hud),
                snapshot,
                meters,
                *cell,
                source,
                aspect,
            );
        }
        if self.config.multiview.show_rundown && snapshot.rundown.is_active() {
            self.build_rundown_hud(&mut HudBuilder::new(&mut hud), snapshot);
        }
        self.hud = hud;
        let end = self.hud.len() as u32;
        if end > start {
            let uniforms = HudUniforms {
                target: [
                    w as f32,
                    h as f32,
                    crate::multiview::ATLAS_W as f32,
                    crate::multiview::ATLAS_H as f32,
                ],
            };
            if let Some(index) = self.push_draw(
                PipelineKind::Hud,
                [TexRef::GlyphAtlas, TexRef::Transparent, TexRef::Transparent],
                &uniforms,
                6,
            ) {
                self.draws[index].instances = [start, end];
            }
        }
        self.end_pass();
        self.emit_resolve(
            TargetRef::Output(OutputSlot::Multiview),
            TexRef::Multiview,
            0.0,
        );
    }

    fn px(&self, v: f32) -> f32 {
        (v * self.config.height as f32 / 1080.0).round().max(1.0)
    }

    #[allow(clippy::too_many_lines)]
    fn build_cell_hud(
        &self,
        hud: &mut HudBuilder<'_>,
        snapshot: &StudioSnapshot,
        meters: &AudioMeterFrame,
        cell: CellRect,
        source: MultiviewCellSource,
        aspect: f32,
    ) {
        if cell.width() == 0 || cell.height() == 0 {
            return;
        }
        let mv = &self.config.multiview;
        let rect = [
            cell.x0 as f32,
            cell.y0 as f32,
            cell.x1 as f32,
            cell.y1 as f32,
        ];
        let border = self.px(3.0);
        let inner = if mv.show_tally_borders {
            [
                rect[0] + border,
                rect[1] + border,
                rect[2] - border,
                rect[3] - border,
            ]
        } else {
            rect
        };
        let pad = self.px(4.0);
        let label_h = self.px(24.0).min((inner[3] - inner[1]) * 0.5);
        let is_monitor = matches!(
            source,
            MultiviewCellSource::MixProgram(_) | MultiviewCellSource::MixPreview(_)
        );

        if mv.show_safe_guides
            && source == MultiviewCellSource::VerticalProgram
            && let Some([w, h]) = self.vertical_size
        {
            let [x, y, r, b] = cell.letterbox(w / h);
            let (pw, ph) = (r - x, b - y);
            for &[left, top, right, bottom] in snapshot.outputs.dual_canvas.safe_area.guides() {
                hud.frame(
                    [
                        (x + pw * left).round(),
                        (y + ph * top).round(),
                        (r - pw * right).round(),
                        (b - ph * bottom).round(),
                    ],
                    1.,
                    [0.6; 4],
                );
            }
        }
        // 1. Safe guides over the fitted picture.
        if mv.show_safe_guides && is_monitor {
            let pic = cell.letterbox(aspect);
            let white = [0.6, 0.6, 0.6, 0.6];
            let (pw, ph) = (pic[2] - pic[0], pic[3] - pic[1]);
            for inset in [0.05, 0.10] {
                let r = [
                    pic[0] + inset * pw,
                    pic[1] + inset * ph,
                    pic[2] - inset * pw,
                    pic[3] - inset * ph,
                ];
                hud.frame(
                    [r[0].round(), r[1].round(), r[2].round(), r[3].round()],
                    1.0,
                    white,
                );
            }
            let (cx, cy) = (
                f32::midpoint(pic[0], pic[2]).floor(),
                f32::midpoint(pic[1], pic[3]).floor(),
            );
            let (ax, ay) = ((0.02 * pw).round().max(1.0), (0.02 * ph).round().max(1.0));
            hud.rect(cx - ax, cy, cx + ax + 1.0, cy + 1.0, white);
            hud.rect(cx, cy - ay, cx + 1.0, cy + ay + 1.0, white);
        }

        let record = match source {
            MultiviewCellSource::Input(id) => self.node_of(id).map(|n| &*snapshot.inputs[n]),
            _ => None,
        };

        // 2. Label bar, title & countdown.
        if mv.show_labels {
            let bar = [inner[0], inner[3] - label_h, inner[2], inner[3]];
            hud.rect(bar[0], bar[1], bar[2], bar[3], [0.0, 0.0, 0.0, 0.65]);
            let scale = (label_h / 10.0).floor().max(1.0);
            let text_y = bar[1] + ((label_h - 7.0 * scale) * 0.5).floor().max(0.0);
            let text_color = hex_to_linear(COLOR_LABEL_TEXT, 1.0);
            let mut timer_x = bar[2] - pad;
            if let Some(rem_ms) = record.and_then(media_playable_remaining_ms) {
                let rem_s = rem_ms.div_ceil(1000);
                let mut buf = [0_u8; 12];
                let n = format_countdown(rem_s, &mut buf);
                let width = n as f32 * HudBuilder::advance(scale);
                timer_x = bar[2] - pad - width;
                hud.text(timer_x, text_y, scale, &[&buf[..n]], width, text_color);
                timer_x -= pad;
            }
            let text_x = bar[0] + pad;
            let max_w = (timer_x - text_x).max(0.0);
            let mut digits = [0_u8; 8];
            match source {
                MultiviewCellSource::VerticalProgram => {
                    hud.text(text_x, text_y, scale, &[b"PGM 9:16"], max_w, text_color);
                }
                MultiviewCellSource::MixProgram(mix) | MultiviewCellSource::MixPreview(mix) => {
                    let n = write_decimal(mix.index() as u64 + 1, &mut digits);
                    let prefix: &[u8] = if matches!(source, MultiviewCellSource::MixProgram(_)) {
                        b"PGM  Mix "
                    } else {
                        b"PRV  Mix "
                    };
                    hud.text(
                        text_x,
                        text_y,
                        scale,
                        &[prefix, &digits[..n]],
                        max_w,
                        text_color,
                    );
                }
                MultiviewCellSource::Input(_) => {
                    if let Some(record) = record {
                        let n = write_decimal(u64::from(record.slot.get()), &mut digits);
                        hud.text(
                            text_x,
                            text_y,
                            scale,
                            &[&digits[..n], b"  ", record.short_title.as_bytes()],
                            max_w,
                            text_color,
                        );
                    }
                }
                _ => {}
            }
        }

        // 3. Overlay on-air badges.
        if let Some(record) = record {
            let mask = snapshot.overlay_mask_for_input(record.id).bits();
            let scale = (label_h / 10.0).floor().max(1.0);
            let size = 7.0 * scale + 2.0 * self.px(2.0);
            let start_x = inner[0] + pad;
            let right = inner[2]
                - pad
                - if mv.show_audio_meters {
                    self.px(10.0)
                } else {
                    0.0
                };
            let (mut x, mut y) = (start_x, inner[1] + pad);
            let gap = self.px(2.0);
            for (ch, hex) in COLOR_OVERLAY.iter().enumerate() {
                if mask & (1 << ch) != 0 {
                    if x > start_x && x + size > right {
                        x = start_x;
                        y += size + gap;
                    }
                    if x + size > right || y + size > inner[3] - label_h {
                        break;
                    }
                    hud.rect(x, y, x + size, y + size, hex_to_linear(*hex, 1.0));
                    let gx = x + ((size - 5.0 * scale) * 0.5).floor();
                    let gy = y + ((size - 7.0 * scale) * 0.5).floor();
                    hud.glyph(gx, gy, scale, b'1' + ch as u8, [1.0, 1.0, 1.0, 1.0]);
                    x += size + gap;
                }
            }
        }

        // 4. Stereo audio meters.
        if mv.show_audio_meters {
            let reading = match source {
                MultiviewCellSource::Input(id) => meters.inputs.get(&id).copied(),
                MultiviewCellSource::MixProgram(MixId::Main) => {
                    meters.buses.get(mv.program_meter_bus.index()).copied()
                }
                _ => None,
            };
            if let Some(reading) = reading {
                let y1 = if mv.show_labels {
                    inner[3] - label_h - pad
                } else {
                    inner[3] - pad
                };
                let top = inner[1] + pad;
                if y1 > top {
                    hud.stereo_meter(
                        inner[2] - pad,
                        self.px(4.0),
                        self.px(2.0),
                        y1,
                        y1 - top,
                        self.px(2.0),
                        self.px(1.0),
                        &reading,
                    );
                }
            }
        }

        // 5. Inside tally border.
        if mv.show_tally_borders {
            let hex = match source {
                MultiviewCellSource::MixProgram(MixId::Main) => COLOR_PROGRAM_RED,
                MultiviewCellSource::MixPreview(MixId::Main) => COLOR_PREVIEW_GREEN,
                MultiviewCellSource::Input(id) => match self.node_of(id).map(|n| self.tally[n]) {
                    Some(TALLY_PROGRAM) => COLOR_PROGRAM_RED,
                    Some(TALLY_PREVIEW) => COLOR_PREVIEW_GREEN,
                    _ => COLOR_IDLE,
                },
                _ => COLOR_IDLE,
            };
            hud.frame(rect, border, hex_to_linear(hex, 1.0));
        }
    }

    fn rundown_strip_geom(&self) -> Option<RundownStripGeom> {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        let border = if self.config.multiview.show_tally_borders {
            self.px(3.0)
        } else {
            0.0
        };
        let pad = self.px(4.0);
        let margin_x = (w * 0.05).round().max(border + pad).min(w * 0.25);
        let margin_y = (h * 0.015).round().max(border + pad).min(h * 0.25);
        let avail_w = w - 2.0 * margin_x;
        let avail_h = h - 2.0 * margin_y;
        if avail_w < GLYPH_W as f32 || avail_h < GLYPH_H as f32 {
            return None;
        }
        let pad_x = self.px(6.0).min(avail_w * 0.1);
        let pad_y = self.px(3.0).min(avail_h * 0.15);
        let strip_h = self.px(26.0).max(GLYPH_H as f32 + 2.0 * pad_y).min(avail_h);
        let scale = ((strip_h - 2.0 * pad_y) / GLYPH_H as f32).floor().max(1.0);
        if GLYPH_H as f32 * scale > strip_h {
            return None;
        }
        let strip = [margin_x, margin_y, w - margin_x, margin_y + strip_h];
        let content_x0 = strip[0] + pad_x;
        let content_x1 = strip[2] - pad_x;
        if content_x1 <= content_x0 {
            return None;
        }
        let adv = HudBuilder::advance(scale);
        let text_y = strip[1] + ((strip_h - GLYPH_H as f32 * scale) * 0.5).floor().max(0.0);
        let badge_pad_x = pad_x.min((adv * 0.5).floor().max(1.0));
        let badge_pad_y = (text_y - strip[1])
            .min(strip[3] - (text_y + GLYPH_H as f32 * scale))
            .min(self.px(2.0))
            .max(0.0);
        Some(RundownStripGeom {
            strip,
            pill_y: [
                (text_y - badge_pad_y).max(strip[1]),
                (text_y + GLYPH_H as f32 * scale + badge_pad_y).min(strip[3]),
            ],
            content_x0,
            content_x1,
            text_y,
            scale,
            adv,
            gap: (adv * 1.5).round().max(pad_x),
            badge_pad_x,
        })
    }

    fn build_rundown_hud(&self, hud: &mut HudBuilder<'_>, snapshot: &StudioSnapshot) {
        let Some(geom) = self.rundown_strip_geom() else {
            return;
        };
        let rundown = &snapshot.rundown;
        hud.rect(
            geom.strip[0],
            geom.strip[1],
            geom.strip[2],
            geom.strip[3],
            [0.02, 0.02, 0.03, 0.82],
        );

        let status_hex = match rundown.status {
            RundownStatus::Running => COLOR_PREVIEW_GREEN,
            RundownStatus::Held => COLOR_RUNDOWN_HOLD,
            RundownStatus::Idle => COLOR_IDLE,
        };
        let accent_hex = if rundown.has_fault() || rundown.is_overtime() {
            COLOR_PROGRAM_RED
        } else {
            status_hex
        };
        if geom.strip[3] - geom.strip[1] >= GLYPH_H as f32 * geom.scale + 2.0 {
            hud.rect(
                geom.strip[0],
                geom.strip[3] - 1.0,
                geom.strip[2],
                geom.strip[3],
                hex_to_linear(accent_hex, 1.0),
            );
        }

        let text_color = hex_to_linear(COLOR_LABEL_TEXT, 1.0);
        let mut x = draw_rundown_pill(
            hud,
            geom,
            geom.content_x0,
            rundown_status_label(rundown.status),
            hex_to_linear(status_hex, 1.0),
        ) + geom.gap;
        if rundown.has_fault() && x < geom.content_x1 {
            x = draw_rundown_pill(hud, geom, x, b"FLT", hex_to_linear(COLOR_PROGRAM_RED, 1.0))
                + geom.gap;
        }

        // Right-aligned show over/under (`+/-MM:SS`).
        let mut right_limit = geom.content_x1;
        let mut var_buf = [0_u8; 13];
        let var_len = format_signed_duration(rundown.show_variance_ms, &mut var_buf);
        let var_color = match rundown.show_variance_ms.cmp(&0) {
            std::cmp::Ordering::Greater => hex_to_linear(COLOR_PROGRAM_RED, 1.0),
            std::cmp::Ordering::Less => hex_to_linear(COLOR_METER_GREEN, 1.0),
            std::cmp::Ordering::Equal => text_color,
        };
        let full_var_w = (4 + var_len) as f32 * geom.adv;
        let short_var_w = var_len as f32 * geom.adv;
        if x + full_var_w <= right_limit {
            let vx = right_limit - full_var_w;
            hud.text(
                vx,
                geom.text_y,
                geom.scale,
                &[b"SHW ", &var_buf[..var_len]],
                full_var_w + 0.5,
                var_color,
            );
            right_limit = (vx - geom.gap).max(x);
        } else if x + short_var_w <= right_limit {
            let vx = right_limit - short_var_w;
            hud.text(
                vx,
                geom.text_y,
                geom.scale,
                &[&var_buf[..var_len]],
                short_var_w + 0.5,
                var_color,
            );
            right_limit = (vx - geom.gap).max(x);
        }

        draw_rundown_fields(hud, geom, rundown, x, right_limit, text_color);
    }
}

#[derive(Debug, Clone, Copy)]
struct RundownStripGeom {
    strip: [f32; 4],
    pill_y: [f32; 2],
    content_x0: f32,
    content_x1: f32,
    text_y: f32,
    scale: f32,
    adv: f32,
    gap: f32,
    badge_pad_x: f32,
}

fn draw_rundown_pill(
    hud: &mut HudBuilder<'_>,
    geom: RundownStripGeom,
    x: f32,
    label: &[u8],
    bg: [f32; 4],
) -> f32 {
    let text_w = label.len() as f32 * geom.adv;
    let inked_w = (text_w - geom.scale).max(0.0);
    let pill_w = inked_w + 2.0 * geom.badge_pad_x;
    let white = [1.0, 1.0, 1.0, 1.0];
    if x + pill_w <= geom.content_x1 {
        hud.rect(x, geom.pill_y[0], x + pill_w, geom.pill_y[1], bg);
        hud.text(
            x + geom.badge_pad_x,
            geom.text_y,
            geom.scale,
            &[label],
            text_w + 0.5,
            white,
        );
        x + pill_w
    } else {
        let rem = (geom.content_x1 - x).max(0.0);
        x + hud.text(x, geom.text_y, geom.scale, &[label], rem, white)
    }
}

fn draw_rundown_fields(
    hud: &mut HudBuilder<'_>,
    geom: RundownStripGeom,
    rundown: &RundownState,
    mut x: f32,
    right_limit: f32,
    text_color: [f32; 4],
) {
    let mut cue_digits = [0_u8; 8];
    let mut total_digits = [0_u8; 8];
    let mut rem_w = (right_limit - x).max(0.0);
    if rem_w >= geom.adv {
        let drawn = if let Some(num) = rundown.active_cue_number() {
            let n1 = write_decimal(num as u64, &mut cue_digits);
            let n2 = write_decimal(rundown.definition.cues.len() as u64, &mut total_digits);
            hud.text(
                x,
                geom.text_y,
                geom.scale,
                &[b"CUE ", &cue_digits[..n1], b"/", &total_digits[..n2]],
                rem_w,
                text_color,
            )
        } else {
            hud.text(x, geom.text_y, geom.scale, &[b"CUE --"], rem_w, text_color)
        };
        x += drawn + geom.gap;
    }

    let mut timer_buf = [0_u8; 18];
    let (timer_len, is_overtime) = format_rundown_cue_timer(
        rundown.cue_remaining_ms,
        rundown.cue_elapsed_ms,
        &mut timer_buf,
    );
    let timer_color = if is_overtime {
        hex_to_linear(COLOR_PROGRAM_RED, 1.0)
    } else {
        text_color
    };
    rem_w = (right_limit - x).max(0.0);
    if rem_w >= geom.adv {
        let drawn = hud.text(
            x,
            geom.text_y,
            geom.scale,
            &[&timer_buf[..timer_len]],
            rem_w,
            timer_color,
        );
        x += drawn + geom.gap;
    }

    let mut next_digits = [0_u8; 8];
    rem_w = (right_limit - x).max(0.0);
    if rem_w >= geom.adv {
        let drawn = if let Some(next) = rundown.effective_next_cue_number() {
            let nn = write_decimal(next as u64, &mut next_digits);
            hud.text(
                x,
                geom.text_y,
                geom.scale,
                &[b"NXT #", &next_digits[..nn]],
                rem_w,
                text_color,
            )
        } else {
            hud.text(x, geom.text_y, geom.scale, &[b"NXT --"], rem_w, text_color)
        };
        x += drawn + geom.gap;
    }

    rem_w = (right_limit - x).max(0.0);
    if rem_w >= 4.0 * geom.adv
        && let Some(active) = rundown.active_cue()
    {
        let mut title_buf = [0_u8; MAX_RUNDOWN_HUD_TITLE_CHARS];
        let (title_len, truncated) = sanitize_ascii(&active.title, &mut title_buf);
        if title_len > 0 {
            if truncated {
                hud.text(
                    x,
                    geom.text_y,
                    geom.scale,
                    &[b"| ", &title_buf[..title_len], &[ELLIPSIS_CODE]],
                    rem_w,
                    text_color,
                );
            } else {
                hud.text(
                    x,
                    geom.text_y,
                    geom.scale,
                    &[b"| ", &title_buf[..title_len]],
                    rem_w,
                    text_color,
                );
            }
        }
    }
}

const fn frame_source_mode(format: CompositorPixelFormat) -> u32 {
    match format {
        CompositorPixelFormat::Rgba8 | CompositorPixelFormat::Bgra8 => source_mode::RGBA,
        CompositorPixelFormat::Nv12 | CompositorPixelFormat::P010Le => source_mode::NV12,
        CompositorPixelFormat::Yuv420p => source_mode::I420,
        CompositorPixelFormat::Uyvy => source_mode::UYVY,
        CompositorPixelFormat::Yuy2 => source_mode::YUY2,
    }
}

const fn pattern_id(pattern: TestPatternKind) -> u32 {
    match pattern {
        TestPatternKind::SmpteBars => 0,
        TestPatternKind::ColorBars75 => 1,
        TestPatternKind::Checkerboard => 2,
        TestPatternKind::MovingSweep => 3,
        TestPatternKind::Grid => 4,
    }
}

#[cfg(test)]
mod tests {
    use std::hint::black_box;
    use std::sync::Arc;

    use openmix_core::{
        CoreCommand, CueId, InputCategory, PlaylistEntry, ProductionSettings, RundownCue,
        RundownCueAction, RundownDefinition, RundownFault, RundownFaultKind, SkipSegment,
        StudioEngine,
    };
    use uuid::Uuid;

    use super::*;
    use crate::multiview::{GLYPH_CELL_H, GLYPH_CELL_W, MultiviewLayout};

    fn plan_for(width: u32, height: u32, multiview: MultiviewConfig) -> CompositorPlan {
        let cfg = CompositorConfig {
            width,
            height,
            multiview,
            ..CompositorConfig::default()
        };
        CompositorPlan::new(PlanConfig::from_compositor(&cfg, 256))
    }

    fn decode_glyphs_left_to_right(records: &[HudInstanceRecord]) -> Vec<u8> {
        let mut glyphs: Vec<(f32, u8)> = records
            .iter()
            .filter(|rec| rec.glyph[2] > rec.glyph[0])
            .map(|rec| {
                let col = rec.glyph[0] as u32 / GLYPH_CELL_W;
                let row = rec.glyph[1] as u32 / GLYPH_CELL_H;
                (rec.rect[0], 0x20_u8 + (row * 16 + col) as u8)
            })
            .collect();
        glyphs.sort_by(|a, b| a.0.total_cmp(&b.0));
        glyphs.into_iter().map(|(_, code)| code).collect()
    }

    fn active_rundown_snapshot(title: &str) -> StudioSnapshot {
        let mut studio = StudioEngine::new(ProductionSettings::default());
        for n in 1_u128..=4 {
            studio
                .apply(CoreCommand::AddInput {
                    id: Some(InputId(Uuid::from_u128(n))),
                    title: format!("Cam {n}"),
                    short_title: None,
                    category: InputCategory::None,
                    source: InputSourceConfig::Color {
                        rgba: [20, 40, 80, 255],
                    },
                    insert_at: None,
                    auto_assign_bus: n == 1,
                })
                .unwrap();
        }
        let mut snapshot = studio.snapshot();
        let c1 = CueId(Uuid::from_u128(101));
        let c2 = CueId(Uuid::from_u128(102));
        let mut cue1 = RundownCue::new(c1, title, RundownCueAction::SegmentMarker);
        cue1.planned_duration_ms = 30_000;
        let mut cue2 = RundownCue::new(c2, "Next Segment", RundownCueAction::SegmentMarker);
        cue2.planned_duration_ms = 45_000;
        snapshot.rundown = RundownState {
            definition: RundownDefinition {
                name: "Evening News".into(),
                auto_advance_enabled: true,
                auto_preview_next: true,
                cues: vec![cue1, cue2],
            }
            .into(),
            status: RundownStatus::Running,
            active_cue_id: Some(c1),
            next_cue_id: Some(c2),
            cue_planned_ms: 30_000,
            cue_elapsed_ms: 5_000,
            cue_remaining_ms: Some(25_000),
            show_planned_total_ms: 75_000,
            show_elapsed_ms: 5_000,
            show_variance_ms: -8_000,
            fault: None,
            cue_faults: std::sync::Arc::default(),
        };
        snapshot
    }

    #[test]
    fn idle_rundown_preserves_default_hud_instances() {
        let snapshot = StudioSnapshot::new(ProductionSettings::default());
        assert!(!snapshot.rundown.is_active());

        let meters = AudioMeterFrame::default();
        let mut default_plan = plan_for(1920, 1080, MultiviewConfig::default());
        let mut hidden_plan = plan_for(
            1920,
            1080,
            MultiviewConfig {
                show_rundown: false,
                ..MultiviewConfig::default()
            },
        );
        default_plan.prepare_tick(&snapshot, &meters);
        hidden_plan.prepare_tick(&snapshot, &meters);
        assert_eq!(default_plan.hud_instances(), hidden_plan.hud_instances());
    }

    #[test]
    fn active_rundown_strip_renders_fields_within_safe_margins_and_toggles() {
        let mut snapshot = active_rundown_snapshot("Abertura — Ao Vivo 🎬 日本語");
        let meters = AudioMeterFrame::default();

        let mut plan_on = plan_for(1920, 1080, MultiviewConfig::default());
        let mut plan_off = plan_for(
            1920,
            1080,
            MultiviewConfig {
                show_rundown: false,
                ..MultiviewConfig::default()
            },
        );
        plan_on.prepare_tick(&snapshot, &meters);
        plan_off.prepare_tick(&snapshot, &meters);
        let base_len = plan_off.hud_instances().len();
        let strip_records = &plan_on.hud_instances()[base_len..];
        assert!(!strip_records.is_empty(), "expected rundown glyphs");

        let geom = plan_on.rundown_strip_geom().unwrap();
        for rec in strip_records {
            assert!(rec.rect[0] >= geom.strip[0] && rec.rect[2] <= geom.strip[2]);
            assert!(rec.rect[1] >= geom.strip[1] && rec.rect[3] <= geom.strip[3]);
            assert!(rec.rect[0] < rec.rect[2] && rec.rect[1] < rec.rect[3]);
        }

        let text = String::from_utf8(decode_glyphs_left_to_right(strip_records)).unwrap();
        assert!(
            text.starts_with("RUNCUE1/2REM00:25NXT#2|Abertura-AoVivo????"),
            "{text}"
        );
        assert!(text.ends_with("SHW-00:08"), "{text}");

        // Switch to Held + overtime + fault + no next cue.
        snapshot.rundown.status = RundownStatus::Held;
        snapshot.rundown.next_cue_id = None;
        snapshot.rundown.cue_remaining_ms = Some(-12_000);
        snapshot.rundown.show_variance_ms = 15_000;
        snapshot.rundown.fault = Some(RundownFault {
            cue_id: snapshot.rundown.active_cue_id,
            kind: RundownFaultKind::InvalidTarget,
            detail: "missing".into(),
        });
        plan_on.prepare_tick(&snapshot, &meters);
        plan_off.prepare_tick(&snapshot, &meters);
        let held_records = &plan_on.hud_instances()[plan_off.hud_instances().len()..];
        let held_text = String::from_utf8(decode_glyphs_left_to_right(held_records)).unwrap();
        assert!(
            held_text.starts_with("HOLDFLTCUE1/2+OVR00:12NXT--"),
            "{held_text}"
        );
        assert!(held_text.ends_with("SHW+00:15"), "{held_text}");
    }

    #[test]
    fn rundown_hud_zero_alloc_and_bounded_across_layouts_and_resolutions() {
        let long_title = "Abertura — Especial Ao Vivo 🎬 日本語 ".repeat(6);
        let mut snapshot = active_rundown_snapshot(&long_title);
        let meters = AudioMeterFrame::default();

        for (w, h) in [(1920, 1080), (1280, 720), (641, 361), (64, 64)] {
            for layout in MultiviewLayout::ALL {
                let mut plan = plan_for(
                    w,
                    h,
                    MultiviewConfig {
                        layout,
                        ..MultiviewConfig::default()
                    },
                );
                let stats = plan.prepare_tick(&snapshot, &meters);
                assert_eq!(stats.dropped_draws, 0, "{layout:?} {w}x{h}");
                assert!(stats.hud_instances as usize <= HUD_CAPACITY);
                if let Some(geom) = plan.rundown_strip_geom() {
                    assert!(geom.strip[0] >= 0.0 && geom.strip[2] <= w as f32);
                    assert!(geom.strip[1] >= 0.0 && geom.strip[3] <= h as f32);
                }
            }
        }

        let mut plan = plan_for(1920, 1080, MultiviewConfig::default());
        plan.prepare_tick(&snapshot, &meters);
        let counts = allocation_counter::measure(|| {
            for (tick, layout) in (0_u32..48).zip(MultiviewLayout::ALL.into_iter().cycle()) {
                plan.config.multiview.layout = layout;
                snapshot.clock_us = u64::from(tick) * 16_667;
                snapshot.rundown.cue_elapsed_ms = u64::from(tick) * 500;
                snapshot.rundown.cue_remaining_ms = Some(10_000 - i64::from(tick) * 500);
                snapshot.rundown.show_variance_ms = i64::from(tick) * 250 - 2_000;
                let stats = black_box(plan.prepare_tick(&snapshot, &meters));
                assert_eq!(stats.dropped_draws, 0);
                assert!(stats.hud_instances > 0);
                assert!(stats.hud_instances as usize <= HUD_CAPACITY);
            }
        });
        assert_eq!(counts.count_total, 0, "{counts:?}");
    }

    #[test]
    fn multiview_media_timer_uses_effective_playable_remaining() {
        let mut studio = StudioEngine::new(ProductionSettings::default());
        let clip_id = InputId(Uuid::from_u128(201));
        studio
            .apply(CoreCommand::AddInput {
                id: Some(clip_id),
                title: "Clip".into(),
                short_title: Some("CL".into()),
                category: InputCategory::None,
                source: InputSourceConfig::VideoFile {
                    path: "clip.mp4".into(),
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        let mut entry = PlaylistEntry::new("pl.mp4", "PL", 40_000);
        entry.mark_in_ms = Some(2_000);
        entry.mark_out_ms = Some(32_000);
        entry.skip_segments = vec![SkipSegment {
            start_ms: 10_000,
            end_ms: 20_000,
            label: None,
        }];
        let pl_id = InputId(Uuid::from_u128(202));
        studio
            .apply(CoreCommand::AddInput {
                id: Some(pl_id),
                title: "Playlist".into(),
                short_title: Some("PL".into()),
                category: InputCategory::None,
                source: InputSourceConfig::Playlist {
                    items: vec![entry],
                    shuffle: false,
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        let mut snapshot = studio.snapshot();
        {
            let clip = Arc::make_mut(&mut snapshot.inputs[0]);
            clip.playback.duration_ms = 65_000;
            clip.playback.mark_in_ms = Some(5_000);
            clip.playback.mark_out_ms = Some(55_000);
            clip.playback.skip_segments = vec![SkipSegment {
                start_ms: 10_000,
                end_ms: 30_000,
                label: None,
            }];
            clip.playback.position_ms = 5_000;
        }
        {
            let pl = Arc::make_mut(&mut snapshot.inputs[1]);
            pl.playback.active_playlist_index = Some(0);
            pl.playback.duration_ms = 40_000;
            pl.playback.position_ms = 2_000;
        }

        let mut plan = plan_for(
            1920,
            1080,
            MultiviewConfig {
                layout: MultiviewLayout::Grid2x2,
                show_tally_borders: false,
                show_audio_meters: false,
                show_safe_guides: false,
                show_rundown: false,
                ..MultiviewConfig::default()
            },
        );
        plan.prepare_tick(&snapshot, &AudioMeterFrame::default());
        // Cell 0 is top-left [0, 960) x [0, 540), cell 1 is top-right [960, 1920) x [0, 540).
        let cell0: Vec<HudInstanceRecord> = plan
            .hud_instances()
            .iter()
            .copied()
            .filter(|r| r.rect[0] < 960.0 && r.rect[1] < 540.0)
            .collect();
        let cell1: Vec<HudInstanceRecord> = plan
            .hud_instances()
            .iter()
            .copied()
            .filter(|r| r.rect[0] >= 960.0 && r.rect[1] < 540.0)
            .collect();
        let text0 = String::from_utf8(decode_glyphs_left_to_right(&cell0)).unwrap();
        let text1 = String::from_utf8(decode_glyphs_left_to_right(&cell1)).unwrap();
        // Raw end - pos would be 00:50 and 00:30; playable remaining is 00:30 and 00:20.
        assert_eq!(text0, "1CL00:30");
        assert_eq!(text1, "2PL00:20");
    }
}
