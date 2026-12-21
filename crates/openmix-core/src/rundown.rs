//! Validated live show rundown definition, runtime state, timing helpers, and
//! target health diagnostics.
//!
//! Persistent show definitions ([`RundownDefinition`], [`RundownCue`],
//! [`RundownCueAction`]) are separated cleanly from ephemeral operator execution
//! state ([`RundownState`]) so future `v1.3.0` playout schedulers can reuse the
//! cue model directly without schema breakage.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::data::DataSourceId;
use crate::error::CoreError;
use crate::ids::{InputId, OverlayChannel, StingerSlot};
use crate::input::{InputKind, InputRecord, InputSourceConfig};
use crate::snapshot::StudioSnapshot;
use crate::switcher::TransitionKind;
use crate::title::TitlePlaybackPhase;
use crate::trim::CueId;
use crate::validate::duration_ms;

/// Maximum number of cues permitted in a single rundown.
pub const MAX_RUNDOWN_CUES: usize = 2048;
/// Maximum Unicode scalar values in [`RundownDefinition::name`].
pub const MAX_RUNDOWN_NAME_CHARS: usize = 128;
/// Maximum Unicode scalar values in [`RundownCue::title`].
pub const MAX_RUNDOWN_TITLE_CHARS: usize = 128;
/// Maximum Unicode scalar values in [`RundownCue::notes`].
pub const MAX_RUNDOWN_NOTES_CHARS: usize = 1024;
/// Maximum `planned_duration_ms` accepted for a single cue (7 days in ms).
pub const MAX_CUE_DURATION_MS: u64 = 7 * 86_400_000;

/// How an active [`RundownCue`] advances when global `auto_advance_enabled` is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CueAdvanceMode {
    /// Operator advances explicitly with `GO` or `JumpAndGo`.
    #[default]
    Manual,
    /// Advances automatically when `planned_duration_ms > 0` and
    /// `cue_elapsed_ms >= planned_duration_ms`.
    AutoOnDuration,
    /// Advances automatically when the cue's target media input/entry emits
    /// `InputPlaybackCompleted` (honoring its trim/skip bounds).
    AutoOnMediaComplete,
}

/// Ephemeral execution status of the live show rundown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RundownStatus {
    /// Disarmed; timers do not advance and auto-advance never fires.
    #[default]
    Idle,
    /// Active cue is on air; timers advance and auto-advance is eligible.
    Running,
    /// Active cue remains on air and timers continue advancing, but auto-advance is suppressed.
    Held,
}

/// Optional transition override for a [`RundownCueAction::SwitchProgram`] cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RundownTransitionOverride {
    pub kind: TransitionKind,
    /// Optional duration in ms (`0..=30_000`; `None` uses the engine default or stinger config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u32>,
}

/// Overlay operation paired atomically with a [`RundownCueAction::SwitchProgram`] cue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairedOverlayAction {
    /// Brings `input_id` onto `channel` (`OverlayIn`).
    OverlayIn {
        channel: OverlayChannel,
        input_id: InputId,
    },
    /// Transitions `channel` out (`OverlayOut`).
    OverlayOut { channel: OverlayChannel },
    /// Toggles `input_id` on `channel` (`OverlayToggle`).
    OverlayToggle {
        channel: OverlayChannel,
        input_id: InputId,
    },
    /// Immediately cuts `channel` off (`OverlayOff`).
    OverlayOff { channel: OverlayChannel },
    /// Clears all overlay channels (`OverlayAllOff`).
    ClearAll {
        #[serde(default)]
        immediate: bool,
    },
}

/// Standalone overlay operation for [`RundownCueAction::OverlayControl`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RundownOverlayOperation {
    In,
    Out,
    Toggle,
    Off,
}

/// Media transport operation for [`RundownCueAction::MediaPlayback`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RundownMediaOperation {
    Play,
    Restart,
    Pause,
}

/// Data source row selection or step for [`RundownCueAction::DataSourceRow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RundownDataRowOperation {
    /// Selects a 0-based row (`SetDataSourceRow`).
    Select { row: usize },
    /// Steps the current row by `delta` (`StepDataSourceRow`).
    Step { delta: i32 },
}

/// Validated action payload executed when a [`RundownCue`] fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RundownCueAction {
    /// Cut or transition an input onto Main Program, with optional playlist/cue pre-seek
    /// and an optional overlay operation paired atomically.
    SwitchProgram {
        input_id: InputId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        playlist_index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cue_point_id: Option<CueId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        overlay_action: Option<PairedOverlayAction>,
    },
    /// Bring in, transition out, toggle, or cut off an overlay channel (`Channel1..Channel8`).
    OverlayControl {
        channel: OverlayChannel,
        operation: RundownOverlayOperation,
        /// Required for `In` and `Toggle`; ignored for `Out` and `Off`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_id: Option<InputId>,
    },
    /// Play, restart, or pause a time-based media input or playlist entry.
    MediaPlayback {
        input_id: InputId,
        operation: RundownMediaOperation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        playlist_index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cue_point_id: Option<CueId>,
    },
    /// Trigger an explicit title animation phase (`Intro`, `Outro`, `Hold`, `Hidden`).
    TitleAnimation {
        input_id: InputId,
        phase: TitlePlaybackPhase,
    },
    /// Select or step a live data source row.
    DataSourceRow {
        source_id: DataSourceId,
        operation: RundownDataRowOperation,
    },
    /// Timed live segment (for example host intro or Q&A) that tracks timers without
    /// modifying switcher buses or overlays.
    SegmentMarker,
}

impl RundownCueAction {
    /// Input switched onto Main Program by this action, if it is a `SwitchProgram`.
    #[must_use]
    pub const fn switch_program_input(&self) -> Option<InputId> {
        match self {
            Self::SwitchProgram { input_id, .. } => Some(*input_id),
            _ => None,
        }
    }

    /// Primary input referenced by this action, if any.
    #[must_use]
    pub const fn target_input_id(&self) -> Option<InputId> {
        match self {
            Self::SwitchProgram { input_id, .. }
            | Self::MediaPlayback { input_id, .. }
            | Self::TitleAnimation { input_id, .. } => Some(*input_id),
            Self::OverlayControl {
                operation: RundownOverlayOperation::In | RundownOverlayOperation::Toggle,
                input_id,
                ..
            } => *input_id,
            Self::OverlayControl { .. } | Self::DataSourceRow { .. } | Self::SegmentMarker => None,
        }
    }

    /// Media input (and optional playlist index) watched by `CueAdvanceMode::AutoOnMediaComplete`.
    #[must_use]
    pub const fn media_completion_target(&self) -> Option<(InputId, Option<usize>)> {
        match self {
            Self::SwitchProgram {
                input_id,
                playlist_index,
                ..
            }
            | Self::MediaPlayback {
                input_id,
                playlist_index,
                ..
            } => Some((*input_id, *playlist_index)),
            Self::OverlayControl {
                operation: RundownOverlayOperation::In | RundownOverlayOperation::Toggle,
                input_id: Some(input_id),
                ..
            } => Some((*input_id, None)),
            _ => None,
        }
    }
}

/// One persistent cue inside a [`RundownDefinition`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RundownCue {
    pub id: CueId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Planned segment duration in milliseconds (`0` = untimed).
    #[serde(default)]
    pub planned_duration_ms: u64,
    #[serde(default)]
    pub advance_mode: CueAdvanceMode,
    #[serde(default)]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<RundownTransitionOverride>,
    pub action: RundownCueAction,
}

impl RundownCue {
    /// Creates a manual, unskipped, untimed cue with no notes or transition override.
    #[must_use]
    pub fn new(id: CueId, title: impl Into<String>, action: RundownCueAction) -> Self {
        Self {
            id,
            title: title.into(),
            notes: None,
            planned_duration_ms: 0,
            advance_mode: CueAdvanceMode::Manual,
            skipped: false,
            transition: None,
            action,
        }
    }

    /// Validates self-contained structural constraints (independent of current rack state).
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.title.trim().is_empty()
            || self.title.chars().count() > MAX_RUNDOWN_TITLE_CHARS
            || self.title.chars().any(char::is_control)
        {
            return Err(invalid(
                "title",
                format!("cue title must be 1..={MAX_RUNDOWN_TITLE_CHARS} printable characters"),
            ));
        }
        if let Some(notes) = &self.notes
            && (notes.chars().count() > MAX_RUNDOWN_NOTES_CHARS
                || notes
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t'))
        {
            return Err(invalid(
                "notes",
                format!("cue notes must be at most {MAX_RUNDOWN_NOTES_CHARS} printable characters"),
            ));
        }
        if self.planned_duration_ms > MAX_CUE_DURATION_MS {
            return Err(invalid(
                "planned_duration_ms",
                format!("must be <= {MAX_CUE_DURATION_MS}"),
            ));
        }
        if let Some(transition) = self.transition
            && let Some(ms) = transition.duration_ms
        {
            duration_ms("transition.duration_ms", ms)?;
        }
        if let RundownCueAction::OverlayControl {
            operation: RundownOverlayOperation::In | RundownOverlayOperation::Toggle,
            input_id: None,
            ..
        } = &self.action
        {
            return Err(invalid(
                "input_id",
                "overlay In/Toggle actions require a target input_id",
            ));
        }
        if self.advance_mode == CueAdvanceMode::AutoOnMediaComplete
            && self.action.media_completion_target().is_none()
        {
            return Err(invalid(
                "advance_mode",
                "auto_on_media_complete requires a media-capable cue action",
            ));
        }
        Ok(())
    }

    /// Effective playable media duration (honoring trim marks and skip segments) when
    /// this cue targets a bounded media input or playlist entry.
    #[must_use]
    pub fn effective_media_duration_ms(&self, snapshot: &StudioSnapshot) -> Option<u64> {
        let (input_id, playlist_index) = self.action.media_completion_target()?;
        let record = snapshot.input_by_id(input_id)?;
        cue_media_playable_duration_ms(record, playlist_index)
    }
}

const fn default_true() -> bool {
    true
}

/// Persistent show rundown definition stored additively in `StudioPreset::rundown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RundownDefinition {
    pub name: String,
    pub auto_advance_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_preview_next: bool,
    pub cues: Vec<RundownCue>,
}

/// Alias matching other persisted preset types (`ReplayPreset`, `DataSourcePreset`).
pub type RundownPreset = RundownDefinition;

impl Default for RundownDefinition {
    fn default() -> Self {
        Self {
            name: String::new(),
            auto_advance_enabled: false,
            auto_preview_next: true,
            cues: Vec::new(),
        }
    }
}

impl RundownDefinition {
    /// True when the rundown matches the clean default (omitted from legacy presets).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Sum of `planned_duration_ms` across all non-skipped cues.
    #[must_use]
    pub fn planned_total_ms(&self) -> u64 {
        self.cues
            .iter()
            .filter(|cue| !cue.skipped)
            .fold(0_u64, |acc, cue| {
                acc.saturating_add(cue.planned_duration_ms)
            })
    }

    /// Validates rundown name, cue count, unique `CueId`s, and every cue payload.
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_rundown_name(&self.name)?;
        if self.cues.len() > MAX_RUNDOWN_CUES {
            return Err(invalid(
                "cues",
                format!("rundown exceeds maximum of {MAX_RUNDOWN_CUES} cues"),
            ));
        }
        let mut seen = BTreeSet::new();
        for cue in &self.cues {
            if !seen.insert(cue.id) {
                return Err(invalid(
                    "cues",
                    format!("duplicate rundown cue id {}", cue.id),
                ));
            }
            cue.validate()?;
        }
        Ok(())
    }
}

/// Validates a rundown name string.
pub fn validate_rundown_name(name: &str) -> Result<(), CoreError> {
    if name.chars().count() > MAX_RUNDOWN_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(invalid(
            "name",
            format!("rundown name must be at most {MAX_RUNDOWN_NAME_CHARS} printable characters"),
        ));
    }
    Ok(())
}

/// Target or configuration problem detected on a [`RundownCue`] against live studio state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CueHealthIssue {
    MissingInput {
        input_id: InputId,
    },
    MissingDataSource {
        source_id: DataSourceId,
    },
    NotAPlaylistInput {
        input_id: InputId,
    },
    PlaylistIndexOutOfRange {
        input_id: InputId,
        index: usize,
        len: usize,
    },
    MissingCuePoint {
        input_id: InputId,
        cue_point_id: CueId,
    },
    NotATitleInput {
        input_id: InputId,
    },
    NotAMediaInput {
        input_id: InputId,
    },
    StingerNotConfigured {
        slot: StingerSlot,
    },
}

/// Machine-readable category of a runtime rundown fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RundownFaultKind {
    /// Cue target input, playlist entry, cue point, stinger, or data source is missing/invalid.
    InvalidTarget,
    /// Auto-advance halted to avoid chaining zero-duration or multiple cues in one tick.
    ZeroDurationChain,
    /// Cue action could not execute against current studio state (for example transition busy).
    ExecutionFailed,
}

/// Active runtime fault latched on [`RundownState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RundownFault {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cue_id: Option<CueId>,
    pub kind: RundownFaultKind,
    pub detail: String,
}

/// Complete live rundown state exposed on `StudioSnapshot::rundown`.
///
/// Ephemeral runtime fields (`status`, `active_cue_id`, `next_cue_id`, timers,
/// variance, `fault`, and `cue_faults`) are never persisted in `StudioPreset`
/// and reset to disarmed `Idle` on preset load, studio reset, and recovery.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RundownState {
    pub definition: Arc<RundownDefinition>,
    pub status: RundownStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_cue_id: Option<CueId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cue_id: Option<CueId>,
    /// `planned_duration_ms` of the active cue (`0` when `Idle` or untimed).
    pub cue_planned_ms: u64,
    /// Monotonic elapsed ms of the active cue while `Running` or `Held`.
    pub cue_elapsed_ms: u64,
    /// Signed remaining ms (`planned_duration_ms as i64 - cue_elapsed_ms as i64`) when active
    /// and `planned_duration_ms > 0` (positive = remaining, negative = overrun).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cue_remaining_ms: Option<i64>,
    /// Sum of `planned_duration_ms` across all non-skipped cues.
    pub show_planned_total_ms: u64,
    /// Cumulative elapsed ms across active execution (`Running` and `Held`), reset on `Stop`.
    pub show_elapsed_ms: u64,
    /// Cumulative signed schedule variance in ms (`+` = over/late, `-` = under/ahead).
    pub show_variance_ms: i64,
    /// Active runtime fault latched when execution halts (for example on auto-advance error).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fault: Option<RundownFault>,
    /// Per-cue target health issues keyed by `CueId` (absent means healthy).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cue_faults: Arc<BTreeMap<CueId, CueHealthIssue>>,
}

impl RundownState {
    /// Builds a disarmed `Idle` runtime state from a persisted [`RundownDefinition`].
    #[must_use]
    pub fn from_definition(definition: RundownDefinition) -> Self {
        let show_planned_total_ms = definition.planned_total_ms();
        Self {
            definition: Arc::new(definition),
            status: RundownStatus::Idle,
            active_cue_id: None,
            next_cue_id: None,
            cue_planned_ms: 0,
            cue_elapsed_ms: 0,
            cue_remaining_ms: None,
            show_planned_total_ms,
            show_elapsed_ms: 0,
            show_variance_ms: 0,
            fault: None,
            cue_faults: Arc::default(),
        }
    }

    /// Resets all ephemeral execution state to disarmed `Idle` while keeping `definition`.
    pub fn reset_runtime(&mut self) {
        self.status = RundownStatus::Idle;
        self.active_cue_id = None;
        self.next_cue_id = None;
        self.cue_planned_ms = 0;
        self.cue_elapsed_ms = 0;
        self.cue_remaining_ms = None;
        self.show_planned_total_ms = self.definition.planned_total_ms();
        self.show_elapsed_ms = 0;
        self.show_variance_ms = 0;
        self.fault = None;
    }

    /// True when the rundown is `Running` or `Held` (maps to TCP `RundownActive`).
    #[must_use]
    pub const fn is_active(&self) -> bool {
        !matches!(self.status, RundownStatus::Idle)
    }

    /// True when status is `Running`.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self.status, RundownStatus::Running)
    }

    /// True when status is `Held` (maps to TCP `RundownHold`).
    #[must_use]
    pub const fn is_held(&self) -> bool {
        matches!(self.status, RundownStatus::Held)
    }

    /// Global auto-advance flag (maps to TCP `RundownAutoAdvance`).
    #[must_use]
    pub fn auto_advance_enabled(&self) -> bool {
        self.definition.auto_advance_enabled
    }

    /// True when the active timed cue has exceeded its planned duration (maps to TCP `RundownOvertime`).
    #[must_use]
    pub fn is_overtime(&self) -> bool {
        self.cue_remaining_ms.is_some_and(|rem| rem < 0)
    }

    /// True when a runtime fault is latched or any non-skipped cue has a broken target
    /// (maps to TCP `RundownFault`).
    #[must_use]
    pub fn has_fault(&self) -> bool {
        self.fault.is_some()
            || self
                .definition
                .cues
                .iter()
                .any(|cue| !cue.skipped && self.cue_faults.contains_key(&cue.id))
    }

    /// Looks up a cue by `CueId`.
    #[must_use]
    pub fn cue_by_id(&self, id: CueId) -> Option<&RundownCue> {
        self.definition.cues.iter().find(|cue| cue.id == id)
    }

    /// 0-based index of `id` in `definition.cues` (zero-allocation).
    #[must_use]
    pub fn cue_index(&self, id: CueId) -> Option<usize> {
        self.definition.cues.iter().position(|cue| cue.id == id)
    }

    /// Currently active cue, if any.
    #[must_use]
    pub fn active_cue(&self) -> Option<&RundownCue> {
        self.active_cue_id.and_then(|id| self.cue_by_id(id))
    }

    /// 1-based display number of the active cue (zero-allocation for Multiview HUD).
    #[must_use]
    pub fn active_cue_number(&self) -> Option<usize> {
        self.active_cue_id
            .and_then(|id| self.cue_index(id))
            .map(|idx| idx + 1)
    }

    /// Explicitly armed next cue, if any.
    #[must_use]
    pub fn next_cue(&self) -> Option<&RundownCue> {
        self.next_cue_id.and_then(|id| self.cue_by_id(id))
    }

    /// 1-based display number of the explicitly armed next cue (zero-allocation).
    #[must_use]
    pub fn next_cue_number(&self) -> Option<usize> {
        self.next_cue_id
            .and_then(|id| self.cue_index(id))
            .map(|idx| idx + 1)
    }

    /// First non-skipped cue ID in list order.
    #[must_use]
    pub fn first_eligible_cue_id(&self) -> Option<CueId> {
        self.definition
            .cues
            .iter()
            .find(|cue| !cue.skipped)
            .map(|cue| cue.id)
    }

    /// Cue that `GO` will execute: the armed `next_cue_id`, or the first eligible
    /// non-skipped cue when `Idle`.
    #[must_use]
    pub fn effective_next_cue_id(&self) -> Option<CueId> {
        self.next_cue_id.or_else(|| {
            (self.status == RundownStatus::Idle)
                .then(|| self.first_eligible_cue_id())
                .flatten()
        })
    }

    /// Cue that `GO` will execute next, if any.
    #[must_use]
    pub fn effective_next_cue(&self) -> Option<&RundownCue> {
        self.effective_next_cue_id()
            .and_then(|id| self.cue_by_id(id))
    }

    /// 1-based display number of the cue `GO` will execute next (zero-allocation).
    #[must_use]
    pub fn effective_next_cue_number(&self) -> Option<usize> {
        self.effective_next_cue_id()
            .and_then(|id| self.cue_index(id))
            .map(|idx| idx + 1)
    }

    /// Target health issue for `id`, or `None` when healthy.
    #[must_use]
    pub fn cue_health(&self, id: CueId) -> Option<&CueHealthIssue> {
        self.cue_faults.get(&id)
    }

    /// Evaluates one cue's target references against `snapshot`.
    #[must_use]
    pub fn evaluate_cue_health(
        snapshot: &StudioSnapshot,
        cue: &RundownCue,
    ) -> Option<CueHealthIssue> {
        match &cue.action {
            RundownCueAction::SwitchProgram {
                input_id,
                playlist_index,
                cue_point_id,
                overlay_action,
            } => {
                if let Some(issue) =
                    check_media_target(snapshot, *input_id, *playlist_index, *cue_point_id, false)
                {
                    return Some(issue);
                }
                if let Some(slot) = cue.transition.and_then(|t| t.kind.stinger_slot()) {
                    let configured = snapshot
                        .transitions
                        .stinger(slot)
                        .input_id
                        .is_some_and(|id| snapshot.contains_input(id));
                    if !configured {
                        return Some(CueHealthIssue::StingerNotConfigured { slot });
                    }
                }
                if let Some(
                    PairedOverlayAction::OverlayIn {
                        input_id: ov_id, ..
                    }
                    | PairedOverlayAction::OverlayToggle {
                        input_id: ov_id, ..
                    },
                ) = overlay_action
                    && !snapshot.contains_input(*ov_id)
                {
                    return Some(CueHealthIssue::MissingInput { input_id: *ov_id });
                }
                None
            }
            RundownCueAction::OverlayControl {
                operation: RundownOverlayOperation::In | RundownOverlayOperation::Toggle,
                input_id,
                ..
            } => {
                let id = (*input_id)?;
                (!snapshot.contains_input(id))
                    .then_some(CueHealthIssue::MissingInput { input_id: id })
            }
            RundownCueAction::OverlayControl { .. } | RundownCueAction::SegmentMarker => None,
            RundownCueAction::MediaPlayback {
                input_id,
                playlist_index,
                cue_point_id,
                ..
            } => check_media_target(snapshot, *input_id, *playlist_index, *cue_point_id, true),
            RundownCueAction::TitleAnimation { input_id, .. } => {
                let Some(record) = snapshot.input_by_id(*input_id) else {
                    return Some(CueHealthIssue::MissingInput {
                        input_id: *input_id,
                    });
                };
                (record.kind() != InputKind::Title).then_some(CueHealthIssue::NotATitleInput {
                    input_id: *input_id,
                })
            }
            RundownCueAction::DataSourceRow { source_id, .. } => {
                let exists = snapshot.data_sources.iter().any(|s| s.id == *source_id);
                (!exists).then_some(CueHealthIssue::MissingDataSource {
                    source_id: *source_id,
                })
            }
        }
    }

    /// Refresh target diagnostics without cloning a snapshot or mutating the live bus.
    pub fn refresh_health(snapshot: &mut StudioSnapshot) {
        snapshot.rundown.cue_faults = Arc::new(
            snapshot
                .rundown
                .definition
                .cues
                .iter()
                .filter_map(|cue| {
                    Self::evaluate_cue_health(snapshot, cue).map(|issue| (cue.id, issue))
                })
                .collect(),
        );
    }
}

/// Computes the effective playable duration in milliseconds for an input (or specific
/// playlist entry), honoring non-destructive trim marks and skip segments via
/// [`crate::trim::TrimView`].
#[must_use]
pub fn cue_media_playable_duration_ms(
    record: &InputRecord,
    playlist_index: Option<usize>,
) -> Option<u64> {
    match &record.source {
        InputSourceConfig::Playlist { items, .. } => {
            let index = playlist_index
                .or(record.playback.active_playlist_index)
                .unwrap_or(0);
            let entry = items.get(index)?;
            let view = entry.trim_view(record.playback.mark_in_ms, record.playback.mark_out_ms);
            view.playable_duration_ms(entry.duration_ms)
        }
        InputSourceConfig::VideoFile { .. }
        | InputSourceConfig::AudioFile { .. }
        | InputSourceConfig::ImageSequence { .. } => record
            .playback
            .trim_view()
            .playable_duration_ms(record.playback.duration_ms),
        _ => None,
    }
}

fn check_media_target(
    snapshot: &StudioSnapshot,
    input_id: InputId,
    playlist_index: Option<usize>,
    cue_point_id: Option<CueId>,
    require_time_based: bool,
) -> Option<CueHealthIssue> {
    let Some(record) = snapshot.input_by_id(input_id) else {
        return Some(CueHealthIssue::MissingInput { input_id });
    };
    if require_time_based && !record.kind().is_time_based() {
        return Some(CueHealthIssue::NotAMediaInput { input_id });
    }
    if let Some(index) = playlist_index {
        let InputSourceConfig::Playlist { items, .. } = &record.source else {
            return Some(CueHealthIssue::NotAPlaylistInput { input_id });
        };
        let Some(entry) = items.get(index) else {
            return Some(CueHealthIssue::PlaylistIndexOutOfRange {
                input_id,
                index,
                len: items.len(),
            });
        };
        if let Some(cp_id) = cue_point_id {
            let view = entry.trim_view(record.playback.mark_in_ms, record.playback.mark_out_ms);
            if !view.cues.iter().any(|c| c.id == cp_id) {
                return Some(CueHealthIssue::MissingCuePoint {
                    input_id,
                    cue_point_id: cp_id,
                });
            }
        }
        return None;
    }
    if let Some(cp_id) = cue_point_id
        && !record.active_trim_view().cues.iter().any(|c| c.id == cp_id)
    {
        return Some(CueHealthIssue::MissingCuePoint {
            input_id,
            cue_point_id: cp_id,
        });
    }
    None
}

fn invalid(field: &'static str, detail: impl Into<String>) -> CoreError {
    CoreError::InvalidParameter {
        field,
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{InputCategory, PlaylistEntry};
    use crate::trim::{CuePoint, SkipSegment};
    use uuid::Uuid;

    fn cue_id(n: u128) -> CueId {
        CueId(Uuid::from_u128(n))
    }

    fn input_id(n: u128) -> InputId {
        InputId(Uuid::from_u128(n))
    }

    #[test]
    fn validates_cue_titles_notes_durations_and_actions() {
        let mut cue = RundownCue::new(cue_id(1), "Host Intro", RundownCueAction::SegmentMarker);
        cue.notes = Some("Line 1\n\tLine 2".into());
        cue.planned_duration_ms = 30_000;
        cue.validate().unwrap();

        let mut blank = cue.clone();
        blank.title = "   ".into();
        assert!(blank.validate().is_err());

        let mut ctrl_title = cue.clone();
        ctrl_title.title = "Intro\nBreak".into();
        assert!(ctrl_title.validate().is_err());

        let mut ctrl_notes = cue.clone();
        ctrl_notes.notes = Some("Bad\0Note".into());
        assert!(ctrl_notes.validate().is_err());

        let mut too_long = cue.clone();
        too_long.planned_duration_ms = MAX_CUE_DURATION_MS + 1;
        assert!(too_long.validate().is_err());

        let mut bad_transition = cue.clone();
        bad_transition.transition = Some(RundownTransitionOverride {
            kind: TransitionKind::Fade,
            duration_ms: Some(30_001),
        });
        assert!(bad_transition.validate().is_err());

        let mut bad_auto = cue.clone();
        bad_auto.advance_mode = CueAdvanceMode::AutoOnMediaComplete;
        assert!(bad_auto.validate().is_err());

        let bad_overlay = RundownCue::new(
            cue_id(2),
            "Overlay In",
            RundownCueAction::OverlayControl {
                channel: OverlayChannel::Channel1,
                operation: RundownOverlayOperation::In,
                input_id: None,
            },
        );
        assert!(bad_overlay.validate().is_err());

        let ok_overlay_out = RundownCue::new(
            cue_id(3),
            "Overlay Out",
            RundownCueAction::OverlayControl {
                channel: OverlayChannel::Channel1,
                operation: RundownOverlayOperation::Out,
                input_id: None,
            },
        );
        ok_overlay_out.validate().unwrap();
    }

    #[test]
    fn definition_rejects_duplicate_cue_ids_and_sums_non_skipped() {
        let mut c1 = RundownCue::new(cue_id(1), "A", RundownCueAction::SegmentMarker);
        c1.planned_duration_ms = 10_000;
        let mut c2 = RundownCue::new(cue_id(2), "B", RundownCueAction::SegmentMarker);
        c2.planned_duration_ms = 20_000;
        c2.skipped = true;
        let mut c3 = RundownCue::new(cue_id(3), "C", RundownCueAction::SegmentMarker);
        c3.planned_duration_ms = 5_000;

        let def = RundownDefinition {
            name: "Evening Show".into(),
            auto_advance_enabled: false,
            auto_preview_next: true,
            cues: vec![c1.clone(), c2, c3],
        };
        def.validate().unwrap();
        assert_eq!(def.planned_total_ms(), 15_000);

        let dup = RundownDefinition {
            cues: vec![c1.clone(), c1],
            ..RundownDefinition::default()
        };
        assert!(dup.validate().is_err());
    }

    #[test]
    fn definition_round_trips_json_and_toml_for_every_action_variant() {
        let mut c1 = RundownCue::new(
            cue_id(1),
            "Take VT",
            RundownCueAction::SwitchProgram {
                input_id: input_id(10),
                playlist_index: Some(0),
                cue_point_id: Some(cue_id(100)),
                overlay_action: Some(PairedOverlayAction::ClearAll { immediate: false }),
            },
        );
        c1.planned_duration_ms = 12_000;
        c1.advance_mode = CueAdvanceMode::AutoOnMediaComplete;
        c1.transition = Some(RundownTransitionOverride {
            kind: TransitionKind::Fade,
            duration_ms: Some(500),
        });
        let c2 = RundownCue::new(
            cue_id(2),
            "Lower Third",
            RundownCueAction::OverlayControl {
                channel: OverlayChannel::Channel2,
                operation: RundownOverlayOperation::Toggle,
                input_id: Some(input_id(11)),
            },
        );
        let c3 = RundownCue::new(
            cue_id(3),
            "Roll Clip",
            RundownCueAction::MediaPlayback {
                input_id: input_id(12),
                operation: RundownMediaOperation::Restart,
                playlist_index: None,
                cue_point_id: None,
            },
        );
        let c4 = RundownCue::new(
            cue_id(4),
            "Title Intro",
            RundownCueAction::TitleAnimation {
                input_id: input_id(13),
                phase: TitlePlaybackPhase::Intro,
            },
        );
        let c5 = RundownCue::new(
            cue_id(5),
            "Next Score",
            RundownCueAction::DataSourceRow {
                source_id: DataSourceId(Uuid::from_u128(20)),
                operation: RundownDataRowOperation::Step { delta: 1 },
            },
        );
        let c6 = RundownCue::new(cue_id(6), "Host Q&A", RundownCueAction::SegmentMarker);

        let def = RundownDefinition {
            name: "Live Broadcast".into(),
            auto_advance_enabled: true,
            auto_preview_next: false,
            cues: vec![c1, c2, c3, c4, c5, c6],
        };
        def.validate().unwrap();

        let json = serde_json::to_string_pretty(&def).unwrap();
        let from_json: RundownDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(from_json, def);

        let toml_str = toml::to_string_pretty(&def).unwrap();
        let from_toml: RundownDefinition = toml::from_str(&toml_str).unwrap();
        assert_eq!(from_toml, def);
    }

    #[test]
    fn media_playable_duration_honors_trims_and_skips() {
        let mut engine = crate::StudioEngine::new(crate::ProductionSettings::default());
        let mut entry = PlaylistEntry::new("clip.mp4", "Clip", 10_000);
        entry.mark_in_ms = Some(1_000);
        entry.mark_out_ms = Some(9_000);
        entry.skip_segments = vec![SkipSegment {
            start_ms: 2_000,
            end_ms: 4_000,
            label: None,
        }];
        entry.cues = vec![CuePoint {
            id: cue_id(50),
            label: "Mid".into(),
            position_ms: 5_000,
        }];
        let pl = input_id(99);
        engine
            .apply(crate::CoreCommand::AddInput {
                id: Some(pl),
                title: "PL".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::Playlist {
                    items: vec![entry],
                    shuffle: false,
                },
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
        let record = engine.state().input_by_id(pl).unwrap();
        // [1000, 9000) minus [2000, 4000) = 6000 ms
        assert_eq!(cue_media_playable_duration_ms(record, Some(0)), Some(6_000));
        assert_eq!(cue_media_playable_duration_ms(record, Some(1)), None);
    }
}
