//! Non-destructive trim, skip-segment and cue-point model shared by single-file
//! inputs and per-entry playlist items, with deterministic timeline mappings.
//!
//! All positions are integer milliseconds anchored to media start `0`.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreError;
use crate::input::PlaybackState;

/// Maximum skip segments per editable item.
pub const MAX_SKIP_SEGMENTS: usize = 512;
/// Maximum cue points per editable item.
pub const MAX_CUE_POINTS: usize = 512;
/// Maximum characters in a skip or cue label.
pub const MAX_TRIM_LABEL_CHARS: usize = 128;

/// Stable globally unique identifier of a cue/chapter point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CueId(pub Uuid);

impl CueId {
    /// Generates a fresh random (UUID v4) cue identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for CueId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for CueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// Half-open `[start_ms, end_ms)` span that playback jumps over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Labeled cue/chapter point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuePoint {
    pub id: CueId,
    pub label: String,
    pub position_ms: u64,
}

/// Result of mapping a source position onto the playable timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimPosition {
    /// First playable millisecond at or after the requested position.
    At(u64),
    /// Nothing playable remains at or after the requested position.
    End,
}

/// Borrowed view of one item's trim, skip and cue settings with precedence already applied.
#[derive(Debug, Clone, Copy)]
pub struct TrimView<'a> {
    pub mark_in_ms: Option<u64>,
    pub mark_out_ms: Option<u64>,
    pub skip_segments: &'a [SkipSegment],
    pub cues: &'a [CuePoint],
}

fn invalid(field: &'static str, detail: impl Into<String>) -> CoreError {
    CoreError::InvalidParameter {
        field,
        detail: detail.into(),
    }
}

fn validate_label(field: &'static str, label: &str) -> Result<(), CoreError> {
    if label.chars().count() > MAX_TRIM_LABEL_CHARS || label.chars().any(char::is_control) {
        return Err(invalid(
            field,
            format!("label must be at most {MAX_TRIM_LABEL_CHARS} printable characters"),
        ));
    }
    Ok(())
}

impl TrimView<'_> {
    /// Validates marks, sorted non-overlapping skips and sorted unique cues.
    ///
    /// `duration_ms == 0` means the duration is unknown; only internal consistency is checked.
    pub fn validate(&self, duration_ms: u64) -> Result<(), CoreError> {
        PlaybackState::validate_marks(self.mark_in_ms, self.mark_out_ms)?;
        let in_ms = self.mark_in_ms.unwrap_or(0);
        if duration_ms > 0 && in_ms >= duration_ms {
            return Err(invalid(
                "mark_in_ms",
                format!("mark_in_ms {in_ms} must be < duration_ms {duration_ms}"),
            ));
        }
        if self.skip_segments.len() > MAX_SKIP_SEGMENTS {
            return Err(invalid("skip_segments", "too many skip segments"));
        }
        let out_ms = self.declared_out_ms(duration_ms);
        let mut previous_end = in_ms;
        let mut skipped = 0_u64;
        for skip in self.skip_segments {
            if skip.start_ms >= skip.end_ms {
                return Err(invalid(
                    "skip_segments",
                    format!(
                        "start_ms {} must be < end_ms {}",
                        skip.start_ms, skip.end_ms
                    ),
                ));
            }
            if skip.start_ms < previous_end {
                return Err(invalid(
                    "skip_segments",
                    "segments must be sorted, non-overlapping and start at or after mark_in_ms",
                ));
            }
            if out_ms > 0 && skip.end_ms > out_ms {
                return Err(invalid(
                    "skip_segments",
                    format!("end_ms {} exceeds the out point {out_ms}", skip.end_ms),
                ));
            }
            if let Some(label) = &skip.label {
                validate_label("skip_segments", label)?;
            }
            previous_end = skip.end_ms;
            skipped = skipped.saturating_add(skip.end_ms - skip.start_ms);
        }
        if out_ms > 0 && skipped >= out_ms - in_ms {
            return Err(invalid(
                "skip_segments",
                "skip segments leave no playable duration",
            ));
        }
        self.validate_cues()
    }

    fn validate_cues(&self) -> Result<(), CoreError> {
        if self.cues.len() > MAX_CUE_POINTS {
            return Err(invalid("cues", "too many cue points"));
        }
        for cue in self.cues {
            if cue.label.trim().is_empty() {
                return Err(invalid("cues", "cue label must not be empty"));
            }
            validate_label("cues", &cue.label)?;
        }
        for pair in self.cues.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if (a.position_ms, a.id) >= (b.position_ms, b.id) {
                return Err(invalid(
                    "cues",
                    "cues must be sorted by (position_ms, id) with unique ids",
                ));
            }
        }
        let mut ids: Vec<CueId> = self.cues.iter().map(|cue| cue.id).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(invalid("cues", "cue ids must be unique"));
        }
        Ok(())
    }

    /// Out point as declared (`mark_out_ms` capped by a known duration), `0` when unbounded.
    fn declared_out_ms(&self, duration_ms: u64) -> u64 {
        match self.mark_out_ms {
            Some(out) if duration_ms > 0 => out.min(duration_ms),
            Some(out) => out,
            None => duration_ms,
        }
    }

    /// Effective `(in_ms, out_ms)`; `out_ms == 0` means unbounded.
    ///
    /// Stale bounds (for example after relinking to a shorter asset) are clamped so the
    /// in point always stays strictly before a bounded out point.
    #[must_use]
    pub fn bounds(&self, duration_ms: u64) -> (u64, u64) {
        let out_ms = self.declared_out_ms(duration_ms);
        let in_ms = self.mark_in_ms.unwrap_or(0);
        if out_ms > 0 {
            (in_ms.min(out_ms - 1), out_ms)
        } else {
            (in_ms, 0)
        }
    }

    /// True when persisted marks or skips reach beyond a known `duration_ms`.
    #[must_use]
    pub fn is_stale(&self, duration_ms: u64) -> bool {
        duration_ms > 0
            && (self.mark_in_ms.is_some_and(|m| m >= duration_ms)
                || self.mark_out_ms.is_some_and(|m| m > duration_ms)
                || self.skip_segments.iter().any(|s| s.end_ms > duration_ms)
                || self.playable_duration_ms(duration_ms) == Some(0))
    }

    /// Duration left after trimming and skipping; `None` when the out point is unbounded.
    #[must_use]
    pub fn playable_duration_ms(&self, duration_ms: u64) -> Option<u64> {
        let (in_ms, out_ms) = self.bounds(duration_ms);
        if out_ms == 0 {
            return None;
        }
        let skipped: u64 = self
            .skip_segments
            .iter()
            .map(|s| s.end_ms.min(out_ms).saturating_sub(s.start_ms.max(in_ms)))
            .fold(0_u64, u64::saturating_add);
        Some((out_ms - in_ms).saturating_sub(skipped))
    }

    /// Maps `position_ms` to the first non-skipped millisecond `>= in_ms`, chaining
    /// across contiguous skips; `End` once the position reaches a bounded out point.
    #[must_use]
    pub fn resolve(&self, position_ms: u64, duration_ms: u64) -> TrimPosition {
        self.advance(position_ms, 0, duration_ms)
    }

    /// Playhead start position for play-from-completed, restart and item selection.
    #[must_use]
    pub fn start_position(&self, duration_ms: u64) -> TrimPosition {
        self.resolve(0, duration_ms)
    }

    /// Deterministic playhead advance by `whole_ms` of media time from `position_ms`.
    #[must_use]
    pub fn advance(&self, position_ms: u64, whole_ms: u64, duration_ms: u64) -> TrimPosition {
        let (start, end) = self.bounds(duration_ms);
        let mut pos = position_ms.max(start);
        let mut left = whole_ms;
        // Only charge playable gaps. A tick may cross several complete cuts.
        for skip in self.skip_segments {
            if skip.end_ms <= pos {
                continue;
            }
            let gap = skip.start_ms.saturating_sub(pos);
            if gap > left {
                break;
            }
            left -= gap;
            pos = skip.end_ms;
        }
        let next = pos.saturating_add(left);
        if end > 0 && next >= end {
            TrimPosition::End
        } else {
            TrimPosition::At(next)
        }
    }

    /// Resolved jump target of cue `id`, or `None` when the cue does not exist.
    #[must_use]
    pub fn cue_target(&self, id: CueId, duration_ms: u64) -> Option<TrimPosition> {
        let cue = self.cues.iter().find(|cue| cue.id == id)?;
        Some(self.resolve(cue.position_ms, duration_ms))
    }

    /// First cue strictly after `position_ms`.
    #[must_use]
    pub fn next_cue(&self, position_ms: u64) -> Option<&CuePoint> {
        self.cues.iter().find(|cue| cue.position_ms > position_ms)
    }

    /// Last cue strictly before `position_ms`.
    #[must_use]
    pub fn previous_cue(&self, position_ms: u64) -> Option<&CuePoint> {
        self.cues
            .iter()
            .rev()
            .find(|cue| cue.position_ms < position_ms)
    }
}

/// Sorts skips by `start_ms` and cues by `(position_ms, id)` into canonical order.
pub fn sort_trim_lists(skips: &mut [SkipSegment], cues: &mut [CuePoint]) {
    skips.sort_by_key(|s| (s.start_ms, s.end_ms));
    cues.sort_by_key(|c| (c.position_ms, c.id));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skip(start_ms: u64, end_ms: u64) -> SkipSegment {
        SkipSegment {
            start_ms,
            end_ms,
            label: None,
        }
    }

    fn cue(n: u128, position_ms: u64) -> CuePoint {
        CuePoint {
            id: CueId(Uuid::from_u128(n)),
            label: format!("cue {n}"),
            position_ms,
        }
    }

    fn view<'a>(
        mark_in_ms: Option<u64>,
        mark_out_ms: Option<u64>,
        skip_segments: &'a [SkipSegment],
        cues: &'a [CuePoint],
    ) -> TrimView<'a> {
        TrimView {
            mark_in_ms,
            mark_out_ms,
            skip_segments,
            cues,
        }
    }

    #[test]
    fn bounds_follow_the_spec_table() {
        let none = view(None, None, &[], &[]);
        assert_eq!(none.bounds(0), (0, 0));
        assert_eq!(none.bounds(5_000), (0, 5_000));
        let marked = view(Some(100), Some(9_000), &[], &[]);
        assert_eq!(marked.bounds(5_000), (100, 5_000));
        assert_eq!(marked.bounds(0), (100, 9_000));
    }

    #[test]
    fn marks_are_validated_against_duration() {
        assert!(view(Some(5), Some(5), &[], &[]).validate(0).is_err());
        assert!(view(Some(1_000), None, &[], &[]).validate(1_000).is_err());
        assert!(view(Some(999), None, &[], &[]).validate(1_000).is_ok());
    }

    #[test]
    fn skip_validation_rejects_bad_shapes() {
        let ok = [skip(100, 200), skip(200, 300)];
        assert!(view(None, Some(1_000), &ok, &[]).validate(0).is_ok());
        for bad in [
            vec![skip(5, 5)],
            vec![skip(300, 400), skip(100, 200)],
            vec![skip(100, 250), skip(200, 300)],
            vec![skip(0, 2_000)],
            vec![skip(0, 1_000)],
        ] {
            assert!(
                view(None, Some(1_000), &bad, &[]).validate(0).is_err(),
                "{bad:?}"
            );
        }
        assert!(
            view(Some(150), None, &[skip(100, 200)], &[])
                .validate(0)
                .is_err()
        );
    }

    #[test]
    fn playable_duration_excludes_skips_and_clamps_overlap() {
        let skips = [skip(100, 200), skip(500, 600)];
        assert_eq!(
            view(Some(50), Some(1_000), &skips, &[]).playable_duration_ms(0),
            Some(750)
        );
        assert_eq!(view(None, None, &skips, &[]).playable_duration_ms(0), None);
        assert_eq!(
            view(None, None, &skips, &[]).playable_duration_ms(550),
            Some(400)
        );
    }

    #[test]
    fn resolve_chains_contiguous_skips_and_ends_at_out_point() {
        let skips = [skip(0, 100), skip(100, 200), skip(400, 500)];
        let v = view(None, Some(500), &skips, &[]);
        assert_eq!(v.start_position(0), TrimPosition::At(200));
        assert_eq!(v.advance(399, 1, 0), TrimPosition::End);
        assert_eq!(v.resolve(250, 0), TrimPosition::At(250));
        assert_eq!(v.resolve(500, 0), TrimPosition::End);
        let marked = view(Some(120), None, &skips, &[]);
        assert_eq!(marked.start_position(0), TrimPosition::At(200));
    }

    #[test]
    fn stale_bounds_clamp_to_a_shorter_asset() {
        let skips = [skip(800, 900)];
        let v = view(Some(2_000), Some(3_000), &skips, &[]);
        assert!(v.is_stale(1_000));
        assert_eq!(v.bounds(1_000), (999, 1_000));
        assert_eq!(v.start_position(1_000), TrimPosition::At(999));
        assert_eq!(v.resolve(850, 1_000), TrimPosition::At(999));
        assert!(!view(None, Some(1_000), &[], &[]).is_stale(1_000));
    }

    #[test]
    fn cues_validate_sort_and_jump() {
        let cues = [cue(1, 100), cue(2, 100), cue(3, 450)];
        let skips = [skip(400, 500)];
        let v = view(None, Some(1_000), &skips, &cues);
        v.validate(0).unwrap();
        assert_eq!(v.cue_target(cues[2].id, 0), Some(TrimPosition::At(500)));
        assert_eq!(v.cue_target(CueId::new(), 0), None);
        assert_eq!(v.next_cue(100).map(|c| c.position_ms), Some(450));
        assert_eq!(v.previous_cue(450).map(|c| c.position_ms), Some(100));
        assert!(v.previous_cue(100).is_none());

        let mut shuffled = vec![cues[2].clone(), cues[1].clone(), cues[0].clone()];
        assert!(view(None, None, &[], &shuffled).validate(0).is_err());
        sort_trim_lists(&mut [], &mut shuffled);
        assert_eq!(shuffled, cues);
        let dup = [cue(1, 10), cue(1, 20)];
        assert!(view(None, None, &[], &dup).validate(0).is_err());
        let mut blank = cue(4, 0);
        blank.label = "  ".into();
        assert!(view(None, None, &[], &[blank]).validate(0).is_err());
    }
}
