//! Per-source edit drafts. Only Apply mutates studio configuration.
use std::borrow::Cow;
use std::path::Path;

use crate::{StudioApp, i18n::tr};
use egui::{Color32, DragValue, Ui};
use openmix_core::{
    CoreCommand as C, CueId, CuePoint, InputId, InputRecord, InputSourceConfig as Source,
    PlaylistEntry, SkipSegment, StudioSnapshot, TrimView,
};
use openmix_i18n::Message as M;
use openmix_video::{
    FfmpegCliBackend,
    media_job::{
        AudioFadeSpec, BlackDetectConfig, DetectionKind, DetectionProposal, ExportMode,
        FrameAccurateOptions, JobId, JobState, MediaAnalysisRequest, MediaExportRequest,
        MediaJobService, ProposalRole, SilenceDetectConfig, TrimSpec,
    },
    preflight::is_still,
};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TrimData {
    start: Option<u64>,
    end: Option<u64>,
    skips: Vec<SkipSegment>,
    cues: Vec<CuePoint>,
}

impl TrimData {
    fn from_view(view: TrimView<'_>) -> Self {
        Self {
            start: view.mark_in_ms,
            end: view.mark_out_ms,
            skips: view.skip_segments.to_vec(),
            cues: view.cues.to_vec(),
        }
    }

    fn view(&self) -> TrimView<'_> {
        TrimView {
            mark_in_ms: self.start,
            mark_out_ms: self.end,
            skip_segments: &self.skips,
            cues: &self.cues,
        }
    }

    fn matches_view(&self, view: TrimView<'_>) -> bool {
        self.start == view.mark_in_ms
            && self.end == view.mark_out_ms
            && self.skips.as_slice() == view.skip_segments
            && self.cues.as_slice() == view.cues
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkipRow {
    id: u64,
    segment: SkipSegment,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Draft {
    start: Option<u64>,
    end: Option<u64>,
    skips: Vec<SkipRow>,
    cues: Vec<CuePoint>,
}

fn alloc_skip_id(next_id: &mut u64) -> u64 {
    let id = *next_id;
    *next_id = next_id.wrapping_add(1);
    id
}

impl Draft {
    fn from_view(view: TrimView<'_>, next_id: &mut u64) -> Self {
        Self {
            start: view.mark_in_ms,
            end: view.mark_out_ms,
            skips: view
                .skip_segments
                .iter()
                .map(|segment| SkipRow {
                    id: alloc_skip_id(next_id),
                    segment: segment.clone(),
                })
                .collect(),
            cues: view.cues.to_vec(),
        }
    }

    fn sync_from_view(&mut self, view: TrimView<'_>, next_id: &mut u64) {
        self.start = view.mark_in_ms;
        self.end = view.mark_out_ms;
        let mut previous = std::mem::take(&mut self.skips);
        self.skips = view
            .skip_segments
            .iter()
            .map(|segment| {
                if let Some(pos) = previous.iter().position(|row| row.segment == *segment) {
                    previous.swap_remove(pos)
                } else {
                    SkipRow {
                        id: alloc_skip_id(next_id),
                        segment: segment.clone(),
                    }
                }
            })
            .collect();
        self.cues.clear();
        self.cues.extend_from_slice(view.cues);
    }

    fn normalized(&self) -> TrimData {
        let mut skips: Vec<SkipSegment> =
            self.skips.iter().map(|row| row.segment.clone()).collect();
        let mut cues = self.cues.clone();
        openmix_core::trim::sort_trim_lists(&mut skips, &mut cues);
        TrimData {
            start: self.start,
            end: self.end,
            skips,
            cues,
        }
    }

    fn add_skip(&mut self, start: u64, end: u64, next_id: &mut u64) {
        if end <= start {
            return;
        }
        self.skips.push(SkipRow {
            id: alloc_skip_id(next_id),
            segment: SkipSegment {
                start_ms: start,
                end_ms: end,
                label: None,
            },
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    session: u64,
    input: InputId,
    entry: Option<usize>,
    path: String,
    media_jobs: bool,
}

impl Key {
    fn matches_clip(&self, clip: &ClipRef<'_>) -> bool {
        self.session == clip.session
            && self.input == clip.input
            && self.entry == clip.entry
            && self.path == clip.path
            && self.media_jobs == clip.media_jobs
    }
}

#[derive(Clone, Copy)]
struct ClipRef<'a> {
    session: u64,
    input: InputId,
    entry: Option<usize>,
    path: &'a str,
    title: &'a str,
    entry_title: Option<&'a str>,
    duration: u64,
    playhead: Option<u64>,
    saved: TrimView<'a>,
    fallback: (Option<u64>, Option<u64>),
    media_jobs: bool,
}

impl<'a> ClipRef<'a> {
    fn key(&self) -> Key {
        Key {
            session: self.session,
            input: self.input,
            entry: self.entry,
            path: self.path.to_owned(),
            media_jobs: self.media_jobs,
        }
    }

    fn label(&self) -> Cow<'a, str> {
        match (self.entry, self.entry_title) {
            (Some(index), Some(entry_title)) => {
                Cow::Owned(format!("{} · {}  {entry_title}", self.title, index + 1))
            }
            _ => Cow::Borrowed(self.title),
        }
    }
}

fn single_clip<'a>(
    snapshot: &'a StudioSnapshot,
    record: &'a InputRecord,
    path: &'a str,
    media_jobs: bool,
) -> ClipRef<'a> {
    let p = &record.playback;
    ClipRef {
        session: snapshot.session_revision,
        input: record.id,
        entry: None,
        path,
        title: &record.title,
        entry_title: None,
        duration: p.duration_ms,
        playhead: Some(p.position_ms),
        saved: p.trim_view(),
        fallback: (None, None),
        media_jobs,
    }
}

fn playlist_clip<'a>(
    snapshot: &'a StudioSnapshot,
    record: &'a InputRecord,
    index: usize,
    item: &'a PlaylistEntry,
) -> ClipRef<'a> {
    let p = &record.playback;
    let active = Some(index) == p.active_playlist_index;
    ClipRef {
        session: snapshot.session_revision,
        input: record.id,
        entry: Some(index),
        path: &item.path,
        title: &record.title,
        entry_title: Some(&item.title),
        duration: if active && p.duration_ms > 0 {
            p.duration_ms
        } else {
            item.duration_ms
        },
        playhead: active.then_some(p.position_ms),
        saved: item.trim_view(None, None),
        fallback: (p.mark_in_ms, p.mark_out_ms),
        media_jobs: !is_still(Path::new(&item.path)),
    }
}

struct ClipIter<'a> {
    snapshot: &'a StudioSnapshot,
    input_index: usize,
    entry_index: usize,
}

impl<'a> ClipIter<'a> {
    const fn new(snapshot: &'a StudioSnapshot) -> Self {
        Self {
            snapshot,
            input_index: 0,
            entry_index: 0,
        }
    }
}

impl<'a> Iterator for ClipIter<'a> {
    type Item = ClipRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(record) = self.snapshot.inputs.get(self.input_index) {
            match &record.source {
                Source::VideoFile { path } | Source::AudioFile { path } => {
                    self.input_index += 1;
                    self.entry_index = 0;
                    return Some(single_clip(self.snapshot, record, path, true));
                }
                Source::ImageSequence { directory, .. } => {
                    self.input_index += 1;
                    self.entry_index = 0;
                    return Some(single_clip(self.snapshot, record, directory, false));
                }
                Source::Playlist { items, .. } => {
                    if let Some(item) = items.get(self.entry_index) {
                        let index = self.entry_index;
                        self.entry_index += 1;
                        return Some(playlist_clip(self.snapshot, record, index, item));
                    }
                    self.input_index += 1;
                    self.entry_index = 0;
                }
                _ => {
                    self.input_index += 1;
                    self.entry_index = 0;
                }
            }
        }
        None
    }
}

fn find_target_clip(
    snapshot: &StudioSnapshot,
    input: InputId,
    entry: Option<usize>,
) -> Option<ClipRef<'_>> {
    let record = snapshot.input_by_id(input)?;
    match (&record.source, entry) {
        (Source::VideoFile { path } | Source::AudioFile { path }, None) => {
            Some(single_clip(snapshot, record, path, true))
        }
        (Source::ImageSequence { directory, .. }, None) => {
            Some(single_clip(snapshot, record, directory, false))
        }
        (Source::Playlist { items, .. }, Some(index)) => items
            .get(index)
            .map(|item| playlist_clip(snapshot, record, index, item)),
        _ => None,
    }
}

fn resolve_selected_clip<'a>(
    snapshot: &'a StudioSnapshot,
    current: Option<&Key>,
) -> Option<ClipRef<'a>> {
    if let Some(key) = current
        && key.session == snapshot.session_revision
        && let Some(clip) = find_target_clip(snapshot, key.input, key.entry)
    {
        return Some(clip);
    }
    ClipIter::new(snapshot).next()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncState {
    Ready,
    Conflict,
}

#[derive(Debug, Default)]
pub(crate) struct Editor {
    key: Option<Key>,
    draft: Draft,
    baseline: TrimData,
    next_skip_id: u64,
    cursor: u64,
    a: u64,
    b: u64,
    name: String,
    jobs: Jobs,
}

impl StudioApp {
    pub(crate) fn trim_panel(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let e = &mut self.trim_editor;
        let Some(mut clip) = resolve_selected_clip(snapshot, e.key.as_ref()) else {
            e.clear();
            ui.label(tr(M::TrimNoFiles));
            return;
        };
        let mut selected = (clip.input, clip.entry);
        let selected_label = clip.label();
        egui::ComboBox::from_id_salt("trim source")
            .width(ui.available_width().min(460.0))
            .selected_text(selected_label.as_ref())
            .show_ui(ui, |ui| {
                for item in ClipIter::new(snapshot) {
                    let label = item.label();
                    ui.selectable_value(&mut selected, (item.input, item.entry), label.as_ref());
                }
            });
        if selected != (clip.input, clip.entry)
            && let Some(chosen) = find_target_clip(snapshot, selected.0, selected.1)
        {
            clip = chosen;
        }
        if e.sync_with_clip(&clip) == SyncState::Conflict {
            ui.colored_label(crate::palette::STATUS_WARN, tr(M::TrimChanged));
            if ui.button(tr(M::TrimReload)).clicked() {
                e.sync_saved(&clip);
            }
            return;
        }
        if let Some(cmd) = e.draw(ui, &clip) {
            self.core(cmd);
        }
    }
}

fn millis(ui: &mut Ui, x: &mut u64) {
    ui.add(
        DragValue::new(x)
            .range(0..=i64::MAX as u64)
            .suffix(tr(M::DesktopMillisecondsSuffix)),
    );
}

fn mark(ui: &mut Ui, label: M, value: &mut Option<u64>, cursor: u64) {
    if ui.button(tr(label)).clicked() {
        *value = Some(cursor);
    }
    if let Some(v) = value {
        millis(ui, v);
        if ui.small_button(tr(M::TrimClear)).clicked() {
            *value = None;
        }
    }
}

fn time(ms: u64) -> String {
    format!(
        "{:02}:{:02}.{:03}",
        ms / 60_000,
        ms / 1_000 % 60,
        ms % 1_000
    )
}

impl Editor {
    fn clear(&mut self) {
        self.jobs.reset();
        self.key = None;
        self.baseline = TrimData::default();
        self.draft = Draft::default();
        self.cursor = 0;
        self.a = 0;
        self.b = 0;
        self.name.clear();
    }

    fn load(&mut self, c: &ClipRef<'_>) {
        self.jobs.reset();
        self.key = Some(c.key());
        self.baseline = TrimData::from_view(c.saved);
        self.draft = Draft::from_view(c.saved, &mut self.next_skip_id);
        self.cursor = c.playhead.unwrap_or_default();
        self.a = 0;
        self.b = 0;
        self.name.clear();
    }

    fn sync_saved(&mut self, c: &ClipRef<'_>) {
        self.baseline = TrimData::from_view(c.saved);
        self.draft.sync_from_view(c.saved, &mut self.next_skip_id);
    }

    fn sync_with_clip(&mut self, c: &ClipRef<'_>) -> SyncState {
        if self.key.as_ref().is_none_or(|key| !key.matches_clip(c)) {
            self.load(c);
            return SyncState::Ready;
        }
        if !self.baseline.matches_view(c.saved) {
            let normalized = self.draft.normalized();
            if normalized.matches_view(c.saved) || normalized == self.baseline {
                self.sync_saved(c);
            } else {
                return SyncState::Conflict;
            }
        }
        SyncState::Ready
    }

    fn draw(&mut self, ui: &mut Ui, c: &ClipRef<'_>) -> Option<C> {
        let mut command = None;
        let input = c.input;
        let duration = c.duration.max(self.jobs.duration);
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(M::TrimSource));
            ui.monospace(time(duration));
            if let Some(playhead) = c.playhead {
                if ui.button(tr(M::TrimPlayhead)).clicked() {
                    self.cursor = playhead;
                }
                ui.monospace(time(playhead));
            }
        });
        self.timeline(ui, duration);
        ui.horizontal_wrapped(|ui| {
            millis(ui, &mut self.cursor);
            if ui
                .add_enabled(c.playhead.is_some(), egui::Button::new(tr(M::TrimJump)))
                .clicked()
            {
                command = Some(C::SeekInput {
                    id: input,
                    position_ms: self.cursor,
                });
            }
            mark(ui, M::TrimIn, &mut self.draft.start, self.cursor);
            mark(ui, M::TrimOut, &mut self.draft.end, self.cursor);
        });
        self.intervals(ui);
        self.chapters(ui, c, &mut command);
        let normalized = self.draft.normalized();
        let mut view = normalized.view();
        view.mark_in_ms = view.mark_in_ms.or(c.fallback.0);
        view.mark_out_ms = view.mark_out_ms.or(c.fallback.1);
        let valid = view.validate(duration).is_ok();
        if view.is_stale(duration) {
            ui.colored_label(crate::palette::STATUS_WARN, tr(M::TrimStale));
        }
        if !valid {
            ui.colored_label(crate::palette::STATUS_WARN, tr(M::TrimInvalid));
        }
        let length = view.playable_duration_ms(duration);
        let mut dirty = !normalized.matches_view(c.saved);
        let mut export_valid = valid;
        ui.horizontal_wrapped(|ui| {
            if let Some(length) = length {
                ui.strong(tr(M::TrimLength));
                ui.monospace(time(length));
            }
            if ui
                .add_enabled(valid && dirty, egui::Button::new(tr(M::TrimSave)))
                .clicked()
            {
                command = Some(C::SetInputTrim {
                    input,
                    entry: c.entry,
                    mark_in_ms: normalized.start,
                    mark_out_ms: normalized.end,
                    skip_segments: normalized.skips,
                    cues: normalized.cues,
                });
            }
            if ui.button(tr(M::TrimRevert)).clicked() {
                self.draft.sync_from_view(c.saved, &mut self.next_skip_id);
                dirty = false;
                let mut saved_view = c.saved;
                saved_view.mark_in_ms = saved_view.mark_in_ms.or(c.fallback.0);
                saved_view.mark_out_ms = saved_view.mark_out_ms.or(c.fallback.1);
                export_valid = saved_view.validate(duration).is_ok();
            }
        });
        if self
            .jobs
            .draw_analysis(ui, c, &mut self.draft, &mut self.next_skip_id)
        {
            dirty = !self.draft.normalized().matches_view(c.saved);
        }
        self.jobs.draw_export(ui, c, dirty, export_valid);
        command
    }

    fn intervals(&mut self, ui: &mut Ui) {
        ui.separator();
        ui.strong(tr(M::TrimCuts));
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr(M::TrimStart)).clicked() {
                self.a = self.cursor;
            }
            millis(ui, &mut self.a);
            if ui.button(tr(M::TrimEnd)).clicked() {
                self.b = self.cursor;
            }
            millis(ui, &mut self.b);
            if ui
                .add_enabled(self.b > self.a, egui::Button::new(tr(M::TrimAddSkip)))
                .clicked()
            {
                self.draft.add_skip(self.a, self.b, &mut self.next_skip_id);
            }
        });
        let mut remove = None;
        for (i, skip) in self.draft.skips.iter_mut().enumerate() {
            ui.push_id(("trim skip", skip.id), |ui| {
                ui.horizontal_wrapped(|ui| {
                    millis(ui, &mut skip.segment.start_ms);
                    millis(ui, &mut skip.segment.end_ms);
                    if ui.small_button(tr(M::TrimRemove)).clicked() {
                        remove = Some(i);
                    }
                });
            });
        }
        if let Some(i) = remove {
            self.draft.skips.remove(i);
        }
    }

    fn chapters(&mut self, ui: &mut Ui, c: &ClipRef<'_>, command: &mut Option<C>) {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong(tr(M::TrimCue));
            ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .char_limit(128)
                    .desired_width(150.0),
            );
            if ui
                .add_enabled(
                    !self.name.trim().is_empty(),
                    egui::Button::new(tr(M::TrimAddCue)),
                )
                .clicked()
            {
                self.draft.cues.push(CuePoint {
                    id: CueId::new(),
                    label: std::mem::take(&mut self.name),
                    position_ms: self.cursor,
                });
            }
        });
        let mut remove = None;
        for (i, cue) in self.draft.cues.iter_mut().enumerate() {
            ui.push_id(("trim cue", cue.id), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut cue.label)
                            .char_limit(128)
                            .desired_width(150.0),
                    );
                    millis(ui, &mut cue.position_ms);
                    if ui.small_button(tr(M::TrimJump)).clicked() {
                        self.cursor = cue.position_ms;
                        if c.playhead.is_some() {
                            *command = Some(C::SeekInput {
                                id: c.input,
                                position_ms: self.cursor,
                            });
                        }
                    }
                    if ui.small_button(tr(M::TrimRemove)).clicked() {
                        remove = Some(i);
                    }
                });
            });
        }
        if let Some(i) = remove {
            self.draft.cues.remove(i);
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn timeline(&mut self, ui: &mut Ui, duration: u64) {
        let end = duration.max(self.draft.end.unwrap_or(0)).max(1);
        let (rect, resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 40.0),
            egui::Sense::click_and_drag(),
        );
        let x = |t: u64| rect.left() + rect.width() * (t.min(end) as f32 / end as f32);
        let painter = ui.painter();
        let segment = |a, b, color| {
            if b > a {
                painter.rect_filled(
                    egui::Rect::from_x_y_ranges(x(a)..=x(b), rect.y_range()),
                    2.0,
                    color,
                );
            }
        };
        painter.rect_filled(rect, 3.0, Color32::from_rgb(38, 43, 51));
        segment(
            self.draft.start.unwrap_or(0),
            self.draft.end.unwrap_or(end),
            Color32::from_rgb(24, 113, 105),
        );
        for s in &self.draft.skips {
            segment(
                s.segment.start_ms,
                s.segment.end_ms,
                Color32::from_rgb(136, 56, 53),
            );
        }
        for cue in &self.draft.cues {
            painter.vline(x(cue.position_ms), rect.y_range(), (2.0, Color32::GOLD));
        }
        if let Some(pt) = resp.interact_pointer_pos() {
            self.cursor = (((pt.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0)
                * end as f32)
                .round() as u64;
        }
        painter.vline(x(self.cursor), rect.y_range(), (2.0, Color32::WHITE));
    }
}

#[derive(Debug, Default)]
struct Jobs {
    service: Option<MediaJobService>,
    running: Option<(bool, JobId)>,
    status: Option<M>,
    duration: u64,
    suggestions: Vec<DetectionProposal>,
    black: BlackDetectConfig,
    silence: SilenceDetectConfig,
    ignore_black: bool,
    ignore_silence: bool,
    accurate: bool,
    fade_in: u64,
    fade_out: u64,
    destination: String,
}

impl Jobs {
    fn service(&mut self) -> &MediaJobService {
        self.service.get_or_insert_with(|| {
            MediaJobService::new(FfmpegCliBackend::new(openmix_video::FfmpegPaths::default()))
        })
    }

    fn reset(&mut self) {
        self.cancel();
        self.suggestions.clear();
        self.status = None;
        self.destination.clear();
        self.duration = 0;
    }

    fn cancel(&mut self) {
        if let Some((export, id)) = self.running.take()
            && let Some(service) = &self.service
        {
            if export {
                let _ = service.export.cancel(id);
            } else {
                let _ = service.analysis.cancel(id);
            }
        }
        self.status = None;
    }

    fn can_analyze(&self, c: &ClipRef<'_>) -> bool {
        c.media_jobs && self.running.is_none() && !(self.ignore_black && self.ignore_silence)
    }

    fn can_export(&self, c: &ClipRef<'_>, dirty: bool, valid: bool) -> bool {
        c.media_jobs
            && self.running.is_none()
            && !self.destination.trim().is_empty()
            && !dirty
            && valid
    }

    fn poll(&mut self, ui: &mut Ui) {
        let Some((export, id)) = self.running else {
            return;
        };
        let state = if export {
            self.service().export.status(id).map(|s| match s.state {
                JobState::Running { progress_permille } => Some(progress_permille),
                JobState::Succeeded { result } => {
                    self.status = Some(if result.low_disk_space_warning_bytes.is_some() {
                        M::TrimExportDoneLowDisk
                    } else {
                        M::TrimDone
                    });
                    None
                }
                _ => None,
            })
        } else {
            self.service().analysis.status(id).map(|s| match s.state {
                JobState::Running { progress_permille } => Some(progress_permille),
                JobState::Succeeded { result } => {
                    self.duration = result.duration_ms;
                    self.suggestions = result.proposals;
                    self.status = Some(if self.suggestions.is_empty() {
                        M::TrimNoResult
                    } else {
                        M::TrimProposals
                    });
                    None
                }
                _ => None,
            })
        };
        if let Some(progress) = state.flatten() {
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::ProgressBar::new(f32::from(progress) / 1000.0)
                        .desired_width(220.0)
                        .show_percentage(),
                );
                if ui.button(tr(M::TrimCancel)).clicked() {
                    self.cancel();
                }
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        } else {
            self.running = None;
            self.status.get_or_insert(M::TrimFailed);
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            let mut black = !self.ignore_black;
            ui.checkbox(&mut black, tr(M::TrimBlack));
            self.ignore_black = !black;
            ui.label(tr(M::TrimMinimum));
            millis(ui, &mut self.black.min_duration_ms);
            ui.label(tr(M::TrimRatio));
            ui.add(
                DragValue::new(&mut self.black.picture_ratio)
                    .speed(0.01)
                    .range(0.0..=1.0),
            );
            ui.label(tr(M::TrimPixel));
            ui.add(
                DragValue::new(&mut self.black.pixel_threshold)
                    .speed(0.01)
                    .range(0.0..=1.0),
            );
        });
        ui.horizontal_wrapped(|ui| {
            let mut silence = !self.ignore_silence;
            ui.checkbox(&mut silence, tr(M::TrimSilence));
            self.ignore_silence = !silence;
            ui.label(tr(M::TrimMinimum));
            millis(ui, &mut self.silence.min_duration_ms);
            ui.label(tr(M::TrimNoise));
            ui.add(
                DragValue::new(&mut self.silence.noise_db)
                    .range(-120.0..=0.0)
                    .suffix(" dB"),
            );
        });
    }

    fn draw_analysis(
        &mut self,
        ui: &mut Ui,
        c: &ClipRef<'_>,
        draft: &mut Draft,
        next_skip_id: &mut u64,
    ) -> bool {
        ui.separator();
        if !c.media_jobs {
            ui.weak(tr(M::ErrUnsupported));
        }
        ui.scope(|ui| {
            if !c.media_jobs {
                ui.disable();
            }
            ui.collapsing(tr(M::TrimAnalyzeOptions), |ui| self.settings(ui));
            if ui
                .add_enabled(self.can_analyze(c), egui::Button::new(tr(M::TrimAnalysis)))
                .clicked()
            {
                let req = MediaAnalysisRequest {
                    source: c.path.into(),
                    timeout: None,
                    black: (!self.ignore_black).then(|| self.black.clone()),
                    silence: (!self.ignore_silence).then(|| self.silence.clone()),
                };
                self.suggestions.clear();
                self.status = None;
                match self.service().analysis.submit(req) {
                    Ok(id) => self.running = Some((false, id)),
                    Err(_) => self.status = Some(M::TrimFailed),
                }
            }
        });
        self.poll(ui);
        if let Some(msg) = self.status {
            ui.label(tr(msg));
        }
        let mut applied = false;
        self.suggestions.retain(|p| {
            let span = p.span;
            let mut keep = true;
            ui.push_id(("trim proposal", span.start_ms, span.end_ms), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if p.kind != DetectionKind::Silence {
                        ui.label(tr(M::TrimBlack));
                    }
                    if p.kind != DetectionKind::Black {
                        ui.label(tr(M::TrimSilence));
                    }
                    ui.monospace(format!("{} – {}", time(span.start_ms), time(span.end_ms)));
                    let action = match p.role {
                        ProposalRole::LeadingTrim => M::TrimIn,
                        ProposalRole::TrailingTrim => M::TrimOut,
                        ProposalRole::InteriorSkip => M::TrimSkip,
                    };
                    if ui.button(tr(action)).clicked() {
                        match p.role {
                            ProposalRole::LeadingTrim => draft.start = Some(span.end_ms),
                            ProposalRole::TrailingTrim => draft.end = Some(span.start_ms),
                            ProposalRole::InteriorSkip => {
                                draft.add_skip(span.start_ms, span.end_ms, next_skip_id);
                            }
                        }
                        applied = true;
                        keep = false;
                    }
                    if ui.button(tr(M::TrimKeep)).clicked() {
                        keep = false;
                    }
                });
            });
            keep
        });
        applied
    }

    fn draw_export(&mut self, ui: &mut Ui, c: &ClipRef<'_>, dirty: bool, valid: bool) {
        ui.separator();
        ui.strong(tr(M::TrimRender));
        ui.scope(|ui| {
            if !c.media_jobs {
                ui.disable();
            }
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut self.accurate, false, tr(M::TrimFast));
                ui.radio_value(&mut self.accurate, true, tr(M::TrimAccurate));
            });
            if self.accurate {
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr(M::TrimFadeIn));
                    millis(ui, &mut self.fade_in);
                    ui.label(tr(M::TrimFadeOut));
                    millis(ui, &mut self.fade_out);
                });
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.destination)
                    .hint_text(tr(M::TrimPath))
                    .desired_width(ui.available_width()),
            );
            if c.media_jobs && dirty {
                ui.label(tr(M::TrimUnsaved));
            }
            if ui
                .add_enabled(
                    self.can_export(c, dirty, valid),
                    egui::Button::new(tr(M::TrimExport)),
                )
                .clicked()
            {
                self.export(c);
            }
        });
    }

    fn export(&mut self, c: &ClipRef<'_>) {
        if !c.media_jobs {
            return;
        }
        let req = MediaExportRequest {
            source: c.path.into(),
            destination: self.destination.trim().into(),
            mode: if self.accurate {
                ExportMode::FrameAccurate
            } else {
                ExportMode::StreamCopy
            },
            trim: TrimSpec {
                mark_in_ms: c.saved.mark_in_ms.or(c.fallback.0),
                mark_out_ms: c.saved.mark_out_ms.or(c.fallback.1),
                skip_segments: c.saved.skip_segments.to_vec(),
            },
            fades: if self.accurate {
                AudioFadeSpec {
                    fade_in_ms: self.fade_in,
                    fade_out_ms: self.fade_out,
                    splice_crossfade_ms: 0,
                }
            } else {
                AudioFadeSpec::default()
            },
            encode: FrameAccurateOptions::default(),
            sandbox_dir: None,
            timeout: None,
        };
        self.status = None;
        match self.service().export.submit(req) {
            Ok(id) => self.running = Some((true, id)),
            Err(_) => self.status = Some(M::TrimFailed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use egui::{
        Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect, epaint::Shape,
        vec2,
    };
    use openmix_core::{
        CoreCommand, FrameRate, InputCategory, InputState, PlaylistEntry, ProductionSettings,
        StudioEngine,
    };
    use openmix_i18n::Locale;
    use openmix_video::media_job::TimeSpan;

    use super::*;
    use crate::backend::ActiveModal;
    use crate::i18n::with_locale;
    use crate::test_backend::MockUiBackend;
    use crate::{MockTextureRegistry, StudioApp};

    struct TrimHarness {
        ctx: Context,
        app: StudioApp,
        backend: Arc<MockUiBackend>,
        textures: MockTextureRegistry,
        engine: StudioEngine,
        time: f64,
        output: FullOutput,
    }

    impl TrimHarness {
        fn new() -> Self {
            let engine = StudioEngine::new(ProductionSettings::default());
            let backend = Arc::new(MockUiBackend::new(0));
            *backend.snapshot.lock().unwrap() = engine.snapshot();
            let mut app = StudioApp::new(backend.clone());
            app.state.open_modal = Some(ActiveModal::Trim);
            Self {
                ctx: Context::default(),
                app,
                backend,
                textures: MockTextureRegistry::default(),
                engine,
                time: 0.0,
                output: FullOutput::default(),
            }
        }

        fn add_input(&mut self, title: &str, source: Source, duration_ms: u64) -> InputId {
            let id = InputId::new();
            self.engine
                .apply(CoreCommand::AddInput {
                    id: Some(id),
                    title: title.into(),
                    short_title: None,
                    category: InputCategory::None,
                    source,
                    insert_at: None,
                    auto_assign_bus: true,
                })
                .unwrap();
            if duration_ms > 0 {
                self.engine
                    .apply(CoreCommand::ReportInputPlayback {
                        id,
                        state: InputState::Paused,
                        position_ms: 0,
                        duration_ms,
                    })
                    .unwrap();
            }
            self.sync_snapshot();
            id
        }

        fn sync_snapshot(&mut self) {
            *self.backend.snapshot.lock().unwrap() = self.engine.snapshot();
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.016;
            self.output = self.ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 1080.0))),
                    time: Some(self.time),
                    events,
                    ..RawInput::default()
                },
                |ui| self.app.show(ui, &mut self.textures),
            );
            self.output.textures_delta.clear();
        }

        fn idle(&mut self) {
            self.frame(Vec::new());
            self.frame(Vec::new());
        }

        fn texts(&self) -> Vec<(String, Pos2)> {
            fn flatten(shape: &Shape, out: &mut Vec<(String, Pos2)>) {
                match shape {
                    Shape::Vec(items) => {
                        for item in items {
                            flatten(item, out);
                        }
                    }
                    Shape::Text(text) => out.push((
                        text.galley.text().to_owned(),
                        text.pos + text.galley.rect.center().to_vec2(),
                    )),
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for clipped in &self.output.shapes {
                flatten(&clipped.shape, &mut out);
            }
            out
        }

        fn has_text(&self, label: &str) -> bool {
            self.texts().iter().any(|(text, _)| text == label)
        }

        fn text_pos(&self, label: &str) -> Pos2 {
            let texts = self.texts();
            texts
                .iter()
                .find_map(|(text, pos)| (text == label).then_some(*pos))
                .unwrap_or_else(|| {
                    panic!(
                        "Missing {label:?} in {:?}",
                        texts.iter().map(|(text, _)| text).collect::<Vec<_>>()
                    )
                })
        }

        fn pointer(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }

        fn click_text(&mut self, label: &str) {
            let pos = self.text_pos(label);
            self.frame(vec![Event::PointerMoved(pos)]);
            self.pointer(pos, true);
            self.pointer(pos, false);
        }

        fn take_commands(&self) -> Vec<CoreCommand> {
            std::mem::take(&mut *self.backend.commands.lock().unwrap())
        }

        fn apply_dispatched(&mut self) -> Vec<CoreCommand> {
            let commands = self.take_commands();
            for cmd in &commands {
                self.engine.apply(cmd.clone()).unwrap();
            }
            self.sync_snapshot();
            commands
        }
    }

    fn proposal(start_ms: u64, end_ms: u64, role: ProposalRole) -> DetectionProposal {
        DetectionProposal {
            span: TimeSpan { start_ms, end_ms },
            kind: DetectionKind::Black,
            role,
        }
    }

    fn assert_analysis_preserved(editor: &Editor, suggestions: &[DetectionProposal]) {
        assert_eq!(editor.jobs.running, Some((false, JobId(42))));
        assert_eq!(editor.jobs.destination, "trimmed.mp4");
        assert_eq!(editor.jobs.suggestions, suggestions);
    }

    #[test]
    fn same_clip_apply_sync_and_reload_preserve_jobs_destination_and_proposals() {
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let first = InputId::new();
        let second = InputId::new();
        for (id, title, path) in [(first, "Clip A", "a.mp4"), (second, "Clip B", "b.mp4")] {
            engine
                .apply(CoreCommand::AddInput {
                    id: Some(id),
                    title: title.into(),
                    short_title: None,
                    category: InputCategory::None,
                    source: Source::VideoFile { path: path.into() },
                    insert_at: None,
                    auto_assign_bus: true,
                })
                .unwrap();
            engine
                .apply(CoreCommand::ReportInputPlayback {
                    id,
                    state: InputState::Paused,
                    position_ms: 0,
                    duration_ms: 10_000,
                })
                .unwrap();
        }

        let mut editor = Editor::default();
        let snap = engine.snapshot();
        let clip_a = find_target_clip(&snap, first, None).unwrap();
        assert_eq!(editor.sync_with_clip(&clip_a), SyncState::Ready);

        let suggestions = vec![
            proposal(0, 500, ProposalRole::LeadingTrim),
            proposal(3_000, 4_000, ProposalRole::InteriorSkip),
        ];
        editor.jobs.running = Some((false, JobId(42)));
        editor.jobs.destination = "trimmed.mp4".into();
        editor.jobs.suggestions.clone_from(&suggestions);
        editor.jobs.duration = 10_000;
        editor.jobs.status = Some(M::TrimProposals);

        // User applies an edit on the same clip.
        editor.draft.start = Some(500);
        engine
            .apply(CoreCommand::SetInputTrim {
                input: first,
                entry: None,
                mark_in_ms: Some(500),
                mark_out_ms: None,
                skip_segments: Vec::new(),
                cues: Vec::new(),
            })
            .unwrap();
        let snap = engine.snapshot();
        let clip_a = find_target_clip(&snap, first, None).unwrap();
        assert_eq!(editor.sync_with_clip(&clip_a), SyncState::Ready);
        assert_eq!(editor.baseline.start, Some(500));
        assert_eq!(editor.draft.start, Some(500));
        assert_analysis_preserved(&editor, &suggestions);
        assert_eq!(editor.jobs.duration, 10_000);
        assert_eq!(editor.jobs.status, Some(M::TrimProposals));

        // Clean external sync on the same clip also preserves jobs state.
        engine
            .apply(CoreCommand::SetInputTrim {
                input: first,
                entry: None,
                mark_in_ms: Some(500),
                mark_out_ms: Some(8_000),
                skip_segments: Vec::new(),
                cues: Vec::new(),
            })
            .unwrap();
        let snap = engine.snapshot();
        let clip_a = find_target_clip(&snap, first, None).unwrap();
        assert_eq!(editor.sync_with_clip(&clip_a), SyncState::Ready);
        assert_eq!(editor.baseline.end, Some(8_000));
        assert_eq!(editor.draft.end, Some(8_000));
        assert_analysis_preserved(&editor, &suggestions);

        // External conflict + same-clip reload preserves jobs state too.
        editor.draft.start = Some(1_200);
        engine
            .apply(CoreCommand::SetInputTrim {
                input: first,
                entry: None,
                mark_in_ms: Some(500),
                mark_out_ms: Some(7_000),
                skip_segments: Vec::new(),
                cues: Vec::new(),
            })
            .unwrap();
        let snap = engine.snapshot();
        let clip_a = find_target_clip(&snap, first, None).unwrap();
        assert_eq!(editor.sync_with_clip(&clip_a), SyncState::Conflict);
        editor.sync_saved(&clip_a);
        assert_eq!(editor.draft.start, Some(500));
        assert_eq!(editor.draft.end, Some(7_000));
        assert_analysis_preserved(&editor, &suggestions);

        // Switching to a different clip resets jobs and draft.
        let clip_b = find_target_clip(&snap, second, None).unwrap();
        assert_eq!(editor.sync_with_clip(&clip_b), SyncState::Ready);
        assert!(editor.jobs.running.is_none());
        assert_eq!(editor.jobs.destination, "");
        assert_eq!(editor.jobs.suggestions, []);
        assert_eq!(editor.jobs.duration, 0);
        assert!(editor.jobs.status.is_none());
    }

    fn assert_draft_order(draft: &Draft, skip_ids: &[u64], cue_late: CueId, cue_early: CueId) {
        assert_eq!(
            draft
                .skips
                .iter()
                .map(|row| (row.id, row.segment.start_ms, row.segment.end_ms))
                .collect::<Vec<_>>(),
            [(skip_ids[0], 5_000, 6_000), (skip_ids[1], 1_000, 2_000)]
        );
        assert_eq!(
            draft
                .cues
                .iter()
                .map(|cue| (cue.id, cue.position_ms))
                .collect::<Vec<_>>(),
            [(cue_late, 7_000), (cue_early, 2_000)]
        );
    }

    #[test]
    fn unsorted_skips_and_cues_stay_in_place_validate_sorted_and_apply_normalized() {
        let mut h = TrimHarness::new();
        let id = h.add_input(
            "Clip",
            Source::VideoFile {
                path: "clip.mp4".into(),
            },
            10_000,
        );
        h.idle();

        let cue_late = CueId::new();
        let cue_early = CueId::new();
        {
            let e = &mut h.app.trim_editor;
            e.draft.add_skip(5_000, 6_000, &mut e.next_skip_id);
            e.draft.add_skip(1_000, 2_000, &mut e.next_skip_id);
            e.draft.cues.push(CuePoint {
                id: cue_late,
                label: "Late".into(),
                position_ms: 7_000,
            });
            e.draft.cues.push(CuePoint {
                id: cue_early,
                label: "Early".into(),
                position_ms: 2_000,
            });
            e.jobs.destination = "export.mp4".into();
            e.jobs
                .suggestions
                .push(proposal(8_000, 8_500, ProposalRole::InteriorSkip));
        }
        let initial_skip_ids: Vec<u64> = h
            .app
            .trim_editor
            .draft
            .skips
            .iter()
            .map(|row| row.id)
            .collect();
        assert_ne!(initial_skip_ids[0], initial_skip_ids[1]);

        // Rendering frames must not reorder unsorted skips or cues while editing.
        h.idle();
        assert_draft_order(
            &h.app.trim_editor.draft,
            &initial_skip_ids,
            cue_late,
            cue_early,
        );
        assert!(!h.has_text(Locale::En.text(M::TrimInvalid)));
        assert!(h.has_text(Locale::En.text(M::TrimUnsaved)));

        // Clicking Apply emits normalized lists without clearing destination/proposals.
        h.click_text(Locale::En.text(M::TrimSave));
        let commands = h.apply_dispatched();
        assert_eq!(
            commands,
            vec![CoreCommand::SetInputTrim {
                input: id,
                entry: None,
                mark_in_ms: None,
                mark_out_ms: None,
                skip_segments: vec![
                    SkipSegment {
                        start_ms: 1_000,
                        end_ms: 2_000,
                        label: None,
                    },
                    SkipSegment {
                        start_ms: 5_000,
                        end_ms: 6_000,
                        label: None,
                    },
                ],
                cues: vec![
                    CuePoint {
                        id: cue_early,
                        label: "Early".into(),
                        position_ms: 2_000,
                    },
                    CuePoint {
                        id: cue_late,
                        label: "Late".into(),
                        position_ms: 7_000,
                    },
                ],
            }]
        );

        // Next frame syncs baseline/draft cleanly, keeping stable row IDs and jobs state.
        h.idle();
        assert_eq!(
            h.app
                .trim_editor
                .draft
                .skips
                .iter()
                .map(|r| (r.id, r.segment.start_ms))
                .collect::<Vec<_>>(),
            vec![(initial_skip_ids[1], 1_000), (initial_skip_ids[0], 5_000)]
        );
        assert_eq!(h.app.trim_editor.jobs.destination, "export.mp4");
        assert_eq!(h.app.trim_editor.jobs.suggestions.len(), 1);
        assert!(!h.has_text(Locale::En.text(M::TrimUnsaved)));
    }

    #[test]
    fn dragging_skip_past_sibling_keeps_focus_and_stable_row_ids() {
        let mut h = TrimHarness::new();
        h.add_input(
            "Clip",
            Source::VideoFile {
                path: "clip.mp4".into(),
            },
            10_000,
        );
        h.idle();
        {
            let e = &mut h.app.trim_editor;
            e.draft.add_skip(1_000, 5_000, &mut e.next_skip_id);
            e.draft.add_skip(1_050, 2_000, &mut e.next_skip_id);
        }
        let ids: Vec<u64> = h
            .app
            .trim_editor
            .draft
            .skips
            .iter()
            .map(|row| row.id)
            .collect();
        h.idle();

        let start = h.text_pos("1000");
        h.frame(vec![Event::PointerMoved(start)]);
        h.pointer(start, true);
        h.frame(vec![Event::PointerMoved(start + vec2(240.0, 0.0))]);
        let after_first_drag = h.app.trim_editor.draft.skips[0].segment.start_ms;
        assert!(
            after_first_drag > 1_050,
            "expected first skip to cross sibling: {after_first_drag}"
        );
        assert_eq!(h.app.trim_editor.draft.skips[0].id, ids[0]);
        assert_eq!(h.app.trim_editor.draft.skips[1].id, ids[1]);
        assert_eq!(h.app.trim_editor.draft.skips[1].segment.start_ms, 1_050);

        // Continue the same drag gesture: must keep modifying row 0, never row 1.
        h.frame(vec![Event::PointerMoved(start + vec2(300.0, 0.0))]);
        h.pointer(start + vec2(300.0, 0.0), false);
        assert!(h.app.trim_editor.draft.skips[0].segment.start_ms > after_first_drag);
        assert_eq!(h.app.trim_editor.draft.skips[0].id, ids[0]);
        assert_eq!(h.app.trim_editor.draft.skips[1].id, ids[1]);
        assert_eq!(h.app.trim_editor.draft.skips[1].segment.start_ms, 1_050);
    }

    #[test]
    fn image_sequences_and_still_playlist_items_disable_analysis_and_export() {
        let mut h = TrimHarness::new();
        let seq_id = h.add_input(
            "Frames",
            Source::ImageSequence {
                directory: "frames".into(),
                fps: FrameRate::new(30, 1),
            },
            5_000,
        );
        let playlist_id = h.add_input(
            "List",
            Source::Playlist {
                items: vec![
                    PlaylistEntry::new("slide.png", "Slide", 5_000),
                    PlaylistEntry::new("clip.mp4", "Movie", 10_000),
                    PlaylistEntry::new("PHOTO.JPG", "Photo", 5_000),
                ],
                shuffle: false,
            },
            0,
        );
        let audio_id = h.add_input(
            "Music",
            Source::AudioFile {
                path: "song.wav".into(),
            },
            8_000,
        );

        let snap = h.engine.snapshot();
        let flags: Vec<(InputId, Option<usize>, bool)> = ClipIter::new(&snap)
            .map(|c| (c.input, c.entry, c.media_jobs))
            .collect();
        assert_eq!(
            flags,
            vec![
                (seq_id, None, false),
                (playlist_id, Some(0), false),
                (playlist_id, Some(1), true),
                (playlist_id, Some(2), false),
                (audio_id, None, true),
            ]
        );

        let mut jobs = Jobs {
            destination: "out.mp4".into(),
            ..Jobs::default()
        };
        let seq_clip = find_target_clip(&snap, seq_id, None).unwrap();
        let still_clip = find_target_clip(&snap, playlist_id, Some(0)).unwrap();
        let movie_clip = find_target_clip(&snap, playlist_id, Some(1)).unwrap();
        assert!(!jobs.can_analyze(&seq_clip));
        assert!(!jobs.can_export(&seq_clip, false, true));
        assert!(!jobs.can_analyze(&still_clip));
        assert!(!jobs.can_export(&still_clip, false, true));
        assert!(jobs.can_analyze(&movie_clip));
        assert!(jobs.can_export(&movie_clip, false, true));
        jobs.export(&seq_clip);
        assert!(jobs.running.is_none());
        assert!(jobs.status.is_none());

        // Render on ImageSequence: unsupported label visible, buttons disabled.
        h.idle();
        h.app.trim_editor.jobs.destination = "out.mp4".into();
        h.idle();
        assert!(h.has_text(Locale::En.text(M::ErrUnsupported)));
        h.click_text(Locale::En.text(M::TrimAnalysis));
        h.click_text(Locale::En.text(M::TrimExport));
        assert!(h.app.trim_editor.jobs.running.is_none());
        assert!(h.app.trim_editor.jobs.status.is_none());

        // Render on still playlist entry: unsupported label visible, buttons disabled.
        h.app.trim_editor.load(&still_clip);
        h.app.trim_editor.jobs.destination = "out.mp4".into();
        h.idle();
        assert!(h.has_text(Locale::En.text(M::ErrUnsupported)));
        h.click_text(Locale::En.text(M::TrimAnalysis));
        h.click_text(Locale::En.text(M::TrimExport));
        assert!(h.app.trim_editor.jobs.running.is_none());
        assert!(h.app.trim_editor.jobs.status.is_none());
    }

    #[test]
    fn removed_and_relinked_inputs_clear_stale_draft_and_jobs() {
        let mut h = TrimHarness::new();
        let first = h.add_input(
            "Clip 1",
            Source::VideoFile {
                path: "first.mp4".into(),
            },
            10_000,
        );
        let second = h.add_input(
            "Clip 2",
            Source::VideoFile {
                path: "second.mp4".into(),
            },
            10_000,
        );
        let snap = h.engine.snapshot();
        let second_clip = find_target_clip(&snap, second, None).unwrap();
        h.app.trim_editor.load(&second_clip);
        h.app.trim_editor.draft.start = Some(1_000);
        h.app.trim_editor.jobs.destination = "second-out.mp4".into();
        h.app
            .trim_editor
            .jobs
            .suggestions
            .push(proposal(0, 500, ProposalRole::LeadingTrim));
        h.idle();

        // Relink second input in place: selection stays on second input, stale draft/jobs clear.
        {
            let mut snapshot = h.backend.snapshot.lock().unwrap();
            let record = Arc::make_mut(&mut snapshot.inputs[1]);
            record.source = Source::VideoFile {
                path: "second-relinked.mp4".into(),
            };
        }
        h.idle();
        assert_eq!(
            h.app
                .trim_editor
                .key
                .as_ref()
                .map(|k| (k.input, k.path.as_str())),
            Some((second, "second-relinked.mp4"))
        );
        assert_eq!(h.app.trim_editor.draft.start, None);
        assert_eq!(h.app.trim_editor.jobs.destination, "");
        assert_eq!(h.app.trim_editor.jobs.suggestions, []);

        // Dirty draft on second input, then remove second input: falls back to first, clears stale.
        h.app.trim_editor.draft.start = Some(2_000);
        h.app.trim_editor.jobs.destination = "stale.mp4".into();
        h.engine
            .apply(CoreCommand::RemoveInput { id: second })
            .unwrap();
        h.sync_snapshot();
        h.idle();
        assert_eq!(h.app.trim_editor.key.as_ref().map(|k| k.input), Some(first));
        assert_eq!(h.app.trim_editor.draft.start, None);
        assert_eq!(h.app.trim_editor.jobs.destination, "");

        // Dirty draft + running job on last remaining input, then remove it: clears completely.
        h.app.trim_editor.draft.start = Some(3_000);
        h.app.trim_editor.jobs.destination = "last.mp4".into();
        h.app.trim_editor.jobs.running = Some((false, JobId(99)));
        h.app
            .trim_editor
            .jobs
            .suggestions
            .push(proposal(1_000, 2_000, ProposalRole::InteriorSkip));
        h.engine
            .apply(CoreCommand::RemoveInput { id: first })
            .unwrap();
        h.sync_snapshot();
        h.idle();
        assert!(h.app.trim_editor.key.is_none());
        assert_eq!(h.app.trim_editor.draft, Draft::default());
        assert_eq!(h.app.trim_editor.baseline, TrimData::default());
        assert!(h.app.trim_editor.jobs.running.is_none());
        assert_eq!(h.app.trim_editor.jobs.destination, "");
        assert_eq!(h.app.trim_editor.jobs.suggestions, []);
        assert!(h.has_text(Locale::En.text(M::TrimNoFiles)));
    }

    #[test]
    fn trim_panel_renders_localized_across_locales_and_pseudo() {
        for (lang, pseudo) in Locale::ALL
            .into_iter()
            .map(|lang| (lang, false))
            .chain([(Locale::En, true)])
        {
            let label = |key: M| with_locale(lang, pseudo, || tr(key));

            // Empty studio state.
            let mut empty = TrimHarness::new();
            empty.app.set_locale(lang);
            empty.app.set_pseudo_locale(pseudo);
            empty.idle();
            assert!(empty.has_text(label(M::TrimTitle)));
            assert!(empty.has_text(label(M::TrimNoFiles)));

            // Editable clip: apply keeps destination + remaining proposals, localized labels match.
            let mut h = TrimHarness::new();
            h.app.set_locale(lang);
            h.app.set_pseudo_locale(pseudo);
            let id = h.add_input(
                "Main Clip",
                Source::VideoFile {
                    path: "main.mp4".into(),
                },
                12_000,
            );
            h.idle();
            h.app.trim_editor.draft.start = Some(1_000);
            h.app.trim_editor.jobs.destination = "localized-out.mp4".into();
            h.app.trim_editor.jobs.suggestions.push(proposal(
                4_000,
                5_000,
                ProposalRole::InteriorSkip,
            ));
            h.idle();
            for key in [
                M::TrimSource,
                M::TrimIn,
                M::TrimOut,
                M::TrimCuts,
                M::TrimCue,
                M::TrimSave,
                M::TrimRevert,
                M::TrimAnalysis,
                M::TrimRender,
                M::TrimUnsaved,
                M::TrimExport,
                M::TrimSkip,
                M::TrimKeep,
            ] {
                assert!(
                    h.has_text(label(key)),
                    "{lang:?} pseudo={pseudo} missing {key:?} ({:?})",
                    label(key)
                );
            }
            h.click_text(label(M::TrimSave));
            assert_eq!(h.apply_dispatched().len(), 1);
            h.idle();
            assert_eq!(h.app.trim_editor.jobs.destination, "localized-out.mp4");
            assert_eq!(h.app.trim_editor.jobs.suggestions.len(), 1);
            assert!(!h.has_text(label(M::TrimUnsaved)));

            // Conflict banner + localized Reload preserves destination.
            h.app.trim_editor.draft.start = Some(2_000);
            h.engine
                .apply(CoreCommand::SetInputTrim {
                    input: id,
                    entry: None,
                    mark_in_ms: Some(1_000),
                    mark_out_ms: Some(9_000),
                    skip_segments: Vec::new(),
                    cues: Vec::new(),
                })
                .unwrap();
            h.sync_snapshot();
            h.idle();
            assert!(h.has_text(label(M::TrimChanged)));
            h.click_text(label(M::TrimReload));
            h.idle();
            assert_eq!(h.app.trim_editor.draft.end, Some(9_000));
            assert_eq!(h.app.trim_editor.jobs.destination, "localized-out.mp4");

            // Image sequence renders localized unsupported state.
            let mut seq = TrimHarness::new();
            seq.app.set_locale(lang);
            seq.app.set_pseudo_locale(pseudo);
            seq.add_input(
                "Seq",
                Source::ImageSequence {
                    directory: "seq".into(),
                    fps: FrameRate::new(30, 1),
                },
                5_000,
            );
            seq.idle();
            assert!(seq.has_text(label(M::ErrUnsupported)));
        }
    }
}
