//! Shared named-function translation and dispatch for all transports.
mod audio;
mod catalog;
mod ecosystem;
mod input;
mod output;
mod replay;
mod switcher;
mod visual;

use openmix_core::{
    CommandOutcome, CoreCommand, DynamicSlot, InputId, InputRecord, MixId, StudioSnapshot,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{self, Instant};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use crate::{
    ApiConfig, ApiError, CommandSink, SnapshotCaptureSink,
    http::query::{FunctionParams, parse_mix_indices, substitute_dynamic_value},
};
pub use catalog::{Category, FunctionDefinition, function_catalog};

#[derive(Debug, Clone)]
pub struct ApiDispatcher {
    sink: Arc<dyn CommandSink>,
    sandbox: Option<PathBuf>,
    capture: Option<Arc<dyn SnapshotCaptureSink>>,
    shutdown: CancellationToken,
    fades: Arc<Mutex<HashMap<InputId, (Uuid, CancellationToken)>>>,
    tasks: TaskTracker,
    preset_io: Arc<tokio::sync::Mutex<()>>,
    mutation: Arc<tokio::sync::Mutex<()>>,
}

impl ApiDispatcher {
    #[must_use]
    pub fn new(
        sink: Arc<dyn CommandSink>,
        config: &ApiConfig,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            sink,
            sandbox: config.preset_sandbox_dir.clone(),
            capture: None,
            shutdown,
            fades: Arc::default(),
            tasks: TaskTracker::new(),
            preset_io: Arc::default(),
            mutation: Arc::default(),
        }
    }

    #[must_use]
    pub fn with_capture(mut self, capture: Arc<dyn SnapshotCaptureSink>) -> Self {
        self.capture = Some(capture);
        self
    }

    #[must_use]
    pub fn sink(&self) -> &dyn CommandSink {
        self.sink.as_ref()
    }

    pub(crate) async fn mutation_guard(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, crate::ApiDispatchError> {
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => Err(crate::ApiDispatchError::Closed),
            result = time::timeout(Duration::from_millis(50), self.mutation.lock()) => result.map_err(|_| crate::ApiDispatchError::QueueFull),
        }
    }

    pub(crate) fn uses_sandbox(&self, config: &ApiConfig) -> bool {
        self.sandbox == config.preset_sandbox_dir
    }

    pub async fn execute_core(&self, command: CoreCommand) -> Result<CommandOutcome, ApiError> {
        // Raw commands carry no evidence of a successful write. Only the file
        // action can dispatch its revision-bound acknowledgement after persist.
        if matches!(
            command,
            CoreCommand::MarkPresetSaved | CoreCommand::MarkPresetSavedAt { .. }
        ) {
            return Err(ApiError::Unsupported(
                "direct save acknowledgement, use SavePreset".into(),
            ));
        }
        let _guard = self.mutation_guard().await?;
        self.dispatch(command).await
    }

    pub(crate) async fn dispatch(&self, command: CoreCommand) -> Result<CommandOutcome, ApiError> {
        let cancels = match &command {
            CoreCommand::RemoveInput { id } => Some(Some(*id)),
            CoreCommand::LoadPreset { .. } | CoreCommand::ResetStudio => Some(None),
            _ => None,
        };
        let outcome = self.sink.dispatch(command).await?;
        if let Some(id) = cancels {
            let mut fades = self.fades.lock().expect("fade registry");
            if let Some(id) = id {
                if let Some((_, token)) = fades.remove(&id) {
                    token.cancel();
                }
            } else {
                for (_, (_, token)) in fades.drain() {
                    token.cancel();
                }
            }
        }
        Ok(outcome)
    }

    pub async fn execute(&self, params: &FunctionParams) -> Result<CommandOutcome, ApiError> {
        let entry = catalog::find(&params.function)
            .ok_or_else(|| ApiError::UnknownFunction(params.function.clone()))?;
        let mixes = parse_mix_indices(&params.mix)?
            .into_iter()
            .map(MixId::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(mix) = mixes
            .iter()
            .find(|mix| entry.name == "FadeToBlack" && **mix != MixId::Main)
        {
            return Err(openmix_core::CoreError::UnsupportedOnAuxMix { mix: *mix }.into());
        }
        let file_action = matches!(
            entry.name,
            "OpenPreset" | "SavePreset" | "Snapshot" | "SnapshotInput"
        );
        let _preset_guard = if matches!(entry.name, "OpenPreset" | "SavePreset") {
            Some(self.preset_io.lock().await)
        } else {
            None
        };
        let _mutation = if file_action {
            None
        } else {
            Some(self.mutation_guard().await?)
        };
        let mut result = CommandOutcome {
            revision: self.sink.snapshot().revision,
            events: Vec::new(),
            audio_deltas: Vec::new(),
        };
        let camera = matches!(
            entry.name,
            "StartVirtualCamera" | "StopVirtualCamera" | "ToggleVirtualCamera"
        );
        // Runtime actions and replay use one target independently of the switcher mix list.
        let single_target = camera || single_target(entry.category, entry.name);
        for mix in mixes
            .into_iter()
            .take(if single_target { 1 } else { usize::MAX })
        {
            let snapshot = self.sink.snapshot();
            let value = substitute_dynamic_value(
                &params.value,
                &snapshot.dynamic_slots.values,
                entry.name.starts_with("SetDynamicValue"),
            );
            let context = Resolve {
                params,
                snapshot: &snapshot,
                mix,
                value,
                name: entry.name,
            };
            let commands = match entry.category {
                Category::Transition | Category::Overlay => switcher::commands(&context)?,
                Category::Audio if entry.name == "SetVolumeFade" => {
                    let (to, duration) = crate::http::query::parse_volume_fade_value(value)?;
                    let input = context.record()?;
                    self.start_fade(input.id, input.audio.volume, to, duration);
                    Vec::new()
                }
                Category::Audio => audio::commands(&context)?,
                Category::Playback => input::commands(&context)?,
                Category::Replay => vec![replay::command(&context)?],
                Category::Ptz => {
                    ecosystem::ptz(self, &context)?;
                    Vec::new()
                }
                Category::Browser => ecosystem::browser(self, &context)?,
                Category::Output if camera => {
                    ecosystem::virtual_camera(self, &context).await?;
                    result.revision = self.sink.snapshot().revision;
                    Vec::new()
                }
                Category::Visual => visual::commands(&context)?,
                Category::Title => visual::title(&context)?,
                Category::DataSource => vec![visual::data_source(&context)?],
                Category::Output | Category::Preset if file_action => {
                    self.dispatch_file_action(&context, &mut result).await?;
                    Vec::new()
                }
                Category::Output => output::commands(&context)?,
                Category::Preset => vec![preset_command(entry.name)],
                Category::Dynamic => vec![context.dynamic()?],
                Category::Automation if entry.name == "ClearPendingTriggers" => Vec::new(),
                Category::Automation if entry.name.contains("AutoSwitch") => {
                    vec![auto_switch_command(entry.name, value, &snapshot)?]
                }
                Category::Automation => vec![rundown_command(entry.name, value)?],
            };
            for command in commands {
                let mut outcome = self.dispatch(command).await?;
                result.revision = outcome.revision;
                result.events.append(&mut outcome.events);
                result.audio_deltas.append(&mut outcome.audio_deltas);
            }
        }
        Ok(result)
    }

    async fn dispatch_file_action(
        &self,
        context: &Resolve<'_>,
        result: &mut CommandOutcome,
    ) -> Result<(), ApiError> {
        if let Some(command) = self.file_action(context).await? {
            let _guard = self.mutation_guard().await?;
            let outcome = self.dispatch(command).await?;
            result.revision = outcome.revision;
            result.events.extend(outcome.events);
            result.audio_deltas.extend(outcome.audio_deltas);
        }
        Ok(())
    }

    pub(crate) async fn drain(&self) {
        self.shutdown.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }

    fn start_fade(&self, id: InputId, from: f32, to: f32, duration_ms: u32) {
        let token = self.shutdown.child_token();
        // Tokio tasks do not inherit task locals. Keep spawned fade steps on
        // the originating production, including a fade initiated by a shortcut.
        let session = crate::engine::trigger_session()
            .unwrap_or_else(|| self.sink.snapshot().session_revision);
        let dispatcher = self.clone();
        let fades = self.fades.clone();
        let generation = Uuid::new_v4();
        if let Some((_, old)) = fades
            .lock()
            .expect("fade registry")
            .insert(id, (generation, token.clone()))
        {
            old.cancel();
        }
        let start = Instant::now();
        let duration = Duration::from_millis(u64::from(duration_ms));
        self.tasks.spawn(async move {
            let mut at = Duration::from_millis(20).min(duration);
            let deadline = start + duration + Duration::from_secs(2);
            loop {
                tokio::select! {
                    biased;
                    () = token.cancelled() => break,
                    () = time::sleep_until(start + at) => {}
                }
                let now = Instant::now();
                if now > deadline {
                    break;
                }
                let elapsed = (now - start).min(duration);
                let volume =
                    (to - from).mul_add(elapsed.as_secs_f32() / duration.as_secs_f32(), from);
                let command = CoreCommand::SetInputVolume {
                    id,
                    volume: if elapsed == duration { to } else { volume },
                };
                tokio::select! {
                    biased;
                    () = token.cancelled() => break,
                    result = crate::engine::TRIGGER_SESSION.scope(session, dispatcher.execute_core(command)) => match result {
                        Ok(_) if elapsed == duration => break,
                        Ok(_) | Err(ApiError::Dispatch(crate::ApiDispatchError::QueueFull)) => {},
                        Err(_) => break,
                    }
                }
                if elapsed == duration {
                    // Retry the final position after transient backpressure.
                    at = (Instant::now() - start) + Duration::from_millis(20);
                } else {
                    at = (elapsed + Duration::from_millis(20)).min(duration);
                }
            }
            let mut fades = fades.lock().expect("fade registry");
            if fades.get(&id).is_some_and(|(id, _)| *id == generation) {
                fades.remove(&id);
            }
        });
    }
}

pub(crate) fn resolve_input(
    snapshot: &StudioSnapshot,
    mix: MixId,
    raw: &str,
) -> Result<InputId, ApiError> {
    let raw = raw.trim();
    let token = raw.to_ascii_lowercase();
    let dynamic = token
        .strip_prefix("dynamicinput")
        .or_else(|| token.strip_prefix("dynamic"))
        .and_then(|n| n.parse::<u8>().ok())
        .or(match token.as_str() {
            "-4" => Some(1),
            "-5" => Some(2),
            "-6" => Some(3),
            "-7" => Some(4),
            _ => None,
        })
        .and_then(DynamicSlot::from_number);
    if let Some(slot) = dynamic {
        return snapshot
            .dynamic_slots
            .input(slot)
            .ok_or(ApiError::DynamicInputEmpty(slot.number()));
    }
    if raw == "-3" {
        return Err(ApiError::invalid(
            "Input",
            "Hover input (-3) is not supported in remote API calls",
        ));
    }
    snapshot
        .resolve_input_ref(raw, mix)
        .ok_or_else(|| match raw {
            "" | "0" => ApiError::EmptyPreview,
            "-1" => ApiError::EmptyProgram,
            _ => ApiError::InputNotFound(raw.into()),
        })
}

struct Resolve<'a> {
    params: &'a FunctionParams,
    snapshot: &'a StudioSnapshot,
    mix: MixId,
    value: &'a str,
    name: &'static str,
}

impl Resolve<'_> {
    fn id(&self) -> Result<InputId, ApiError> {
        resolve_input(self.snapshot, self.mix, &self.params.input)
    }
    fn record(&self) -> Result<&InputRecord, ApiError> {
        let id = self.id()?;
        self.snapshot
            .input_by_id(id)
            .ok_or_else(|| ApiError::InputNotFound(id.to_string()))
    }
    fn optional_input(&self) -> Result<Option<InputId>, ApiError> {
        if matches!(self.params.input.trim(), "" | "0") {
            Ok(None)
        } else {
            self.id().map(Some)
        }
    }
    fn number(&self) -> Result<f32, ApiError> {
        number(self.value)
    }
    fn dynamic(&self) -> Result<CoreCommand, ApiError> {
        let dynamic_slot =
            DynamicSlot::from_number(suffix_number(self.name)).expect("catalog dynamic slot");
        if self.name.starts_with("SetDynamicValue") {
            Ok(CoreCommand::SetDynamicValue {
                dynamic_slot,
                value: self.value.into(),
            })
        } else {
            let input = if clear_value(self.value) {
                None
            } else {
                Some(resolve_input(self.snapshot, self.mix, self.value)?)
            };
            Ok(CoreCommand::SetDynamicInput {
                dynamic_slot,
                input,
            })
        }
    }
}

fn suffix_number(name: &str) -> u8 {
    name.as_bytes()[name.len() - 1] - b'0'
}
fn clear_value(value: &str) -> bool {
    value.trim().is_empty() || value.trim().eq_ignore_ascii_case("none")
}
fn number(raw: &str) -> Result<f32, ApiError> {
    raw.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| ApiError::invalid("Value", "expected a finite number"))
}
fn integer<T: std::str::FromStr>(raw: &str) -> Result<T, ApiError> {
    raw.trim()
        .parse()
        .map_err(|_| ApiError::invalid("Value", "expected an integer"))
}
fn pair(raw: &str) -> Result<(&str, &str), ApiError> {
    raw.split_once(',')
        .ok_or_else(|| ApiError::invalid("Value", "expected two comma-separated values"))
}
fn on_off(name: &str, current: bool) -> bool {
    if name.ends_with("On") {
        true
    } else if name.ends_with("Off") {
        false
    } else {
        !current
    }
}

fn rundown_command(name: &str, value: &str) -> Result<CoreCommand, ApiError> {
    use openmix_core::CoreCommand as C;
    let value = value.trim();
    Ok(match name {
        "RundownGo" => C::RundownGo,
        "RundownHold" => C::RundownToggleHold,
        "RundownHoldOn" | "RundownHoldOff" => C::RundownSetHold {
            held: name.ends_with("On"),
        },
        "RundownSkip" => C::RundownSkip {
            cue_id: if value.is_empty() {
                None
            } else {
                Some(openmix_core::CueId(value.parse().map_err(|_| {
                    ApiError::invalid("Value", "expected cue UUID")
                })?))
            },
        },
        "RundownAutoAdvance" => C::RundownToggleAutoAdvance,
        "RundownAutoAdvanceOn" | "RundownAutoAdvanceOff" => C::RundownSetAutoAdvance {
            enabled: name.ends_with("On"),
        },
        "RundownSelectNext" => C::RundownSelectNext {
            cue_id: openmix_core::CueId(
                value
                    .parse()
                    .map_err(|_| ApiError::invalid("Value", "expected cue UUID"))?,
            ),
        },
        "RundownStop" => C::RundownStop,
        _ => return Err(ApiError::invalid("Function", "unknown rundown action")),
    })
}

fn auto_switch_command(
    name: &str,
    value: &str,
    snapshot: &openmix_core::StudioSnapshot,
) -> Result<CoreCommand, ApiError> {
    use openmix_core::CoreCommand as C;
    Ok(match name {
        "SetAutoSwitchEnabled" => C::SetAutoSwitchEnabled {
            enabled: match value.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                _ => return Err(ApiError::invalid("Value", "expected a boolean")),
            },
        },
        "ToggleAutoSwitch" => C::SetAutoSwitchEnabled {
            enabled: !snapshot.auto_switch.config.enabled,
        },
        "ResumeAutoSwitch" => C::ClearAutoSwitchOverride,
        _ => return Err(ApiError::invalid("Function", "unknown auto-switch action")),
    })
}

fn preset_command(name: &str) -> CoreCommand {
    match name {
        "UndoConfig" => CoreCommand::Undo,
        "RedoConfig" => CoreCommand::Redo,
        _ => CoreCommand::ResetStudio,
    }
}

fn single_target(category: Category, name: &str) -> bool {
    name.contains("Caption")
        || name.contains("DualCanvas")
        || name.starts_with("Rundown")
        || name.contains("AutoSwitch")
        || matches!(
            name,
            "JumpToCue"
                | "NextCue"
                | "PreviousCue"
                | "UndoConfig"
                | "RedoConfig"
                | "RunMacro"
                | "StopMacro"
                | "StopAllMacros"
        )
        || matches!(
            category,
            Category::Replay | Category::Ptz | Category::Browser
        )
}
