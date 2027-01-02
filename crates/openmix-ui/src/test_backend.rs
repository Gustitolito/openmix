use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use openmix_audio::AudioCommand;
use openmix_compositor::SharedTextureHandle;
use openmix_core::{
    AudioMeterFrame, CoreCommand, InputCategory, InputSourceConfig, ProductionSettings,
    StudioEngine, StudioEvent, StudioSnapshot,
};
use openmix_video::{OutputSinkConfig, VideoCommand};

use crate::{
    FileDialogRequest, FileDialogResult, ShortcutHandled, TelemetrySnapshot, UiBackend,
    UiDispatchError, UiKeyEvent, UiNotice,
};

#[derive(Debug)]
pub struct MockUiBackend {
    pub snapshot: Mutex<StudioSnapshot>,
    pub screens: Mutex<Arc<crate::ScreenSources>>,
    pub devices: Mutex<Vec<crate::CaptureDeviceOption>>,
    pub meters: Mutex<AudioMeterFrame>,
    pub telemetry: Mutex<TelemetrySnapshot>,
    pub commands: Mutex<Vec<CoreCommand>>,
    pub video_commands: Mutex<Vec<(usize, VideoCommand)>>,
    pub audio: Mutex<Vec<AudioCommand>>,
    pub keys: Mutex<Vec<UiKeyEvent>>,
    pub consume_keys: AtomicBool,
    #[cfg(feature = "desktop")]
    pub update_output_busy: AtomicBool,
    pub events: Mutex<Vec<StudioEvent>>,
    pub notices: Mutex<Vec<UiNotice>>,
    pub file_requests: Mutex<Vec<FileDialogRequest>>,
    pub file_results: Mutex<Vec<FileDialogResult>>,
    pub saves: Mutex<Vec<PathBuf>>,
    pub sessions: Mutex<Vec<crate::SessionAction>>,
    pub output_config: Mutex<OutputSinkConfig>,
    pub live_external_routing: Mutex<
        Vec<(
            Option<openmix_core::OutputRoutingSource>,
            Option<openmix_core::AudioBusId>,
        )>,
    >,
    pub external_conflict: AtomicBool,
    pub vcam_start_outcomes: Mutex<Vec<(u64, Option<openmix_video::ExternalOutputConfig>)>>,
    pub next_vcam_start: std::sync::atomic::AtomicU64,
    pub initial_preset_name: Option<String>,
    pub initial_preset_path: Option<PathBuf>,
    pub function_names: Vec<String>,
}

impl MockUiBackend {
    pub fn new(count: usize) -> Self {
        let mut engine = StudioEngine::new(ProductionSettings::default());
        for index in 0..count {
            engine
                .apply(CoreCommand::AddInput {
                    id: None,
                    title: format!("Camera {}", index + 1),
                    short_title: None,
                    category: if index < 3 {
                        InputCategory::Red
                    } else {
                        InputCategory::Pink
                    },
                    source: InputSourceConfig::VideoFile {
                        path: format!("clip-{index}.mp4"),
                    },
                    insert_at: None,
                    auto_assign_bus: true,
                })
                .expect("input fixture");
        }
        Self {
            snapshot: Mutex::new(engine.snapshot()),
            screens: Mutex::default(),
            devices: Mutex::default(),
            meters: Mutex::new(AudioMeterFrame::default()),
            telemetry: Mutex::new(TelemetrySnapshot::default()),
            commands: Mutex::new(Vec::new()),
            video_commands: Mutex::default(),
            audio: Mutex::new(Vec::new()),
            keys: Mutex::new(Vec::new()),
            consume_keys: AtomicBool::new(false),
            #[cfg(feature = "desktop")]
            update_output_busy: AtomicBool::new(false),
            events: Mutex::default(),
            notices: Mutex::default(),
            file_requests: Mutex::default(),
            file_results: Mutex::default(),
            saves: Mutex::default(),
            sessions: Mutex::default(),
            output_config: Mutex::default(),
            live_external_routing: Mutex::default(),
            external_conflict: AtomicBool::new(false),
            vcam_start_outcomes: Mutex::default(),
            next_vcam_start: std::sync::atomic::AtomicU64::new(0),
            initial_preset_name: None,
            initial_preset_path: None,
            function_names: Vec::new(),
        }
    }
}

impl UiBackend for MockUiBackend {
    #[cfg(feature = "desktop")]
    fn update_output_busy(&self) -> bool {
        self.update_output_busy.load(Ordering::Relaxed)
    }

    fn submit_session(
        &self,
        action: crate::SessionAction,
        guard: crate::GuardStamp,
    ) -> Result<(), UiNotice> {
        assert_eq!(self.session_guard(), guard);
        match &action {
            crate::SessionAction::New => {
                self.dispatch_core(CoreCommand::ResetStudio)
                    .map_err(UiNotice::DispatchFailed)?;
                self.notices.lock().unwrap().push(UiNotice::SessionReset);
            }
            crate::SessionAction::Close => {
                self.notices.lock().unwrap().push(UiNotice::SessionClosed);
            }
            crate::SessionAction::Open(path) => self
                .notices
                .lock()
                .unwrap()
                .push(UiNotice::SessionOpened(path.clone())),
            crate::SessionAction::Restore => self
                .notices
                .lock()
                .unwrap()
                .push(UiNotice::RecoveryResolved { restored: true }),
        }
        self.sessions.lock().unwrap().push(action);
        Ok(())
    }
    fn screen_sources(&self) -> Arc<crate::ScreenSources> {
        self.screens.lock().unwrap().clone()
    }

    fn capture_devices(&self) -> Vec<crate::CaptureDeviceOption> {
        self.devices.lock().unwrap().clone()
    }

    fn snapshot(&self) -> Arc<StudioSnapshot> {
        Arc::new(self.snapshot.lock().unwrap().clone())
    }
    fn meters(&self) -> Arc<AudioMeterFrame> {
        Arc::new(self.meters.lock().unwrap().clone())
    }
    fn telemetry(&self) -> TelemetrySnapshot {
        *self.telemetry.lock().unwrap()
    }
    fn surface_handles(&self) -> Arc<[SharedTextureHandle]> {
        Arc::from([])
    }
    fn poll_events(&self) -> Vec<StudioEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn poll_notices(&self) -> Vec<UiNotice> {
        std::mem::take(&mut *self.notices.lock().unwrap())
    }
    fn dispatch_core(&self, cmd: CoreCommand) -> Result<(), UiDispatchError> {
        self.commands.lock().unwrap().push(cmd);
        Ok(())
    }
    fn dispatch_audio(&self, cmd: AudioCommand) -> Result<(), UiDispatchError> {
        self.audio.lock().unwrap().push(cmd);
        Ok(())
    }
    fn dispatch_video(&self, cmd: VideoCommand) -> Result<(), UiDispatchError> {
        let core_count = self.commands.lock().unwrap().len();
        self.video_commands.lock().unwrap().push((core_count, cmd));
        Ok(())
    }
    fn open_preset(&self, _path: &Path) -> Result<(), UiNotice> {
        Ok(())
    }
    fn save_preset(&self, path: &Path, _name: &str) -> Result<(), UiNotice> {
        self.saves.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
    fn restore_recovery(&self) -> Result<(), UiNotice> {
        Ok(())
    }
    fn discard_recovery(&self) -> Result<(), UiNotice> {
        Ok(())
    }
    fn forward_key_event(&self, event: UiKeyEvent) -> ShortcutHandled {
        self.keys.lock().unwrap().push(event);
        if self.consume_keys.load(Ordering::Relaxed) {
            ShortcutHandled::Consumed
        } else {
            ShortcutHandled::Unhandled
        }
    }
    fn request_file_dialog(&self, req: FileDialogRequest) {
        self.file_requests.lock().unwrap().push(req);
    }
    fn poll_file_dialog_results(&self) -> Vec<FileDialogResult> {
        std::mem::take(&mut *self.file_results.lock().unwrap())
    }
    fn output_config(&self) -> Option<OutputSinkConfig> {
        Some(self.output_config.lock().unwrap().clone())
    }
    fn update_dual_recording(
        &self,
        recording: openmix_video::RecordingConfig,
        dual_recording: Option<openmix_video::RecordingConfig>,
    ) -> Result<(), UiDispatchError> {
        let mut config = self.output_config.lock().unwrap().clone();
        config.recording = recording;
        config.dual_recording = dual_recording;
        self.dispatch_video(VideoCommand::UpdateOutputConfig { config })
    }
    fn update_external_output_live_routing(
        &self,
        video_source: Option<openmix_core::OutputRoutingSource>,
        audio_bus: Option<openmix_core::AudioBusId>,
    ) -> Result<(), UiDispatchError> {
        self.live_external_routing
            .lock()
            .unwrap()
            .push((video_source, audio_bus));
        Ok(())
    }
    fn start_virtual_camera(
        &self,
        _config: openmix_video::ExternalOutputConfig,
    ) -> Result<u64, UiDispatchError> {
        Ok(self.next_vcam_start.fetch_add(1, Ordering::AcqRel) + 1)
    }
    fn poll_vcam_start_outcomes(&self) -> Vec<(u64, Option<openmix_video::ExternalOutputConfig>)> {
        std::mem::take(&mut *self.vcam_start_outcomes.lock().unwrap())
    }
    fn take_external_output_conflict(&self) -> bool {
        self.external_conflict.swap(false, Ordering::AcqRel)
    }
    fn initial_preset_name(&self) -> Option<String> {
        self.initial_preset_name.clone()
    }
    fn initial_preset_path(&self) -> Option<PathBuf> {
        self.initial_preset_path.clone()
    }
    fn function_names(&self) -> Vec<String> {
        self.function_names.clone()
    }
}
