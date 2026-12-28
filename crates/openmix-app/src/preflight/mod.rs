mod media;
mod probes;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use openmix_core::{
    AudioBusId, InputId, InputSourceConfig, OutputRoutingSource, StreamProtocol, StudioSnapshot,
    preflight::{
        Assessment, Check, CheckCode, CheckTarget, Freshness, ProtectedRoute, RelinkEdit,
        RelinkError,
    },
};
use openmix_ui::{MediaIssue, PreflightView, RelinkMatch, RelinkSelection, RelinkUpdate};
use openmix_video::{
    AudioBridgeFactory, ExternalOutputBackendKind, OutputSinkConfig, PluginStatus, plugins::abi,
};
use parking_lot::Mutex;

use crate::control::{Gateway, Request};

const PROBE_LIMIT: Duration = Duration::from_secs(20);
// One normal job and one retry while an OS call is still blocked. A timed-out
// job loses publication rights immediately, but counts until its thread exits.
const MAX_WORKERS: usize = 2;
const MAX_AGE: Duration = Duration::from_secs(120);
const MAX_ASSETS: usize = 4096;
const MAX_FOLDER_ENTRIES: usize = 4096;
const MAX_PREVIEW_PATH_BYTES: usize = 8 * 1024 * 1024;
const MAX_FOLDER_DEPTH: usize = 16;

#[derive(Debug, Default)]
pub(crate) struct Preflight {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Clone)]
struct Job {
    deadline: Instant,
    stop: Arc<AtomicBool>,
}

#[derive(Debug, Default)]
struct State {
    view: PreflightView,
    workers: Vec<Weak<AtomicBool>>,
    probe: Option<Job>,
    completed: Option<Instant>,
    relink: Option<Job>,
    update: RelinkUpdate,
}

impl State {
    fn reserve(&mut self) -> Option<Job> {
        self.workers.retain(|worker| worker.strong_count() > 0);
        if self.workers.len() >= MAX_WORKERS {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.workers.push(Arc::downgrade(&stop));
        Some(Job {
            deadline: Instant::now() + PROBE_LIMIT,
            stop,
        })
    }

    fn expire(&mut self) {
        let now = Instant::now();
        if let Some(job) = &self.probe
            && now >= job.deadline
        {
            job.stop.store(true, Ordering::Relaxed);
            self.probe = None;
            self.view.assessment.freshness = Freshness::TimedOut;
        }
        if let Some(job) = &self.relink
            && now >= job.deadline
        {
            job.stop.store(true, Ordering::Relaxed);
            self.relink = None;
            self.update = RelinkUpdate::Failed(RelinkError::TimedOut);
        }
    }

    fn owns_relink(&mut self, deadline: Instant) -> bool {
        self.expire();
        self.relink
            .as_ref()
            .is_some_and(|job| job.deadline == deadline)
    }

    fn freshness(&mut self) -> Freshness {
        self.expire();
        if self.completed.is_some_and(|time| time.elapsed() >= MAX_AGE)
            && self.view.assessment.freshness == Freshness::Fresh
        {
            Freshness::Stale
        } else {
            self.view.assessment.freshness
        }
    }

    fn assessment(&mut self) -> Assessment {
        let freshness = self.freshness();
        Assessment {
            revision: self.view.assessment.revision,
            freshness,
            checks: if freshness == Freshness::Fresh {
                self.view.assessment.checks.clone()
            } else {
                Arc::default()
            },
        }
    }
}

impl Preflight {
    pub(crate) fn view(&self) -> PreflightView {
        let mut state = self.state.lock();
        let assessment = state.assessment();
        let media = if assessment.freshness == Freshness::Fresh {
            state.view.media.clone()
        } else {
            Arc::default()
        };
        PreflightView {
            assessment,
            generation: state.view.generation,
            media,
        }
    }

    pub(crate) fn assessment(&self) -> Assessment {
        self.state.lock().assessment()
    }

    pub(crate) fn invalidate(&self) {
        let mut state = self.state.lock();
        if let Some(job) = state.probe.take() {
            job.stop.store(true, Ordering::Relaxed);
        }
        state.view.generation = state.view.generation.saturating_add(1);
        if state.view.assessment.freshness != Freshness::Unchecked {
            state.view.assessment.freshness = Freshness::Stale;
        }
    }

    pub(crate) fn is_current(&self, generation: u64, deadline: Instant) -> bool {
        let mut state = self.state.lock();
        state.owns_relink(deadline)
            && state.view.generation == generation
            && state.freshness() == Freshness::Fresh
    }

    pub(crate) fn refresh(
        &self,
        snapshot: Arc<StudioSnapshot>,
        outputs: Arc<OutputSinkConfig>,
        audio: Arc<dyn AudioBridgeFactory>,
        plugins: Arc<PluginStatus>,
    ) {
        let (generation, job) = {
            let mut state = self.state.lock();
            state.expire();
            if state.probe.is_some() || state.relink.is_some() {
                return;
            }
            let Some(job) = state.reserve() else {
                state.view.assessment.freshness = Freshness::TimedOut;
                return;
            };
            state.probe = Some(job.clone());
            state.view.generation = state.view.generation.saturating_add(1);
            state.view.assessment = Assessment {
                revision: Some(snapshot.revision),
                freshness: Freshness::Pending,
                checks: Arc::default(),
            };
            state.view.media = Arc::default();
            (state.view.generation, job)
        };
        let state = self.state.clone();
        let worker = std::thread::Builder::new()
            .name("openmix-preflight".into())
            .spawn(move || {
                let (mut checks, media) =
                    probes::assess(&snapshot, &outputs, job.deadline, &job.stop);
                if !probes::timed_out(job.deadline, &job.stop) {
                    checks.extend(iso_bus_checks(&snapshot, &outputs, audio.as_ref()));
                    if !openmix_video::captions::stt::available(&snapshot.captions.config) {
                        checks.push(Check::new(
                            CheckCode::CaptionSttUnavailable,
                            CheckTarget::Captions,
                        ));
                    }
                    checks.extend(plugin_checks(&snapshot, &outputs, &plugins));
                }
                let checks = checks.into();
                let media = media.into();
                let timed_out = probes::timed_out(job.deadline, &job.stop);
                let mut state = state.lock();
                state.expire();
                if state.view.generation == generation && state.probe.take().is_some() {
                    if timed_out {
                        state.view.assessment.freshness = Freshness::TimedOut;
                    } else {
                        state.view.assessment.freshness = Freshness::Fresh;
                        state.view.assessment.checks = checks;
                        state.view.media = media;
                        state.completed = Some(Instant::now());
                    }
                }
            });
        if worker.is_err() {
            let mut state = self.state.lock();
            if state.view.generation == generation {
                state.probe = None;
                state.view.assessment.freshness = Freshness::TimedOut;
            }
        }
    }

    pub(crate) fn relink_update(&self) -> RelinkUpdate {
        let mut state = self.state.lock();
        state.expire();
        state.update.clone()
    }

    pub(crate) fn show_error(&self, error: RelinkError) {
        self.state.lock().update = RelinkUpdate::Failed(error);
    }

    pub(crate) fn dismiss_relink(&self) {
        let mut state = self.state.lock();
        state.expire();
        if state.relink.is_none() {
            state.update = RelinkUpdate::Idle;
        }
    }

    fn begin_relink(&self, generation: u64) -> Result<Job, RelinkError> {
        let mut state = self.state.lock();
        if state.view.generation != generation || state.freshness() != Freshness::Fresh {
            return Err(RelinkError::Stale);
        }
        if state.relink.is_some() {
            return Err(RelinkError::Busy);
        }
        let job = state.reserve().ok_or(RelinkError::Busy)?;
        state.relink = Some(job.clone());
        state.update = RelinkUpdate::Pending;
        Ok(job)
    }

    pub(crate) fn preview_folder(&self, generation: u64, directory: PathBuf) {
        let job = match self.begin_relink(generation) {
            Ok(job) => job,
            Err(error) => {
                self.show_error(error);
                return;
            }
        };
        let deadline = job.deadline;
        let issues = self.view().media;
        let state = self.state.clone();
        let worker = std::thread::Builder::new()
            .name("openmix-relink-find".into())
            .spawn(move || {
                let result = find_matches(&directory, &issues, deadline, &job.stop).map(Into::into);
                let mut state = state.lock();
                if !state.owns_relink(deadline) {
                    return;
                }
                state.relink = None;
                state.update = if state.view.generation == generation {
                    match result {
                        Ok(matches) => RelinkUpdate::Preview {
                            generation,
                            matches,
                        },
                        Err(error) => RelinkUpdate::Failed(error),
                    }
                } else {
                    RelinkUpdate::Failed(RelinkError::Stale)
                };
            });
        if worker.is_err() {
            self.finish_relink(deadline, Err(RelinkError::Busy));
        }
    }

    pub(crate) fn validate_selection(gateway: &Arc<Gateway>, selection: RelinkSelection) {
        let job = match gateway.preflight.begin_relink(selection.generation) {
            Ok(job) => job,
            Err(error) => {
                gateway.preflight.show_error(error);
                return;
            }
        };
        let deadline = job.deadline;
        let snapshot = gateway.store.load_snapshot();
        let issues = gateway.preflight.view().media;
        let worker_gateway = gateway.clone();
        let worker = std::thread::Builder::new()
            .name("openmix-relink-validate".into())
            .spawn(move || {
                let result = prepare_edits(&snapshot, &issues, &selection, deadline, &job.stop);
                match result {
                    Ok(edits)
                        if worker_gateway
                            .preflight
                            .is_current(selection.generation, deadline) =>
                    {
                        if worker_gateway
                            .send(Request::Relink {
                                generation: selection.generation,
                                deadline,
                                edits,
                            })
                            .is_err()
                        {
                            worker_gateway
                                .preflight
                                .finish_relink(deadline, Err(RelinkError::Busy));
                        }
                    }
                    Ok(_) => worker_gateway
                        .preflight
                        .finish_relink(deadline, Err(RelinkError::Stale)),
                    Err(error) => worker_gateway.preflight.finish_relink(deadline, Err(error)),
                }
            });
        if worker.is_err() {
            gateway
                .preflight
                .finish_relink(deadline, Err(RelinkError::Busy));
        }
    }

    pub(crate) fn finish_relink(&self, deadline: Instant, result: Result<(), RelinkError>) {
        let mut state = self.state.lock();
        if !state.owns_relink(deadline) {
            return;
        }
        state.relink = None;
        state.update = match result {
            Ok(()) => RelinkUpdate::Applied,
            Err(error) => RelinkUpdate::Failed(error),
        };
    }
}

fn prepare_edits(
    snapshot: &StudioSnapshot,
    issues: &[MediaIssue],
    selection: &RelinkSelection,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<Vec<RelinkEdit>, RelinkError> {
    if selection.replacements.is_empty() || selection.replacements.len() > MAX_ASSETS {
        return Err(RelinkError::Stale);
    }
    let assets = media::assets(snapshot, stop);
    let assets = assets
        .iter()
        .filter_map(|asset| Some((asset.target.as_ref()?, asset)))
        .collect::<BTreeMap<_, _>>();
    let issues = issues
        .iter()
        .map(|issue| (&issue.target, issue))
        .collect::<BTreeMap<_, _>>();
    let backend = openmix_video::FfmpegCliBackend::new(openmix_video::FfmpegPaths::default());
    let mut edits = Vec::with_capacity(selection.replacements.len());
    for (target, path) in &selection.replacements {
        if probes::timed_out(deadline, stop) {
            return Err(RelinkError::TimedOut);
        }
        let issue = issues.get(target).ok_or(RelinkError::Stale)?;
        let asset = assets
            .get(target)
            .filter(|asset| asset.path == issue.path)
            .ok_or(RelinkError::Stale)?;
        let edit = media::validate_replacement(snapshot, asset, path, &backend, stop);
        if probes::timed_out(deadline, stop) {
            return Err(RelinkError::TimedOut);
        }
        edits.push(edit.ok_or(RelinkError::InvalidReplacement)?);
    }
    let valid = media::validate_templates(&edits, &backend, stop);
    if probes::timed_out(deadline, stop) {
        return Err(RelinkError::TimedOut);
    }
    if !valid {
        return Err(RelinkError::InvalidReplacement);
    }
    Ok(edits)
}

fn find_matches(
    directory: &Path,
    issues: &[MediaIssue],
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<Vec<RelinkMatch>, RelinkError> {
    if issues.len() > MAX_ASSETS || !media::local_path(directory) {
        return Err(RelinkError::InvalidReplacement);
    }
    let mut budget = MAX_PREVIEW_PATH_BYTES;
    let mut wanted = BTreeMap::new();
    for issue in issues {
        budget = budget
            .checked_sub(issue.path.as_os_str().len())
            .ok_or(RelinkError::TimedOut)?;
        if let Some(name) = issue.path.file_name() {
            wanted
                .entry((name.to_owned(), issue.directory))
                .or_insert_with(Vec::new);
        }
    }
    let directory = directory
        .canonicalize()
        .map_err(|_| RelinkError::InvalidReplacement)?;
    if let Some(name) = directory.file_name()
        && let Some(candidates) = wanted.get_mut(&(name.to_owned(), true))
    {
        candidates.push(directory.clone());
    }
    let mut pending = vec![(directory, 0)];
    let mut count = 0;
    while let Some((directory, depth)) = pending.pop() {
        for entry in std::fs::read_dir(&directory).map_err(|_| RelinkError::InvalidReplacement)? {
            if probes::timed_out(deadline, stop) || count >= MAX_FOLDER_ENTRIES {
                return Err(RelinkError::TimedOut);
            }
            count += 1;
            let entry = entry.map_err(|_| RelinkError::InvalidReplacement)?;
            let kind = entry
                .file_type()
                .map_err(|_| RelinkError::InvalidReplacement)?;
            if !(kind.is_file() || kind.is_dir()) {
                continue;
            }
            let path = entry.path();
            budget = budget
                .checked_sub(path.as_os_str().len())
                .ok_or(RelinkError::TimedOut)?;
            if let Some(candidates) = wanted.get_mut(&(entry.file_name(), kind.is_dir())) {
                candidates.push(path.clone());
            }
            if kind.is_dir() {
                if depth >= MAX_FOLDER_DEPTH {
                    return Err(RelinkError::TimedOut);
                }
                pending.push((path, depth + 1));
            }
        }
    }
    let wanted = wanted
        .into_iter()
        .map(|(key, mut paths)| {
            paths.sort();
            (key, Arc::<[PathBuf]>::from(paths))
        })
        .collect::<BTreeMap<_, _>>();
    Ok(issues
        .iter()
        .filter_map(|issue| {
            let candidates = wanted
                .get(&(issue.path.file_name()?.to_owned(), issue.directory))?
                .clone();
            (!candidates.is_empty()).then(|| RelinkMatch {
                target: issue.target.clone(),
                original: issue.path.clone(),
                candidates,
            })
        })
        .collect())
}

pub(crate) fn inputs_changed(previous: &StudioSnapshot, next: &StudioSnapshot) -> bool {
    previous.captions.config != next.captions.config
        || previous.production != next.production
        || previous.replay.config != next.replay.config
        || previous.outputs.dual_canvas.enabled != next.outputs.dual_canvas.enabled
        || previous.outputs.external.source != next.outputs.external.source
        || previous.outputs.recording.dual_record != next.outputs.recording.dual_record
        || previous.outputs.iso_recorder.audio_buses != next.outputs.iso_recorder.audio_buses
        || previous.outputs.iso_recorder.per_input_audio_buses
            != next.outputs.iso_recorder.per_input_audio_buses
        || previous
            .transitions
            .all_stingers()
            .ne(next.transitions.all_stingers())
        || rundown_changed(previous, next)
        || previous.inputs.len() != next.inputs.len()
        || previous.inputs.iter().zip(&next.inputs).any(|(old, new)| {
            !Arc::ptr_eq(old, new)
                && (old.id != new.id
                    || old.source != new.source
                    || trim_or_duration_changed(old, new)
                    || (matches!(old.source, openmix_core::InputSourceConfig::Title { .. })
                        && old.dynamic_fields != new.dynamic_fields))
        })
}

fn trim_or_duration_changed(
    old: &openmix_core::InputRecord,
    new: &openmix_core::InputRecord,
) -> bool {
    let (a, b) = (&old.playback, &new.playback);
    a.mark_in_ms != b.mark_in_ms
        || a.mark_out_ms != b.mark_out_ms
        || a.skip_segments != b.skip_segments
        || a.cues != b.cues
        || (a.active_playlist_index == b.active_playlist_index && a.duration_ms != b.duration_ms)
}

fn rundown_changed(previous: &StudioSnapshot, next: &StudioSnapshot) -> bool {
    (!Arc::ptr_eq(&previous.rundown.definition, &next.rundown.definition)
        && previous.rundown.definition.cues != next.rundown.definition.cues)
        || (!Arc::ptr_eq(&previous.rundown.cue_faults, &next.rundown.cue_faults)
            && previous.rundown.cue_faults != next.rundown.cue_faults)
}

fn iso_bus_checks(
    snapshot: &StudioSnapshot,
    outputs: &OutputSinkConfig,
    audio: &dyn AudioBridgeFactory,
) -> impl Iterator<Item = Check> {
    let iso = &snapshot.outputs.iso_recorder;
    let global = if iso.audio_buses.is_empty() && outputs.iso_recorder.include_master_audio_track {
        &[AudioBusId::Master][..]
    } else {
        &iso.audio_buses
    };
    let available = AudioBusId::ALL.map(|bus| {
        (global.contains(&bus)
            || iso
                .per_input_audio_buses
                .values()
                .any(|buses| buses.contains(&bus)))
            && audio.attach_bus_tap(bus).is_some()
    });
    let check = move |input, bus: AudioBusId| {
        let code = if available[bus.index()] {
            CheckCode::AudioBusAvailable
        } else {
            CheckCode::AudioBusUnavailable
        };
        let mut check = Check::new(code, CheckTarget::IsoRecording);
        check.item_id = input;
        check.details.audio_bus = Some(bus);
        check
    };
    global
        .iter()
        .map(move |&bus| check(None, bus))
        .chain(snapshot.inputs.iter().flat_map(move |input| {
            let id = input.id;
            iso.per_input_audio_buses
                .get(&id.to_string())
                .into_iter()
                .flatten()
                .map(move |&bus| check(Some(id), bus))
        }))
}

/// Warns when a plugin-backed input or the configured external output has no loaded plugin
/// with the capability it needs.
fn plugin_checks(
    snapshot: &StudioSnapshot,
    outputs: &OutputSinkConfig,
    plugins: &PluginStatus,
) -> Vec<Check> {
    let capable = |protocol: Option<StreamProtocol>, capabilities: u32| {
        plugins.loaded.iter().any(|plugin| {
            protocol.is_none_or(|p| plugin.protocol == p) && plugin.capabilities & capabilities != 0
        })
    };
    let missing = |input: Option<InputId>, protocol| {
        let mut check = Check::new(CheckCode::MediaPluginUnavailable, CheckTarget::Plugin);
        check.item_id = input;
        check.details.protocol = Some(protocol);
        check
    };
    let mut checks: Vec<Check> = snapshot
        .inputs
        .iter()
        .filter_map(|input| match input.source {
            InputSourceConfig::NetworkStream { protocol, .. }
                if protocol.uses_media_plugin()
                    && !capable(
                        Some(protocol),
                        abi::CAP_NETWORK_SOURCE | abi::CAP_HARDWARE_SDI_SOURCE,
                    ) =>
            {
                Some(missing(Some(input.id), protocol))
            }
            _ => None,
        })
        .collect();
    match outputs.external.backend {
        ExternalOutputBackendKind::NetworkPlugin(protocol)
            if !capable(Some(protocol), abi::CAP_NETWORK_SINK) =>
        {
            checks.push(missing(None, protocol));
        }
        ExternalOutputBackendKind::HardwareSdiPlugin
            if !capable(None, abi::CAP_HARDWARE_SDI_SINK) =>
        {
            checks.push(missing(None, StreamProtocol::Sdi));
        }
        _ => {}
    }
    checks
}

pub(crate) fn protected_route(
    snapshot: &StudioSnapshot,
    outputs: &OutputSinkConfig,
    id: InputId,
    flags: openmix_core::ProtectedOutputs,
    attached: &[openmix_video::SinkRoute],
) -> Option<ProtectedRoute> {
    use ProtectedRoute as P;
    use openmix_core::ProtectedOutputs as F;
    let depends = |route| snapshot.input_feeds_route(id, route);
    let audio = |bus| snapshot.input_feeds_audio_bus(id, bus);
    // Live sinks retain the routes from when they opened even if the operator
    // has edited the next recording/stream profile in the meantime.
    for (kind, route, buses) in attached {
        if depends(*route) || buses.iter().copied().any(audio) {
            return Some(*kind);
        }
    }
    if flags.contains(F::RECORDING)
        && std::iter::once(&outputs.recording)
            .chain(
                outputs
                    .dual_recording
                    .iter()
                    .filter(|_| snapshot.outputs.recording.dual_record),
            )
            .any(|profile| {
                depends(profile.video_source)
                    || audio(profile.primary_audio_bus)
                    || profile.additional_audio_buses.iter().copied().any(audio)
            })
    {
        return Some(P::Recording);
    }
    if F::STREAMS
        .into_iter()
        .zip(&outputs.streams)
        .any(|(flag, profile)| {
            flags.contains(flag) && (depends(profile.video_source) || audio(profile.audio_bus))
        })
    {
        return Some(P::Streaming);
    }
    let iso = &snapshot.outputs.iso_recorder;
    if flags.contains(F::ISO)
        && iso.selected_inputs.iter().any(|&input| {
            depends(OutputRoutingSource::Input(input))
                || openmix_core::iso_audio_buses_for_input(
                    input,
                    &iso.audio_buses,
                    &iso.per_input_audio_buses,
                    outputs.iso_recorder.include_master_audio_track,
                )
                .iter()
                .copied()
                .any(audio)
        })
    {
        return Some(P::Iso);
    }
    if flags.contains(F::REPLAY)
        && snapshot
            .replay
            .config
            .camera_inputs
            .iter()
            .flatten()
            .any(|&input| depends(OutputRoutingSource::Input(input)))
    {
        return Some(P::Replay);
    }
    if flags.intersects(F::EXTERNAL | F::VIRTUAL_CAMERA)
        && (depends(snapshot.outputs.external.source)
            || depends(outputs.external.video_source)
            || audio(outputs.external.audio_bus))
    {
        return Some(
            if flags.contains(F::VIRTUAL_CAMERA)
                || outputs.external.backend == ExternalOutputBackendKind::VirtualCamera
            {
                P::VirtualCamera
            } else {
                P::External
            },
        );
    }
    let fullscreen = &snapshot.outputs.fullscreen;
    if (flags.contains(F::FULLSCREEN_1) && depends(fullscreen.source_1))
        || (flags.contains(F::FULLSCREEN_2) && depends(fullscreen.source_2))
    {
        return Some(P::Fullscreen);
    }
    snapshot
        .input_feeds_output(id)
        .then_some(P::ProgramTransitionOrOverlay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmix_core::{
        ProductionSettings, StudioSnapshot,
        preflight::{Check, CheckCode, CheckTarget, MediaField, MediaTarget},
    };

    #[test]
    fn plugin_backed_inputs_and_outputs_need_a_capable_plugin() {
        use openmix_core::{CoreCommand, InputCategory, StudioEngine};
        use openmix_video::{ExternalMediaPlugin, omt::OmtMediaPlugin};
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let ids: Vec<_> = [
            StreamProtocol::Omt,
            StreamProtocol::Ndi,
            StreamProtocol::Srt,
        ]
        .into_iter()
        .map(|protocol| {
            let id = InputId::new();
            engine
                .apply(CoreCommand::AddInput {
                    id: Some(id),
                    title: "net".into(),
                    short_title: None,
                    category: InputCategory::None,
                    insert_at: None,
                    auto_assign_bus: false,
                    source: InputSourceConfig::NetworkStream {
                        protocol,
                        url: "omt://127.0.0.1:6400/Cam".into(),
                        latency_ms: 0,
                    },
                })
                .unwrap();
            id
        })
        .collect();
        let mut outputs = OutputSinkConfig::default();
        outputs.external.backend = ExternalOutputBackendKind::HardwareSdiPlugin;
        let state = engine.state();
        let none = plugin_checks(state, &outputs, &PluginStatus::default());
        assert_eq!(none.len(), 3);
        assert!(
            none.iter()
                .all(|c| c.code == CheckCode::MediaPluginUnavailable
                    && c.target == CheckTarget::Plugin
                    && c.severity == openmix_core::preflight::Severity::Warning)
        );
        assert_eq!(none[0].item_id, Some(ids[0]));
        assert_eq!(none[1].details.protocol, Some(StreamProtocol::Ndi));
        assert_eq!(none[2].item_id, None);
        assert_eq!(none[2].details.protocol, Some(StreamProtocol::Sdi));
        let builtin = PluginStatus {
            loaded: OmtMediaPlugin::default().metadata().into_iter().collect(),
            ..PluginStatus::default()
        };
        outputs.external.backend = ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt);
        let checks = plugin_checks(state, &outputs, &builtin);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].item_id, Some(ids[1]));
        let json = serde_json::to_value(&checks[0]).unwrap();
        assert_eq!(json["code"], "media_plugin_unavailable");
        assert_eq!(json["target"], "plugin");
        assert_eq!(json["details"]["protocol"], "Ndi");
    }

    #[test]
    fn pending_and_open_sinks_block_relink_after_profile_edits() {
        use openmix_core::{
            AudioBusId, CoreCommand, InputCategory, InputSourceConfig, ProtectedOutputs as F,
            StudioEngine,
        };
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let id = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: "mic".into(),
                short_title: None,
                category: InputCategory::None,
                insert_at: None,
                auto_assign_bus: false,
                source: InputSourceConfig::AudioDevice {
                    device_id: "mic".into(),
                    channels: 2,
                    sample_rate_hz: None,
                    loopback: false,
                    app_audio: None,
                },
            })
            .unwrap();
        let mut config = OutputSinkConfig::default();
        let state = engine.state();
        assert_eq!(
            protected_route(state, &config, id, F::RECORDING, &[]),
            Some(ProtectedRoute::Recording)
        );
        config.recording.primary_audio_bus = AudioBusId::BusG;
        assert_eq!(protected_route(state, &config, id, F::RECORDING, &[]), None);
        for kind in [
            ProtectedRoute::Recording,
            ProtectedRoute::Streaming,
            ProtectedRoute::External,
        ] {
            let open = [(kind, OutputRoutingSource::Program, vec![AudioBusId::Master])];
            assert_eq!(
                protected_route(state, &config, id, F::empty(), &open),
                Some(kind)
            );
            let video = [(kind, OutputRoutingSource::Input(id), Vec::new())];
            assert_eq!(
                protected_route(state, &config, id, F::empty(), &video),
                Some(kind)
            );
        }
    }

    fn issue(path: PathBuf) -> MediaIssue {
        MediaIssue {
            check_index: 0,
            target: MediaTarget {
                input: InputId::new(),
                field: MediaField::Source,
            },
            path,
            directory: false,
        }
    }

    #[test]
    fn folder_preview_requires_choice_when_a_basename_is_duplicated() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            let parent = temp.path().join(name);
            std::fs::create_dir(&parent).unwrap();
            std::fs::write(parent.join("clip.mp4"), []).unwrap();
        }
        let issues = [
            issue(PathBuf::from("old/clip.mp4")),
            issue(PathBuf::from("other/clip.mp4")),
        ];
        let matches = find_matches(
            temp.path(),
            &issues,
            Instant::now() + PROBE_LIMIT,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(matches.len(), 2);
        assert!(Arc::ptr_eq(&matches[0].candidates, &matches[1].candidates));
        assert_eq!(matches[0].candidates.len(), 2);
        assert!(matches[0].candidates[0].ends_with(Path::new("a").join("clip.mp4")));
        assert!(matches[0].candidates[1].ends_with(Path::new("b").join("clip.mp4")));
    }

    #[test]
    fn oversized_folder_preview_fails_without_publishing_partial_matches() {
        let temp = tempfile::tempdir().unwrap();
        let issues = vec![issue(PathBuf::from("a".repeat(4096))); MAX_ASSETS];
        assert!(matches!(
            find_matches(
                temp.path(),
                &issues,
                Instant::now() + PROBE_LIMIT,
                &AtomicBool::new(false)
            ),
            Err(RelinkError::TimedOut)
        ));
    }

    #[test]
    fn stale_pending_or_expired_results_cannot_report_pass() {
        let cache = Preflight::default();
        {
            let mut state = cache.state.lock();
            state.view.assessment = Assessment {
                revision: Some(17),
                freshness: Freshness::Fresh,
                checks: vec![Check::new(
                    CheckCode::MediaReadable,
                    CheckTarget::InputMedia,
                )]
                .into(),
            };
            state.completed = Some(Instant::now());
        }
        assert_eq!(cache.assessment().checks.len(), 1);
        cache.invalidate();
        assert_eq!(cache.assessment().freshness, Freshness::Stale);
        assert!(cache.assessment().checks.is_empty());
        cache.state.lock().probe = Some(Job {
            deadline: Instant::now(),
            stop: Arc::default(),
        });
        assert_eq!(cache.assessment().freshness, Freshness::TimedOut);
        assert!(cache.assessment().checks.is_empty());
    }

    #[test]
    fn stalled_relink_releases_ownership_but_cannot_publish_over_retry() {
        let cache = Preflight::default();
        cache.state.lock().view.assessment.freshness = Freshness::Fresh;
        let mut old = cache.begin_relink(0).unwrap();
        old.deadline = Instant::now();
        cache.state.lock().relink.as_mut().unwrap().deadline = old.deadline;
        assert!(matches!(
            cache.relink_update(),
            RelinkUpdate::Failed(RelinkError::TimedOut)
        ));
        assert!(old.stop.load(Ordering::Relaxed));
        let retry = cache.begin_relink(0).unwrap();
        cache.finish_relink(old.deadline, Ok(()));
        assert!(cache.is_current(0, retry.deadline));
        assert!(matches!(cache.relink_update(), RelinkUpdate::Pending));
        assert!(cache.state.lock().reserve().is_none());
        drop(old);
        assert!(cache.state.lock().reserve().is_some());
    }

    #[test]
    fn timed_out_probe_permits_a_new_job() {
        let cache = Preflight::default();
        let mut state = cache.state.lock();
        let mut stalled = state.reserve().unwrap();
        stalled.deadline = Instant::now();
        state.probe = Some(stalled.clone());
        assert_eq!(state.freshness(), Freshness::TimedOut);
        assert!(state.probe.is_none() && stalled.stop.load(Ordering::Relaxed));
        assert!(state.reserve().is_some());
    }

    #[tokio::test]
    async fn diagnostics_never_serializes_local_issue_paths() {
        use openmix_api::{ApiAuthConfig, ApiConfig, ApiServer, AuthMode};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let gateway = Gateway::new(
            StudioSnapshot::new(ProductionSettings::default()),
            None,
            &crate::AppConfig::default(),
            false,
        )
        .0;
        let issue = issue(PathBuf::from("private/credential-sentinel-password.mov"));
        {
            let mut state = gateway.preflight.state.lock();
            let mut check = Check::new(CheckCode::MediaMissing, CheckTarget::InputMedia);
            check.item_id = Some(issue.target.input);
            state.view.assessment = Assessment {
                revision: Some(17),
                freshness: Freshness::Fresh,
                checks: vec![check].into(),
            };
            state.view.media = vec![issue].into();
            state.completed = Some(Instant::now());
        }
        let mut config = ApiConfig::default();
        config.http_bind.set_port(0);
        config.tcp_bind.set_port(0);
        config.auth = ApiAuthConfig {
            mode: AuthMode::BearerToken {
                token: "diagnostics-test-token".into(),
            },
            ..Default::default()
        };
        let stop = tokio_util::sync::CancellationToken::new();
        let server = ApiServer::serve(config, gateway.clone(), None, stop.clone())
            .await
            .unwrap();
        for authorized in [false, true, true] {
            let mut stream = tokio::net::TcpStream::connect(server.http_addr)
                .await
                .unwrap();
            let authorization = if authorized {
                "Authorization: Bearer diagnostics-test-token\r\n"
            } else {
                ""
            };
            stream
                .write_all(
                    format!(
                        "GET /api/v1/diagnostics HTTP/1.0\r\nHost: {}\r\n{authorization}\r\n",
                        server.http_addr
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let mut response = String::new();
            tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response))
                .await
                .unwrap()
                .unwrap();
            let (headers, body) = response.split_once("\r\n\r\n").unwrap();
            if authorized {
                assert!(headers.contains("200 OK"));
                let json: serde_json::Value = serde_json::from_str(body).unwrap();
                assert_eq!(json["preflight"]["revision"], 17);
                assert_eq!(json["preflight"]["freshness"], "fresh");
                assert_eq!(json["preflight"]["checks"][0]["code"], "media_missing");
                assert!(!body.contains("credential-sentinel"));
            } else {
                assert!(headers.contains("401 Unauthorized"));
            }
        }
        assert!(gateway.preflight.state.lock().probe.is_none());
        stop.cancel();
        server.wait().await.unwrap();
    }

    #[test]
    fn trim_and_rundown_changes_invalidate_freshness_without_live_tick_churn() {
        use openmix_core::{
            CoreCommand, CueId, InputCategory, InputSourceConfig, InputState, RundownCue,
            RundownCueAction, StudioEngine,
        };

        let mut engine = StudioEngine::new(ProductionSettings::default());
        let id = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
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

        let before_trim = engine.snapshot();
        engine
            .apply(CoreCommand::SetInputTrim {
                input: id,
                entry: None,
                mark_in_ms: Some(200),
                mark_out_ms: Some(1_000),
                skip_segments: Vec::new(),
                cues: Vec::new(),
            })
            .unwrap();
        assert!(inputs_changed(&before_trim, engine.state()));

        let before_duration = engine.snapshot();
        engine
            .apply(CoreCommand::ReportInputPlayback {
                id,
                state: InputState::Running,
                position_ms: 250,
                duration_ms: 500,
            })
            .unwrap();
        assert!(inputs_changed(&before_duration, engine.state()));

        let before_position_tick = engine.snapshot();
        engine
            .apply(CoreCommand::ReportInputPlayback {
                id,
                state: InputState::Running,
                position_ms: 350,
                duration_ms: 500,
            })
            .unwrap();
        assert!(!inputs_changed(&before_position_tick, engine.state()));

        let cue_id = CueId::new();
        let before_cue = engine.snapshot();
        engine
            .apply(CoreCommand::RundownAddCue {
                cue: RundownCue::new(
                    cue_id,
                    "Intro",
                    RundownCueAction::SwitchProgram {
                        input_id: id,
                        playlist_index: None,
                        cue_point_id: None,
                        overlay_action: None,
                    },
                ),
                insert_at: None,
            })
            .unwrap();
        assert!(inputs_changed(&before_cue, engine.state()));

        let before_go = engine.snapshot();
        engine.apply(CoreCommand::RundownGo).unwrap();
        engine.tick(Duration::from_millis(500));
        assert!(!inputs_changed(&before_go, engine.state()));

        let before_remove = engine.snapshot();
        engine.apply(CoreCommand::RundownStop).unwrap();
        engine
            .apply(CoreCommand::RundownSetCueSkipped {
                cue_id,
                skipped: true,
            })
            .unwrap();
        assert!(inputs_changed(&before_remove, engine.state()));
    }
}
