use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use egui::{Context, RawInput, Rect, pos2, vec2};
use openmix_core::InputState;
use openmix_ui::{MockTextureRegistry, StudioApp};

use openmix_ui as crate_api;

#[path = "../src/test_backend.rs"]
mod test_backend;

use crate_api::{
    CaptureDeviceOption, FileDialogRequest, FileDialogResult, GuardStamp, ScreenSources,
    SessionAction, ShortcutHandled, TelemetrySnapshot, UiBackend, UiDispatchError, UiKeyEvent,
    UiNotice,
};

fn studio_frame(c: &mut Criterion) {
    let backend = Arc::new(test_backend::MockUiBackend::new(32));
    {
        let mut snapshot = backend.snapshot.lock().unwrap();
        Arc::make_mut(&mut snapshot.inputs[0]).playback.state = InputState::Running;
        snapshot.outputs.recording.active = true;
        snapshot.mixes[0].fade_to_black.active = true;
    }
    let mut app = StudioApp::new(backend);
    let mut registry = MockTextureRegistry::default();
    let ctx = Context::default();
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))),
        ..RawInput::default()
    };
    let mut frame = || {
        let mut output = ctx.run_ui(input.clone(), |ui| app.show(ui, &mut registry));
        output.textures_delta.clear();
        output
    };
    let _ = frame();
    c.bench_function("studio frame / 32 inputs / 8 buses", |b| {
        b.iter(|| std::hint::black_box(frame()));
    });
}

criterion_group!(benches, studio_frame);
criterion_main!(benches);
