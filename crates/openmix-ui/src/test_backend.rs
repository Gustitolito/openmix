use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use openmix_audio::AudioCommand;
use openmix_compositor::SharedTextureHandle;
use openmix_core::{
    AudioMeterFrame, CoreCommand, InputCategory, InputSourceConfig, ProductionSettings,
    StudioEngine, StudioEvent, StudioSnapshot,
};
use openmix_video::VideoCommand;

use crate::{
    FileDialogRequest, FileDialogResult, ShortcutHandled, TelemetrySnapshot, UiBackend,
    UiDispatchError, UiKeyEvent, UiNotice,
};

#[derive(Debug)]
pub struct MockUiBackend {
    pub snapshot: Mutex<StudioSnapshot>,
    pub meters: Mutex<AudioMeterFrame>,
    pub telemetry: Mutex<TelemetrySnapshot>,
    pub commands: Mutex<Vec<CoreCommand>>,
    pub audio: Mutex<Vec<AudioCommand>>,
    pub keys: Mutex<Vec<UiKeyEvent>>,
    pub consume_keys: AtomicBool,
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
            meters: Mutex::new(AudioMeterFrame::default()),
            telemetry: Mutex::new(TelemetrySnapshot::default()),
            commands: Mutex::new(Vec::new()),
            audio: Mutex::new(Vec::new()),
            keys: Mutex::new(Vec::new()),
            consume_keys: AtomicBool::new(false),
        }
    }
}

impl UiBackend for MockUiBackend {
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
        Vec::new()
    }
    fn poll_notices(&self) -> Vec<UiNotice> {
        Vec::new()
    }
    fn dispatch_core(&self, cmd: CoreCommand) -> Result<(), UiDispatchError> {
        self.commands.lock().unwrap().push(cmd);
        Ok(())
    }
    fn dispatch_audio(&self, cmd: AudioCommand) -> Result<(), UiDispatchError> {
        self.audio.lock().unwrap().push(cmd);
        Ok(())
    }
    fn dispatch_video(&self, _cmd: VideoCommand) -> Result<(), UiDispatchError> {
        Ok(())
    }
    fn open_preset(&self, _path: &Path) -> Result<(), UiNotice> {
        Ok(())
    }
    fn save_preset(&self, _path: &Path, _name: &str) -> Result<(), UiNotice> {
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
    fn request_file_dialog(&self, _req: FileDialogRequest) {}
    fn poll_file_dialog_results(&self) -> Vec<FileDialogResult> {
        Vec::new()
    }
}
