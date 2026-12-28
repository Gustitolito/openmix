use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use egui::{
    Context, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, epaint::Shape,
    vec2,
};
use openmix_audio::{AudioCommand, AudioTarget};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    AudioBusId, CallConnectionState, CallReturnAudio, CallRuntimeStatus, CallSourceConfig,
    CallVideoPreset, CoreCommand, InputCategory, InputId, InputSourceConfig, LayerConfig,
    LayerSlot, MixId, OutputRoutingSource, OverlayChannel, OverlayState, ProductionSettings,
    SlotNumber, StreamProtocol, StudioEngine, StudioEvent, StudioEventKind, TBarState,
    TransitionSlotIndex,
};
use openmix_core::{
    ReplayCaptureProfile, ReplayChannel, ReplayInputConfig, ReplayRuntimeStatus, TransitionKind,
};
use openmix_video::VideoCommand;

use crate::palette::{
    AUDIO_LABEL, LOOP_LABEL, MENU_LABEL, PAUSE_LABEL, PLAY_LABEL, RESET_LABEL,
    SEND_TO_MASTER_LABEL, SETTINGS_LABEL,
};
use crate::test_backend::MockUiBackend;
use crate::*;

#[path = "locale_tests.rs"]
mod i18n_locale_tests;

#[test]
fn i18n_catalog_glyph_coverage() {
    use openmix_i18n::{Locale, Message};
    let labels = [
        SETTINGS_LABEL,
        MENU_LABEL,
        PLAY_LABEL,
        PAUSE_LABEL,
        LOOP_LABEL,
        RESET_LABEL,
        SEND_TO_MASTER_LABEL,
        AUDIO_LABEL,
    ];
    let ctx = Context::default();
    crate::palette::install(&ctx);
    let mut output = ctx.run_ui(RawInput::default(), |ui| {
        ui.fonts_mut(|fonts| {
            for font in [
                egui::FontId::proportional(12.5),
                egui::FontId::monospace(12.5),
            ] {
                for label in labels
                    .into_iter()
                    .chain(["<>x|...-", "ÁÉÍÓÚ Ç ã ñ ¿¡ a\u{301} n\u{303} c\u{327}"])
                {
                    assert!(
                        fonts.has_glyphs(&font, label),
                        "Missing glyph in {label:?} for {font:?}"
                    );
                }
                for locale in Locale::ALL {
                    for pseudo in [false, true] {
                        crate::i18n::with_locale(locale, pseudo, || {
                            for &message in Message::ALL {
                                let text = crate::i18n::tr(message);
                                for glyph in text.chars().filter(|c| !c.is_control()) {
                                    assert!(
                                        fonts.has_glyphs(&font, glyph.encode_utf8(&mut [0; 4])),
                                        "{locale:?} {message:?} {font:?} missing {glyph:?}"
                                    );
                                }
                            }
                        });
                    }
                }
            }
        });
    });
    output.textures_delta.clear();
}

struct Harness {
    ctx: Context,
    app: StudioApp,
    backend: Arc<MockUiBackend>,
    textures: MockTextureRegistry,
    size: egui::Vec2,
    time: f64,
    output: FullOutput,
}

impl Harness {
    fn new(inputs: usize) -> Self {
        let backend = Arc::new(MockUiBackend::new(inputs));
        let mut result = Self {
            ctx: Context::default(),
            app: StudioApp::new(backend.clone()),
            backend,
            textures: MockTextureRegistry::default(),
            size: vec2(1920.0, 1080.0),
            time: 0.0,
            output: FullOutput::default(),
        };
        result.frame(Vec::new());
        result.frame(Vec::new());
        result
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 0.016;
        self.output = self.ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                events,
                ..RawInput::default()
            },
            |ui| self.app.show(ui, &mut self.textures),
        );
        self.output.textures_delta.clear();
    }

    fn registered_frame(&mut self, input: RawInput) {
        self.output = self.ctx.run_ui(input, |ui| self.app.show_registered(ui));
        self.output.textures_delta.clear();
    }

    fn idle(&mut self) {
        self.frame(Vec::new());
        self.frame(Vec::new());
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.frame(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }]);
        self.frame(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed: false,
            repeat: false,
            modifiers,
        }]);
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

    fn click(&mut self, point: Pos2) {
        self.frame(vec![Event::PointerMoved(point)]);
        self.pointer(point, true);
        self.pointer(point, false);
    }

    fn click_text(&mut self, label: &str) {
        let point = self.text_pos(label);
        self.click(point);
    }

    fn text_pos(&self, label: &str) -> Pos2 {
        let texts = self.texts();
        texts
            .iter()
            .find_map(|(text, point)| (label == text).then_some(*point))
            .unwrap_or_else(|| {
                panic!(
                    "Missing {label:?} in {:?}",
                    texts.iter().map(|(text, _)| text).collect::<Vec<_>>()
                )
            })
    }

    fn texts(&self) -> Vec<(String, Pos2)> {
        self.shapes()
            .into_iter()
            .filter_map(|shape| {
                let Shape::Text(text) = shape else {
                    return None;
                };
                Some((
                    text.galley.text().to_owned(),
                    text.pos + text.galley.rect.center().to_vec2(),
                ))
            })
            .collect()
    }

    fn shapes(&self) -> Vec<&Shape> {
        fn flatten<'a>(shape: &'a Shape, shapes: &mut Vec<&'a Shape>) {
            if let Shape::Vec(nested) = shape {
                for shape in nested {
                    flatten(shape, shapes);
                }
            } else {
                shapes.push(shape);
            }
        }
        let mut shapes = Vec::new();
        for clipped in &self.output.shapes {
            flatten(&clipped.shape, &mut shapes);
        }
        shapes
    }

    fn id(&self, slot: usize) -> openmix_core::InputId {
        self.backend.snapshot.lock().unwrap().inputs[slot - 1].id
    }

    fn take(&self) -> Vec<CoreCommand> {
        std::mem::take(&mut *self.backend.commands.lock().unwrap())
    }

    fn tbar_top(&self) -> Pos2 {
        self.shapes()
            .into_iter()
            .find_map(|shape| match shape {
                Shape::LineSegment { points, stroke }
                    if stroke.width.to_bits() == 5.0_f32.to_bits()
                        && (points[1].y - points[0].y - 111.0).abs() < 0.1 =>
                {
                    Some(points[0])
                }
                _ => None,
            })
            .expect("T-bar track")
    }

    fn tbar_drag(&mut self, initial: f32, positions: &[f32]) {
        let top = self.tbar_top();
        let at = |raw| top + vec2(0.0, raw * 111.0);
        self.pointer(at(initial), true);
        for &raw in positions {
            self.frame(vec![Event::PointerMoved(at(raw))]);
        }
        self.pointer(at(*positions.last().unwrap()), false);
    }
}

#[test]
fn ptz_right_button_nudges_on_click_and_moves_until_held_press_is_released() {
    let mut h = Harness::new(1);
    let id = h.id(1);
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        let input = Arc::make_mut(&mut snapshot.inputs[0]);
        input.ptz = Some(openmix_core::PtzConfig {
            enabled: true,
            protocol: openmix_core::PtzProtocol::Virtual,
            ..Default::default()
        });
        input.ptz_status = openmix_core::PtzRuntimeStatus {
            connected: true,
            pan: 0.25,
            zoom: 0.10,
            active_preset: Some(1),
            ..Default::default()
        };
    }
    h.app.open_ptz(Some(id));
    h.idle();
    h.idle();
    h.text_pos("Status: Connected | Pan: +0.25 | Tilt: +0.00 | Zoom: 0.10 | Preset: 1");
    let right = h.text_pos("R");
    h.frame(vec![Event::PointerMoved(right)]);

    for click in [true, false] {
        if click {
            h.frame(
                [true, false]
                    .map(|pressed| Event::PointerButton {
                        pos: right,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    })
                    .into(),
            );
        } else {
            h.pointer(right, true);
        }
        assert!(matches!(
            h.backend.video_commands.lock().unwrap().as_slice(),
            [(_, VideoCommand::PtzMove { id: moved, pan, .. })] if *moved == id && *pan > 0.0
        ));
        let hold = h.app.ptz_held.as_mut().unwrap();
        assert_eq!(hold.pointer_released, click);
        // Advance the hold clock without sleeping or changing the pointer state.
        hold.started_at = Instant::now()
            .checked_sub(Duration::from_millis(160))
            .unwrap();
        h.idle();
        if !click {
            assert!(h.app.ptz_held.is_some());
            assert_eq!(h.backend.video_commands.lock().unwrap().len(), 1);
            h.pointer(right, false);
        }
        assert!(h.app.ptz_held.is_none());
        let commands = std::mem::take(&mut *h.backend.video_commands.lock().unwrap());
        assert!(matches!(
            commands.as_slice(),
            [(_, VideoCommand::PtzMove { .. }), (_, VideoCommand::PtzStop { id: stopped })]
                if *stopped == id
        ));
    }
}

fn replay_studio() -> (Harness, StudioEngine, InputId) {
    let mut h = Harness::new(0);
    let mut studio = StudioEngine::new(ProductionSettings::default());
    let camera = InputId::new();
    studio
        .apply(CoreCommand::AddInput {
            id: Some(camera),
            title: "Game Camera".into(),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::Color {
                rgba: [20, 40, 60, 255],
            },
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
    *h.backend.snapshot.lock().unwrap() = studio.snapshot();
    h.idle();
    (h, studio, camera)
}

fn add_replay_channel(
    h: &mut Harness,
    studio: &mut StudioEngine,
    channel: ReplayChannel,
) -> InputId {
    let id = InputId::new();
    studio
        .apply(CoreCommand::AddInput {
            id: Some(id),
            title: format!("Replay {}", channel.label()),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::Replay(ReplayInputConfig { channel }),
            insert_at: None,
            auto_assign_bus: false,
        })
        .unwrap();
    *h.backend.snapshot.lock().unwrap() = studio.snapshot();
    h.idle();
    id
}

fn replay_telemetry(h: &mut Harness, studio: &mut StudioEngine, export_in_progress: bool) {
    studio
        .apply(CoreCommand::ReportReplayRuntime {
            status: ReplayRuntimeStatus {
                buffer_start_ms: 1_000,
                buffer_end_ms: 46_200,
                captured_frames: [100, 80, 0, 0],
                dropped_frames: [1, 2, 0, 0],
                storage_used_bytes: 50 * 1024 * 1024,
                storage_limit_bytes: 512 * 1024 * 1024,
                export_in_progress,
                ..ReplayRuntimeStatus::default()
            },
            channel_positions_ms: [46_200; 2],
            channel_completed: [false; 2],
        })
        .unwrap();
    *h.backend.snapshot.lock().unwrap() = studio.snapshot();
    h.idle();
}

#[test]
fn replay_entry_points_create_inputs_and_select_the_on_air_channel() {
    let (mut h, mut studio, _) = replay_studio();
    h.press_control("+ Add Input");
    let group = h
        .texts()
        .into_iter()
        .rfind(|(s, _)| s == "Replay")
        .unwrap()
        .1;
    h.click(group);
    h.idle();
    h.press_control("Channel B");
    h.submit_input();
    assert!(matches!(
        h.apply_commands(&mut studio).as_slice(),
        [CoreCommand::AddInput { title, source: InputSourceConfig::Replay(config), .. }]
            if title == "Replay B" && config.channel == ReplayChannel::B
    ));
    let replay_b = h.id(2);

    h.press_control("+ Add Input");
    let group = h
        .texts()
        .into_iter()
        .rfind(|(s, _)| s == "Replay")
        .unwrap()
        .1;
    h.click(group);
    h.idle();
    h.press_control("Channel B (Assigned)");
    h.submit_input();
    assert_eq!(h.take(), []);
    h.press_control("Cancel");

    h.press_control("Replay");
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::ReplayController));
    h.press_control("Add Replay A");
    assert!(matches!(
        h.apply_commands(&mut studio).as_slice(),
        [CoreCommand::AddInput { title, source: InputSourceConfig::Replay(config), .. }]
            if title == "Replay A" && config.channel == ReplayChannel::A
    ));
    h.app.state.open_modal = None;
    h.idle();
    let card = h
        .texts()
        .into_iter()
        .filter(|(s, _)| s == "Replay")
        .nth(1)
        .unwrap()
        .1;
    h.click(card);
    h.idle();
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::ReplayController));
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::SelectReplayChannel {
            channel: ReplayChannel::B
        }]
    );

    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(replay_b);
    snapshot.replay.selected_channel = ReplayChannel::A;
    *h.backend.snapshot.lock().unwrap() = snapshot;
    h.app.state.open_modal = None;
    h.idle();
    h.press_control("Replay B ON AIR");
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::ReplayController));
    assert_eq!(
        h.take(),
        [CoreCommand::SelectReplayChannel {
            channel: ReplayChannel::B
        }]
    );
}

#[test]
fn replay_quad_toggles_the_selected_channel_and_selects_a_quadrant() {
    let (mut h, mut studio, _) = replay_studio();
    add_replay_channel(&mut h, &mut studio, ReplayChannel::B);
    h.press_control("Replay");
    h.press_control("Channel B");
    h.apply_commands(&mut studio);
    h.press_control("Quad View");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::ReplaySetQuadView {
            channel: ReplayChannel::B,
            enabled: true,
        }]
    );
    assert!(studio.state().replay.channels[1].quad_view);
    assert!(!studio.state().replay.channels[0].quad_view);
    h.press_control("Cam 4");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::ReplayChannelSelectCamera {
            channel: ReplayChannel::B,
            camera: 3,
        }]
    );
}

#[test]
fn configuration_history_toolbar_and_keyboard_use_the_snapshot() {
    let mut h = Harness::new(0);
    h.key(Key::Z, Modifiers::CTRL);
    assert_eq!(h.take(), []);
    {
        let mut state = h.backend.snapshot.lock().unwrap();
        state.history.can_undo = true;
        state.history.can_redo = true;
    }
    h.idle();
    h.press_control("Undo");
    assert_eq!(h.take(), [CoreCommand::Undo]);
    h.key(Key::Y, Modifiers::CTRL);
    assert_eq!(h.take(), [CoreCommand::Redo]);
    h.key(
        Key::Z,
        Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert_eq!(h.take(), [CoreCommand::Redo]);

    h.key(Key::F, Modifiers::CTRL);
    assert!(h.ctx.egui_wants_keyboard_input());
    h.key(Key::Z, Modifiers::CTRL);
    assert_eq!(h.take(), []);
}

#[test]
fn replay_setup_applies_config_and_directory_and_draws_labels() {
    let (mut h, mut studio, camera) = replay_studio();
    add_replay_channel(&mut h, &mut studio, ReplayChannel::B);
    h.press_control("Replay");
    h.press_control("Setup");
    let unassigned = h.texts().into_iter().find(|(s, _)| s == "None").unwrap().1;
    h.click(unassigned);
    h.idle();
    assert!(!h.texts().iter().any(|(label, _)| label == "#2 Replay B"));
    h.press_control("#1 Game Camera");
    h.press_control("720p");
    h.press_control("Native");
    let transition = h.texts().into_iter().find(|(s, _)| s == "Fade").unwrap().1;
    h.click(transition);
    h.idle();
    h.press_control("Stinger 2");

    let directory = PathBuf::from("replay-storage");
    h.choose_file(FileDialogKind::SelectReplayDirectory, directory);
    let commands = h.apply_commands(&mut studio);
    assert!(
        matches!(&commands[..], [CoreCommand::SetReplayConfig { config }]
        if config.storage_directory == "replay-storage" && config.camera_inputs == [None; 4])
    );
    h.press_control("Apply");
    let commands = h.apply_commands(&mut studio);
    assert!(
        matches!(&commands[..], [CoreCommand::SetReplayConfig { config }]
        if config.camera_inputs[0] == Some(camera)
            && config.storage_directory == "replay-storage"
            && config.capture_profile == ReplayCaptureProfile::Native
            && config.transition_in == TransitionKind::Stinger2)
    );
    h.press_control("Start Buffer");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::SetReplayRecording { active: true }]
    );
    h.text_pos("Replay BUF");
    assert!(
        h.shapes()
            .into_iter()
            .any(|shape| matches!(shape, Shape::Circle(circle)
        if circle.fill == crate::palette::TALLY_PROGRAM && (circle.radius - 3.0).abs() < 0.01))
    );

    assert_replay_labels(
        &mut h,
        &studio,
        &["Stop Buffer", "Min Free Disk", "Playlist Crossfade"],
    );
    h.idle();
    h.press_control("Setup");
    assert_replay_labels(
        &mut h,
        &studio,
        &["Replay Controller", "Replay -> AIR", "B8 (0)"],
    );
}

fn assert_replay_labels(h: &mut Harness, studio: &StudioEngine, expected: &[&str]) {
    let snapshot = studio.snapshot();
    let ctx = Context::default();
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..RawInput::default()
    };
    ctx.run_ui(input.clone(), |ui| h.app.modals(ui.ctx(), &snapshot))
        .textures_delta
        .clear();
    h.output = ctx.run_ui(input, |ui| h.app.modals(ui.ctx(), &snapshot));
    h.output.textures_delta.clear();
    for label in expected {
        h.text_pos(label);
    }
    assert!(h.texts().iter().all(|(text, _)| !text.contains('\u{fffd}')));
}

#[test]
fn replay_gauge_excludes_old_pinned_event() {
    let (mut h, mut studio, _) = replay_studio();
    add_replay_channel(&mut h, &mut studio, ReplayChannel::A);
    replay_telemetry(&mut h, &mut studio, false);
    h.press_control("Replay");
    h.press_control("-5s");
    h.apply_commands(&mut studio);
    let mut status = studio.snapshot().replay.runtime.clone();
    status.buffer_start_ms = studio.snapshot().replay.events[0].mark_in_ms;
    status.rolling_start_ms = 305_000;
    status.buffer_end_ms = 365_000;
    studio
        .apply(CoreCommand::ReportReplayRuntime {
            status,
            channel_positions_ms: [365_000; 2],
            channel_completed: [false; 2],
        })
        .unwrap();
    *h.backend.snapshot.lock().unwrap() = studio.snapshot();
    h.idle();
    h.text_pos("60.0s / 60s");
}

#[test]
fn replay_monitor_scrub_marks_speed_and_angles() {
    let (mut h, mut studio, _) = replay_studio();
    let replay = add_replay_channel(&mut h, &mut studio, ReplayChannel::A);
    replay_telemetry(&mut h, &mut studio, false);
    h.press_control("Replay");
    h.text_pos("45.2s / 60s");
    h.text_pos("50 / 512 MB | 3 dropped");
    let target = SurfaceTarget::Input(replay);
    h.app.surfaces.sync_mock(
        &[SurfaceInfo {
            target,
            generation: 1,
            width: 1280,
            height: 720,
        }],
        &mut h.textures,
    );
    let texture = h.app.surfaces.get(target).unwrap().texture_id;
    h.time += 0.016;
    h.registered_frame(RawInput {
        time: Some(h.time),
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..RawInput::default()
    });
    assert!(
        h.shapes()
            .into_iter()
            .any(|shape| matches!(shape, Shape::Mesh(mesh) if mesh.texture_id == texture))
    );

    h.press_control("Cam 2");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::ReplayChannelSelectCamera {
            channel: ReplayChannel::A,
            camera: 1
        }]
    );
    h.text_pos("CAM 2");
    h.press_control("0.25x");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::ReplayChannelSetSpeed {
            channel: ReplayChannel::A,
            speed: 0.25
        }]
    );
    let marker = h.shapes().into_iter().rfind(|shape| {
        matches!(shape, Shape::Circle(c) if c.fill == crate::palette::TEXT_PRIMARY && (c.radius - 3.5).abs() < 0.01)
    }).unwrap();
    let Shape::Circle(marker) = marker else {
        unreachable!()
    };
    let seek = marker.center - vec2(160.0, 0.0);
    h.click(seek);
    h.idle();
    let commands = h.apply_commands(&mut studio);
    assert!(
        matches!(&commands[..], [CoreCommand::ReplayChannelSeek { channel: ReplayChannel::A, position_ms }]
        if (1_000..46_200).contains(position_ms))
    );
    h.press_control("Mark In");
    assert!(matches!(
        h.apply_commands(&mut studio).as_slice(),
        [CoreCommand::ReplayMarkIn { at_ms: Some(_) }]
    ));
    h.press_control("Cancel");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::ReplayMarkCancel]
    );
    h.press_control("Mark In");
    h.apply_commands(&mut studio);
    h.press_control("Live");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::ReplayChannelGoLive {
            channel: ReplayChannel::A
        }]
    );
    h.press_control("Mark Out");
    assert!(matches!(
        h.apply_commands(&mut studio).as_slice(),
        [CoreCommand::ReplayMarkOut {
            at_ms: None,
            camera: Some(1),
            ..
        }]
    ));
}

#[test]
fn replay_banks_edit_events_and_dispatch_export() {
    let (mut h, mut studio, _) = replay_studio();
    add_replay_channel(&mut h, &mut studio, ReplayChannel::A);
    replay_telemetry(&mut h, &mut studio, false);
    h.press_control("Replay");
    h.press_control("Cam 2");
    h.apply_commands(&mut studio);
    h.press_control("B8 (0)");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::SelectReplayBank { bank: 7 }]
    );
    h.press_control("-5s");
    assert!(matches!(
        h.apply_commands(&mut studio).as_slice(),
        [CoreCommand::ReplayMarkLastSeconds { seconds: 5, .. }]
    ));
    h.text_pos("B8 (1)");
    let event_id = studio.snapshot().replay.events[0].id;
    h.replace_text("Replay 1", "Final play");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(
        matches!(h.apply_commands(&mut studio).as_slice(), [CoreCommand::UpdateReplayEvent { id, name: Some(name), .. }]
        if *id == event_id && name == "Final play")
    );
    h.press_control("Favorite");
    assert!(
        matches!(h.apply_commands(&mut studio).as_slice(), [CoreCommand::UpdateReplayEvent { id, favorite: Some(true), .. }]
        if *id == event_id)
    );
    h.press_control("Export");
    let request = h.backend.file_requests.lock().unwrap().pop().unwrap();
    assert_eq!(
        request.kind,
        FileDialogKind::ExportReplayClip {
            event_id,
            camera: 1,
            speed: 0.50
        }
    );
    h.backend
        .file_results
        .lock()
        .unwrap()
        .push(FileDialogResult {
            request_id: request.request_id,
            kind: request.kind,
            path: Some(PathBuf::from("highlight")),
        });
    h.idle();
    assert!(
        matches!(h.backend.video_commands.lock().unwrap().as_slice(),
        [(_, VideoCommand::ExportReplayClip { event_id: id, camera: 1, speed, output_path })]
            if *id == event_id && (*speed - 0.50).abs() < f32::EPSILON && output_path == &PathBuf::from("highlight.mp4"))
    );

    replay_telemetry(&mut h, &mut studio, true);
    h.text_pos("Exporting...");
    h.press_control("Export");
    assert!(h.backend.file_requests.lock().unwrap().is_empty());
    h.press_control("Clear Bank");
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::ClearReplayBank { bank: 7 }]
    );
    h.text_pos("B8 (0)");
}

#[test]
fn ui_01_layout_and_breakpoints() {
    let mut h = Harness::new(12);
    for (width, height, breakpoint) in [
        (1920.0, 1080.0, Breakpoint::Wide),
        (1280.0, 720.0, Breakpoint::Standard),
        (1024.0, 640.0, Breakpoint::Compact),
    ] {
        h.size = vec2(width, height);
        h.idle();
        assert_eq!(h.app.breakpoint, breakpoint);
        for rect in h.app.monitor_rects {
            assert!(rect.is_positive());
            assert!((rect.aspect_ratio() - 16.0 / 9.0).abs() < 0.0001);
        }
        assert_eq!(
            h.texts()
                .iter()
                .any(|(label, _)| label
                    == openmix_i18n::Locale::En.text(openmix_i18n::Message::Audio)),
            breakpoint != Breakpoint::Compact
        );
    }
}

#[test]
fn ui_02_tally_and_snapshot_sync() {
    let mut h = Harness::new(3);
    let (program, preview, overlay) = (h.id(1), h.id(2), h.id(3));
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        snapshot.mixes[0].program = Some(program);
        snapshot.mixes[0].preview = Some(preview);
        snapshot.overlays[0].input = Some(overlay);
        snapshot.overlays[0].state = OverlayState::OnAir;
        snapshot.overlays[0].progress = 1.0;
    }
    h.idle();
    h.text_pos("PGM | ON AIR");
    h.text_pos("#1");
    h.text_pos("#2");
    assert!(h.texts().iter().any(|(text, _)| text.starts_with("#1 PGM")));
    assert!(h.texts().iter().any(|(text, _)| text.starts_with("#2 PRV")));
    assert!(
        h.shapes()
            .iter()
            .any(|shape| matches!(shape, Shape::Rect(rect) if rect.fill == OVERLAY_1))
    );
    let snapshot = h.backend.snapshot.lock().unwrap();
    assert!(
        snapshot
            .overlay_mask_for_input(overlay)
            .contains(openmix_core::OverlayMask::OVERLAY_1)
    );
}

#[test]
fn ui_03_hotkey_dispatch() {
    let mut h = Harness::new(10);
    let input = h.id(2);
    h.backend.snapshot.lock().unwrap().mixes[0].preview = Some(input);
    for (key, mods) in [
        (Key::Space, Modifiers::NONE),
        (Key::Enter, Modifiers::NONE),
        (Key::F2, Modifiers::NONE),
        (Key::F9, Modifiers::NONE),
        (Key::Num1, Modifiers::NONE),
        (Key::Num0, Modifiers::NONE),
        (Key::Num3, Modifiers::SHIFT),
    ] {
        h.key(key, mods);
    }
    let mix = MixId::Main;
    assert_eq!(
        h.take(),
        [
            CoreCommand::Cut { mix },
            CoreCommand::TriggerTransitionSlot {
                mix,
                transition_slot: TransitionSlotIndex::Slot1,
                target_input: None
            },
            CoreCommand::TriggerTransitionSlot {
                mix,
                transition_slot: TransitionSlotIndex::Slot2,
                target_input: None
            },
            CoreCommand::ToggleFadeToBlack,
            CoreCommand::SetPreview {
                mix,
                input: h.id(1)
            },
            CoreCommand::SetPreview {
                mix,
                input: h.id(10)
            },
            CoreCommand::OverlayToggle {
                channel: OverlayChannel::Channel3,
                input
            },
        ]
    );
}

#[test]
fn ui_04_focus_guard() {
    let mut h = Harness::new(3);
    h.key(Key::F, Modifiers::CTRL);
    assert!(h.ctx.egui_wants_keyboard_input());
    for (key, mods) in [
        (Key::Num1, Modifiers::NONE),
        (Key::Space, Modifiers::NONE),
        (Key::Enter, Modifiers::NONE),
        (Key::M, Modifiers::CTRL),
        (Key::R, Modifiers::CTRL),
        (Key::F11, Modifiers::NONE),
    ] {
        h.key(key, mods);
    }
    assert_eq!(h.take(), []);
    assert_eq!(h.backend.keys.lock().unwrap().len(), 1);
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::Space, Modifiers::NONE);
    assert_eq!(h.take(), [CoreCommand::Cut { mix: MixId::Main }]);
}

fn test_monitors(count: usize) -> Vec<MonitorDescriptor> {
    (0..count)
        .map(|index| MonitorDescriptor {
            index,
            name: format!("Display {}", index + 1),
            width_px: 1920,
            height_px: 1080,
            scale_factor: 1.0,
            is_primary: index == 0,
        })
        .collect()
}

#[test]
fn fullscreen_monitor_resolution_with_zero_to_three_monitors() {
    let monitors = test_monitors(3);
    for (count, output_1, output_2) in [
        (0, None, None),
        (1, Some(0), Some(0)),
        (2, Some(1), Some(0)),
        (3, Some(1), Some(2)),
    ] {
        assert_eq!(resolve_monitor_index(None, 1, &monitors[..count]), output_1);
        assert_eq!(resolve_monitor_index(None, 2, &monitors[..count]), output_2);
    }
    assert_eq!(resolve_monitor_index(Some(0), 1, &monitors), Some(0));
    assert_eq!(resolve_monitor_index(Some(1), 2, &monitors), Some(1));
    assert_eq!(resolve_monitor_index(Some(5), 1, &monitors), Some(1));
}

#[test]
fn fullscreen_footer_and_f11_toggle_output_1() {
    let mut h = Harness::new(0);
    h.click_text("FS");
    assert_eq!(
        h.take(),
        [CoreCommand::SetFullscreen {
            output_index: 1,
            active: true
        }]
    );
    h.backend.snapshot.lock().unwrap().outputs.fullscreen.active = true;
    h.idle();
    h.text_pos("FS ON");
    h.key(Key::F11, Modifiers::NONE);
    assert_eq!(
        h.take(),
        [CoreCommand::SetFullscreen {
            output_index: 1,
            active: false
        }]
    );

    let pos = h.text_pos("FS ON");
    for pressed in [true, false] {
        h.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    h.idle();
    h.text_pos("Target Monitor");
    h.text_pos("Source");
    assert_eq!(h.take(), []);
}

#[test]
fn fullscreen_settings_dispatch_monitor_source_and_active_for_output_2() {
    let mut h = Harness::new(1);
    h.app.set_monitors(test_monitors(2));
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        snapshot.outputs.fullscreen.active = true;
        snapshot.outputs.fullscreen.source_2 = OutputRoutingSource::Multiview;
    }
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(
        OutputSettingsTab::ExternalFullscreen,
    ));
    h.idle();
    h.text_pos("Fullscreen Display 1");
    h.text_pos("Fullscreen Display 2");
    h.click_text("Activate");
    assert_eq!(
        h.take(),
        [CoreCommand::SetFullscreen {
            output_index: 2,
            active: true
        }]
    );
    let last_matching = |h: &Harness, label: &str| {
        h.texts()
            .into_iter()
            .rfind(|(text, _)| text == label)
            .unwrap()
            .1
    };
    h.click(last_matching(&h, "Auto (Secondary)"));
    h.idle();
    h.click_text("Monitor 2 | 1920x1080");
    assert_eq!(
        h.take(),
        [CoreCommand::SetFullscreenMonitor {
            output_index: 2,
            monitor_index: Some(1)
        }]
    );
    h.click_text("Multiview");
    h.idle();
    h.click_text("Input #1 Camera 1");
    assert_eq!(
        h.take(),
        [CoreCommand::SetFullscreenSource {
            output_index: 2,
            source: OutputRoutingSource::Input(h.id(1))
        }]
    );
}

#[test]
fn fullscreen_viewports_resolve_registered_routes() {
    let mut h = Harness::new(1);
    let input = h.id(1);
    let routes = [
        (
            OutputRoutingSource::Program,
            SurfaceTarget::Program(MixId::Main),
        ),
        (
            OutputRoutingSource::Preview,
            SurfaceTarget::Preview(MixId::Main),
        ),
        (OutputRoutingSource::Multiview, SurfaceTarget::Multiview),
        (
            OutputRoutingSource::VerticalProgram,
            SurfaceTarget::VerticalProgram,
        ),
        (
            OutputRoutingSource::Mix(MixId::Mix2),
            SurfaceTarget::Program(MixId::Mix2),
        ),
        (
            OutputRoutingSource::Mix(MixId::Mix3),
            SurfaceTarget::Program(MixId::Mix3),
        ),
        (
            OutputRoutingSource::Mix(MixId::Mix4),
            SurfaceTarget::Program(MixId::Mix4),
        ),
        (
            OutputRoutingSource::Input(input),
            SurfaceTarget::Fullscreen(1),
        ),
        (
            OutputRoutingSource::Input(input),
            SurfaceTarget::Fullscreen(2),
        ),
        (
            OutputRoutingSource::Input(input),
            SurfaceTarget::InputThumbnail(input),
        ),
    ];
    h.app.surfaces.sync_mock(
        &routes.map(|(_, target)| SurfaceInfo {
            target,
            generation: 1,
            width: 1920,
            height: 1080,
        }),
        &mut h.textures,
    );
    h.app.set_monitors(test_monitors(2));
    h.ctx.set_embed_viewports(false);
    let first = crate::fullscreen::fullscreen_viewport_id(1);
    let second = crate::fullscreen::fullscreen_viewport_id(2);
    let mut minimized = RawInput::default();
    minimized
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .minimized = Some(true);
    for (source, target) in routes.into_iter().take(7) {
        {
            let mut snapshot = h.backend.snapshot.lock().unwrap();
            let fullscreen = &mut snapshot.outputs.fullscreen;
            fullscreen.active = true;
            fullscreen.output_2_active = true;
            fullscreen.source_1 = source;
            fullscreen.source_2 = OutputRoutingSource::Input(input);
            fullscreen.monitor_1 = Some(0);
        }
        h.registered_frame(minimized.clone());
        let first_window = &h.output.viewport_output[&first];
        assert_eq!(first_window.builder.decorations, Some(false));
        assert_eq!(first_window.builder.fullscreen, Some(true));
        assert_eq!(first_window.builder.monitor, Some(0));
        assert_eq!(h.output.viewport_output[&second].builder.monitor, Some(1));
        assert_eq!(
            *h.app.fullscreen_viewports[0].surface.read().unwrap(),
            h.app.surfaces.get(target)
        );
        assert_eq!(
            *h.app.fullscreen_viewports[1].surface.read().unwrap(),
            h.app.surfaces.get(SurfaceTarget::Fullscreen(2))
        );
    }
}

#[test]
fn fullscreen_close_and_remote_deactivation_remove_only_the_target_window() {
    let mut h = Harness::new(0);
    h.ctx.set_embed_viewports(false);
    let mut minimized = RawInput::default();
    minimized
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .minimized = Some(true);
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        snapshot.outputs.fullscreen.active = true;
        snapshot.outputs.fullscreen.output_2_active = true;
    }
    let first = crate::fullscreen::fullscreen_viewport_id(1);
    let second = crate::fullscreen::fullscreen_viewport_id(2);
    h.registered_frame(minimized.clone());
    let callback = h.output.viewport_output[&second]
        .viewport_ui_cb
        .as_ref()
        .unwrap();
    let mut raw = RawInput {
        viewport_id: second,
        ..RawInput::default()
    };
    raw.viewports.insert(
        second,
        egui::ViewportInfo {
            events: vec![egui::ViewportEvent::Close],
            ..egui::ViewportInfo::default()
        },
    );
    h.ctx.run_ui(raw, |ui| callback(ui)).textures_delta.clear();
    assert_eq!(
        h.take(),
        [CoreCommand::SetFullscreen {
            output_index: 2,
            active: false
        }]
    );
    h.backend
        .snapshot
        .lock()
        .unwrap()
        .outputs
        .fullscreen
        .output_2_active = false;
    h.registered_frame(minimized);
    assert!(h.output.viewport_output.contains_key(&first));
    assert!(!h.output.viewport_output.contains_key(&second));
}

#[test]
fn ui_05_tbar_drag_and_release() {
    let mut h = Harness::new(2);
    h.tbar_drag(0.0, &[0.2, 0.50]);
    assert!(
        matches!(h.take().last(), Some(CoreCommand::SetTBar { position, .. }) if (*position - 0.50).abs() < 0.001)
    );
    h.backend.snapshot.lock().unwrap().mixes[0].tbar.position = 0.50;
    h.idle();
    h.tbar_drag(0.50, &[0.8, 0.98]);
    assert_eq!(
        h.take().last(),
        Some(&CoreCommand::SetTBar {
            mix: MixId::Main,
            position: 1.0
        })
    );
    h.backend.snapshot.lock().unwrap().mixes[0].tbar = TBarState {
        position: 0.4,
        inverted: true,
    };
    h.idle();
    let expected = h.tbar_top().y + 0.6 * 111.0;
    assert!(h.shapes().iter().any(|shape| matches!(shape, Shape::Rect(rect) if (rect.rect.width() - 33.0).abs() < 0.1 && (rect.rect.center().y - expected).abs() < 0.1)));
}

#[test]
fn ui_06_tbar_cancel() {
    let mut h = Harness::new(2);
    h.tbar_drag(0.0, &[0.25, 0.02]);
    assert_eq!(
        h.take().last(),
        Some(&CoreCommand::SetTBar {
            mix: MixId::Main,
            position: 0.0
        })
    );
    h.click(h.tbar_top() + vec2(0.0, 0.30 * 111.0));
    assert!(matches!(
        h.take().as_slice(),
        [CoreCommand::SetTBar { position, .. }] if (*position - 0.30).abs() < 0.001
    ));
}

#[test]
fn tbar_reverses_after_release_and_click_cancels_without_swapping() {
    let mut h = Harness::new(2);
    let mut engine = openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default());
    let (program, preview) = (h.id(1), h.id(2));
    for id in [program, preview] {
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: id.to_string(),
                short_title: None,
                category: InputCategory::Red,
                source: InputSourceConfig::VideoFile {
                    path: "clip.mp4".into(),
                },
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
    }
    let mix = MixId::Main;
    engine
        .apply(CoreCommand::SetPreview {
            mix,
            input: preview,
        })
        .unwrap();
    *h.backend.snapshot.lock().unwrap() = engine.snapshot();
    h.idle();

    let mut apply = |h: &Harness, expected: f32| {
        let commands = h.take();
        assert!(matches!(
            commands.last(),
            Some(CoreCommand::SetTBar { position, .. }) if (*position - expected).abs() < 0.001
        ));
        for command in commands {
            engine.apply(command).unwrap();
        }
        let state = engine.state().mix(mix);
        assert_eq!(
            (state.program, state.preview),
            (Some(program), Some(preview))
        );
        assert!((state.tbar.position - expected).abs() < 0.001);
        *h.backend.snapshot.lock().unwrap() = engine.snapshot();
    };

    h.tbar_drag(0.0, &[0.5, 0.74]);
    apply(&h, 0.74);
    h.idle();
    let top = h.tbar_top();
    let at = |raw| top + vec2(0.0, raw * 111.0);
    h.pointer(at(0.74), true);
    for raw in [0.55, 0.30] {
        h.frame(vec![Event::PointerMoved(at(raw))]);
        apply(&h, raw);
    }
    h.pointer(at(0.30), false);
    apply(&h, 0.30);

    h.click(at(0.02));
    apply(&h, 0.0);
    let snapshot = h.backend.snapshot.lock().unwrap();
    assert_eq!(snapshot.mix(mix).tbar, TBarState::default());
    assert!(snapshot.mix(mix).active_transition.is_none());
}

#[test]
fn ui_07_card_drag_reorder() {
    let mut h = Harness::new(3);
    let first = h.text_pos("#1 PGM Camera 1");
    let third = h.text_pos("#3  Camera 3");
    h.frame(vec![Event::PointerMoved(first)]);
    h.pointer(first, true);
    h.frame(vec![Event::PointerMoved(first + vec2(22.0, 0.0))]);
    h.frame(vec![Event::PointerMoved(third)]);
    h.pointer(third, false);
    assert_eq!(
        h.take(),
        [CoreCommand::ReorderInput {
            id: h.id(1),
            new_slot: SlotNumber::new(3).unwrap()
        }]
    );
}

#[test]
fn ui_08_categories_and_search() {
    let mut h = Harness::new(5);
    let visible = |h: &Harness| {
        h.texts()
            .iter()
            .filter(|(text, _)| text.starts_with('#') && text.contains(" Camera"))
            .count()
    };
    assert_eq!(visible(&h), 5);
    h.click_text("Red");
    assert_eq!(visible(&h), 3);
    h.click_text("Search inputs");
    h.frame(vec![Event::Text("CAMERA 2".into())]);
    assert_eq!(visible(&h), 1);
    h.key(Key::Escape, Modifiers::NONE);
    h.click_text("All");
    assert_eq!(visible(&h), 5);
    assert_eq!(h.app.state.active_category, None::<InputCategory>);
}

#[test]
fn ui_09_fader_and_routing() {
    let mut h = Harness::new(1);
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        Arc::make_mut(&mut snapshot.inputs[0])
            .audio
            .buses
            .insert(AudioBusId::BusA.routing_flag());
    }
    h.app.state.show_unused_buses = false;
    h.idle();
    let fader = h
        .shapes()
        .into_iter()
        .filter_map(|shape| match shape {
            Shape::Rect(rect)
                if rect.fill == BORDER_FOCUS && (rect.rect.width() - 24.0).abs() < 0.1 =>
            {
                Some(rect.rect.center())
            }
            _ => None,
        })
        .nth(1)
        .expect("Bus A fader");
    h.click(fader);
    h.click(fader);
    h.click_text(">M");
    let mute = h
        .texts()
        .into_iter()
        .find(|(label, point)| label == "M" && point.x < 600.0)
        .expect("input mute button")
        .1;
    h.click(mute);
    let route = h
        .texts()
        .into_iter()
        .find(|(label, point)| label == "B" && point.x > 1200.0)
        .unwrap_or_else(|| panic!("Missing Bus B routing pill: {:?}", h.texts()))
        .1;
    h.click(route);
    let commands = h.take();
    assert!(commands.contains(&CoreCommand::SetBusVolume {
        bus: AudioBusId::BusA,
        volume: 100.0
    }));
    assert!(commands.contains(&CoreCommand::ToggleInputMute { id: h.id(1) }));
    assert!(commands.contains(&CoreCommand::ToggleInputAudioBus {
        id: h.id(1),
        bus: AudioBusId::BusB
    }));
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        CoreCommand::SetBusSendToMaster {
            bus: AudioBusId::BusA,
            ..
        }
    )));
}

#[test]
fn ui_10_clip_and_telemetry() {
    let mut h = Harness::new(1);
    {
        let mut meters = h.backend.meters.lock().unwrap();
        meters.buses[0].clip = true;
        meters.master_loudness.short_term_lufs = -14.2;
    }
    h.backend.telemetry.lock().unwrap().dropped_encoder = 3;
    h.idle();
    h.backend.meters.lock().unwrap().buses[0].clip = false;
    h.idle();
    h.text_pos("-14.2 LUFS");
    h.text_pos("DROP 3");
    h.click_text("CLIP");
    assert!(matches!(
        h.backend.audio.lock().unwrap().as_slice(),
        [AudioCommand::ClearClip {
            target: Some(AudioTarget::Bus(AudioBusId::Master))
        }]
    ));
    assert!(
        !h.app
            .state
            .local_clip_latched
            .contains_key(&AudioTarget::Bus(AudioBusId::Master))
    );
}

#[test]
fn ui_11_add_network_stream() {
    let mut h = Harness::new(0);
    h.click_text("+ Add Input");
    h.idle();
    h.click_text("Network / Plugin");
    h.idle();
    let url_field = h.text_pos("URL and port") + vec2(98.0, 0.0);
    h.click(url_field);
    h.frame(vec![Event::Text(
        "srt://localhost:9000?mode=caller".to_owned(),
    )]);
    let latency = h.text_pos("120");
    h.frame(vec![Event::PointerMoved(latency)]);
    h.pointer(latency, true);
    let adjusted = latency + vec2(45.0, 0.0);
    h.frame(vec![Event::PointerMoved(adjusted)]);
    h.pointer(adjusted, false);
    let submit = h
        .texts()
        .into_iter()
        .find_map(|(text, pos)| (text == "Add Input" && pos.y > url_field.y).then_some(pos))
        .unwrap_or_else(|| panic!("Missing add input form submit button: {:?}", h.texts()));
    h.click(submit);
    let commands = h.take();
    assert!(
        matches!(commands.as_slice(), [CoreCommand::AddInput { source: InputSourceConfig::NetworkStream { protocol: StreamProtocol::Srt, url, latency_ms }, .. }] if url == "srt://localhost:9000?mode=caller" && *latency_ms > 120),
        "{commands:?}"
    );
    assert!(h.app.state.open_modal.is_none());
}

const CALL_URL: &str = "https://call.example.test";
const GUEST_LINK: &str = "https://call.example.test/join/synthetic-invite";

fn call_harness() -> (Harness, InputId) {
    let mut h = Harness::new(0);
    let id = InputId::new();
    let mut engine = StudioEngine::new(ProductionSettings::default());
    engine
        .apply(CoreCommand::AddInput {
            id: Some(id),
            title: "Guest 1".into(),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::Call(CallSourceConfig {
                server_url: CALL_URL.into(),
                room_id: String::new(),
                slot_id: String::new(),
                label: "Guest 1".into(),
                return_video: OutputRoutingSource::Program,
                return_audio: CallReturnAudio::default(),
                return_video_preset: CallVideoPreset::default(),
                relay_only: false,
            }),
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
    *h.backend.snapshot.lock().unwrap() = engine.snapshot();
    h.idle();
    (h, id)
}

fn connected_call() -> CallRuntimeStatus {
    CallRuntimeStatus {
        state: CallConnectionState::Connected,
        join_url: Some(GUEST_LINK.into()),
        guest_display_name: Some("Remote guest".into()),
        guest_audio_muted: true,
        guest_video_muted: true,
        rtt_ms: Some(28.0),
        rx_bitrate_kbps: Some(1800),
        ..CallRuntimeStatus::default()
    }
}

#[test]
fn capture_pickers_submit_selected_window_handle_and_camera_mode() {
    let mut h = Harness::new(1);
    let screens = ScreenSources {
        windows: vec![openmix_video::WindowCaptureDescriptor {
            title: "Test window".into(),
            handle: 91,
            app_name: "test".into(),
            backend: "mock",
        }],
        ..Default::default()
    };
    *h.backend.screens.lock().unwrap() = Arc::new(screens);
    h.backend.devices.lock().unwrap().push(CaptureDeviceOption {
        id: "cam".into(),
        label: "Test camera".into(),
        audio: false,
        formats: vec![openmix_video::CaptureFormatDescriptor {
            width: 1280,
            height: 720,
            fps: openmix_core::FrameRate::new(60, 1),
            wire_encoding: "NV12".into(),
        }],
    });

    for label in [
        "+ Add Input",
        "Screen / Window",
        "Capture window",
        "Select window",
        "Test window",
    ] {
        h.click_text(label);
        h.idle();
    }
    let submit = h
        .texts()
        .into_iter()
        .rev()
        .find(|(s, _)| s == "Add Input")
        .unwrap()
        .1;
    h.click(submit);
    assert!(h.take().iter().any(|cmd| matches!(cmd,CoreCommand::AddInput {
        source:InputSourceConfig::ScreenCapture{target:openmix_core::ScreenCaptureTarget::Window{title_hint,handle_hint:Some(91)},..},..
    } if title_hint=="Test window")));
    h.idle();
    for label in [
        "+ Add Input",
        "Capture Device",
        "Select device",
        "Test camera",
        "Auto",
        "1280 x 720 @ 60/1 fps (NV12)",
    ] {
        h.click_text(label);
        h.idle();
    }
    let submit = h
        .texts()
        .into_iter()
        .rev()
        .find(|(s, _)| s == "Add Input")
        .unwrap()
        .1;
    h.click(submit);
    assert!(h.take().iter().any(|cmd|matches!(cmd,CoreCommand::AddInput {
        source:InputSourceConfig::CaptureDevice {width:Some(1280),height:Some(720),pixel_format:Some(enc),fps:Some(rate),..},..
    } if enc=="NV12" && *rate==openmix_core::FrameRate::new(60,1))));
    Arc::make_mut(&mut h.backend.snapshot.lock().unwrap().inputs[0]).health =
        openmix_core::SourceHealth::Disconnected;
    h.idle();
    h.text_pos("RECONNECTING");
}

#[test]
fn add_call_validates_it_and_queues_runtime_credentials_first() {
    let key = "synthetic-host-key-fixture";
    let mut h = Harness::new(0);
    h.click_text("+ Add Input");
    h.idle();
    h.click_text("OpenMix Call");
    h.idle();
    let submit = h
        .texts()
        .into_iter()
        .rev()
        .find_map(|(text, pos)| (text == "Add Input").then_some(pos))
        .unwrap();
    h.app.call_server_draft.server_url = "ftp://call.example.test".into();
    h.app.call_server_draft.host_api_key = key.into();
    h.idle();
    h.click(submit);
    assert_eq!(h.take(), []);
    assert!(h.backend.video_commands.lock().unwrap().is_empty());
    assert!(h.texts().iter().all(|(text, _)| !text.contains(key)));
    assert!(!format!("{:?}", h.app).contains(key));

    h.app.call_server_draft.server_url = format!("{CALL_URL}/");
    h.click_text("Guest 1");
    h.key(Key::A, Modifiers::COMMAND);
    h.frame(vec![Event::Text("x".repeat(65))]);
    h.click(submit);
    assert_eq!(h.take(), []);
    h.click(h.text_pos("Guest Label") + vec2(65.0, 0.0));
    h.key(Key::A, Modifiers::COMMAND);
    h.frame(vec![Event::Text("Interview guest".into())]);
    h.click(submit);

    assert!(matches!(
        h.backend.video_commands.lock().unwrap().as_slice(),
        [(0, VideoCommand::UpdateCallServerConfig { config })]
            if config.server_url == CALL_URL && config.host_api_key == key
    ));
    assert!(matches!(
        h.take().as_slice(),
        [CoreCommand::AddInput { source: InputSourceConfig::Call(config), title, .. }]
            if title == "Interview guest" && config.label == *title && config.server_url == CALL_URL
    ));
    h.app.open_add();
    assert_eq!(h.app.call_server_draft.server_url, CALL_URL);
    assert_eq!(h.app.call_server_draft.host_api_key, key);
}

#[test]
fn call_card_draws_all_states_and_copies_a_guest_link() {
    let (mut h, id) = call_harness();
    h.click_text("Copy Link");
    assert!(
        !h.output
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(command, egui::OutputCommand::CopyText(_)))
    );
    for (state, label, color) in [
        (
            CallConnectionState::Idle,
            "IDLE",
            crate::palette::TEXT_MUTED,
        ),
        (
            CallConnectionState::ConnectingSignaling,
            "SIGNALLING",
            crate::palette::BORDER_FOCUS,
        ),
        (
            CallConnectionState::WaitingForGuest,
            "WAITING",
            crate::palette::BORDER_FOCUS,
        ),
        (
            CallConnectionState::Negotiating,
            "NEGOTIATING",
            crate::palette::STATUS_WARN,
        ),
        (
            CallConnectionState::Reconnecting { attempt: 2 },
            "RECONNECT",
            crate::palette::STATUS_WARN,
        ),
        (
            CallConnectionState::Error("fixture".into()),
            "ERROR",
            crate::palette::TALLY_PROGRAM,
        ),
        (
            CallConnectionState::Connected,
            "LIVE",
            crate::palette::METER_GREEN,
        ),
    ] {
        let mut status = connected_call();
        status.state = state;
        h.backend.snapshot.lock().unwrap().calls.insert(id, status);
        h.idle();
        h.text_pos(label);
        assert!(h.shapes().iter().any(|shape| matches!(
            shape, Shape::Circle(dot) if dot.radius.to_bits() == 3.0_f32.to_bits() && dot.fill == color
        )));
    }
    for label in ["Remote guest", "RTT 28ms | 1.8 Mbps", "MIC OFF", "CAM OFF"] {
        h.text_pos(label);
    }
    h.click_text("Copy Link");
    assert!(
        h.output
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(
                command, egui::OutputCommand::CopyText(url) if url == GUEST_LINK
            ))
    );
    h.idle();
    h.text_pos("Copied!");
    h.time += 2.1;
    h.idle();
    h.text_pos("Copy Link");
}

#[test]
fn call_manager_dispatches_guest_and_return_controls() {
    let (mut h, id) = call_harness();
    h.backend
        .snapshot
        .lock()
        .unwrap()
        .calls
        .insert(id, connected_call());
    h.idle();
    h.click_text("Call");
    h.idle();
    assert_eq!(
        h.app.state.open_modal,
        Some(ActiveModal::CallManager { input_id: id })
    );
    h.click_text("Rotate Link");
    h.click_text("Kick Guest");
    h.app.call_cue = "  ".into();
    h.click_text("Send Cue");
    h.app.call_cue = "x".repeat(241);
    h.click_text("Send Cue");
    h.app.call_cue = "Ready in ten seconds".into();
    h.click_text("Send Cue");
    h.app.call_server_draft.host_api_key = "synthetic-host-key-fixture".into();
    h.idle();
    h.click_text("Update Call Server");
    assert!(
        matches!(h.backend.video_commands.lock().unwrap().as_slice(), [
        (_, VideoCommand::RotateCallInvite { id: rotate }),
        (_, VideoCommand::KickCallGuest { id: kick }),
        (_, VideoCommand::SendCallCue { id: cue, text }),
        (_, VideoCommand::UpdateCallServerConfig { config })
    ] if *rotate == id && *kick == id && *cue == id && text == "Ready in ten seconds"
        && config.server_url == CALL_URL && !config.host_api_key.is_empty())
    );

    for (selected, next) in [
        ("Program", "Mix 2"),
        ("Mix-Minus (Master)", "Bus (A)"),
        ("720p @ 30", "360p @ 30"),
    ] {
        let option = h
            .texts()
            .into_iter()
            .filter_map(|(text, pos)| (text == selected).then_some(pos))
            .max_by(|a, b| a.y.total_cmp(&b.y))
            .unwrap();
        h.click(option);
        h.idle();
        if next == "Bus (A)" {
            let menu = h.text_pos("Mix-Minus (Bus G)");
            h.frame(vec![Event::PointerMoved(menu)]);
            h.frame(vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, -145.0),
                modifiers: Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            }]);
            for _ in 0..8 {
                h.idle();
            }
        }
        h.click_text(next);
        h.idle();
    }
    h.click_text("Force TURN Relay (Hide Studio IP)");
    assert_eq!(
        h.take(),
        [
            CoreCommand::SetCallReturnVideo {
                id,
                source: OutputRoutingSource::Mix(MixId::Mix2)
            },
            CoreCommand::SetCallReturnAudio {
                id,
                audio: CallReturnAudio::Bus {
                    bus: AudioBusId::BusA
                }
            },
            CoreCommand::SetCallVideoPreset {
                id,
                preset: CallVideoPreset::Low360p30
            },
            CoreCommand::SetCallRelayOnly {
                id,
                relay_only: true
            },
        ]
    );
}

#[test]
fn ui_12_live_keying_edit() {
    let mut h = Harness::new(2);
    let id = h.id(2);
    h.app.settings(id, InputSettingsTab::General);
    h.idle();
    h.click_text("Keying");
    h.idle();
    h.click_text("Enable Chroma Key");
    let similarity = h.text_pos("Similarity");
    h.click(similarity - vec2(100.0, 0.0));
    h.click_text("Reset");
    let commands = h.take();
    assert!(
        matches!(commands.first(), Some(CoreCommand::SetInputChromaKey { id: input, config }) if *input == id && config.enabled)
    );
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        CoreCommand::SetInputChromaKey { id: input, config }
            if *input == id && (config.similarity - openmix_core::ChromaKeyConfig::default().similarity).abs() > f32::EPSILON
    )), "{commands:?}");
    assert!(commands.iter().any(|cmd| matches!(cmd, CoreCommand::SetInputChromaKey { id: input, config } if *input == id && *config == openmix_core::ChromaKeyConfig::default())));
}

#[test]
fn ui_13_multiview_layout() {
    let mut h = Harness::new(3);
    let (parent, source_a, source_b) = (h.id(1), h.id(2), h.id(3));
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        let input = Arc::make_mut(&mut snapshot.inputs[0]);
        for (index, source) in [source_a, source_b].into_iter().enumerate() {
            input.layers.slots[index] = Some(LayerConfig {
                visible: false,
                ..LayerConfig::new(source)
            });
        }
    }
    h.app.settings(parent, InputSettingsTab::Layers);
    h.idle();
    for number in 1..=10 {
        h.text_pos(&format!("Layer {number}"));
    }
    for slot in [LayerSlot::L1, LayerSlot::L2] {
        let label = format!("Layer {}", slot.index() + 1);
        h.click_text(&label);
        h.idle();
        h.click_text("Visible");
        assert_eq!(
            h.take(),
            [CoreCommand::SetLayerVisibility {
                parent,
                layer_slot: slot,
                visible: true,
            }]
        );
        h.click_text(&label);
        h.idle();
    }
    h.click_text("Side-by-Side");
    let commands = h.take();
    assert_eq!(commands.len(), 2);
    for (command, slot, x) in commands
        .into_iter()
        .zip([(LayerSlot::L1, -0.5), (LayerSlot::L2, 0.5)])
        .map(|(cmd, (slot, x))| (cmd, slot, x))
    {
        assert!(
            matches!(command, CoreCommand::SetLayer { parent: input, layer_slot, layer: Some(layer) } if input == parent && layer_slot == slot && (layer.transform.pan_x - x).abs() < f32::EPSILON)
        );
    }
}

#[test]
fn ui_14_dirty_guard_cancel() {
    let mut h = Harness::new(1);
    h.backend.snapshot.lock().unwrap().preset_dirty = true;
    h.click_text("New");
    h.idle();
    assert_eq!(
        h.app.state.open_modal,
        Some(ActiveModal::ConfirmDirtyPreset)
    );
    h.click_text("Cancel");
    assert_eq!(h.take(), []);
    assert!(h.app.state.pending_preset_action.is_none());
}

#[test]
fn ui_15_texture_lifecycle() {
    let h = Harness::new(1);
    let mut cache = SurfaceCache::default();
    let mut registry = MockTextureRegistry::default();
    let a = SurfaceInfo {
        target: SurfaceTarget::InputThumbnail(h.id(1)),
        generation: 1,
        width: 160,
        height: 90,
    };
    let b = SurfaceInfo { generation: 2, ..a };
    let resized = SurfaceInfo {
        width: 320,
        height: 180,
        ..b
    };
    cache.sync_mock(&[a], &mut registry);
    let id = cache.get(a.target).unwrap().texture_id;
    cache.sync_mock(&[a], &mut registry);
    cache.sync_mock(&[b], &mut registry);
    cache.sync_mock(&[resized], &mut registry);
    cache.sync_mock(&[], &mut registry);
    assert!(cache.get(a.target).is_none());
    assert_eq!(
        registry.operations,
        [
            TextureOperation::Register(a),
            TextureOperation::Update(id, b),
            TextureOperation::Update(id, resized),
            TextureOperation::Free(id)
        ]
    );
}

#[test]
fn ui_16_select_mix() {
    let mut h = Harness::new(4);
    h.click_text("M2");
    h.text_pos("MIX 2");
    h.click_text("#4  Camera 4");
    h.key(Key::Space, Modifiers::NONE);
    assert_eq!(
        h.take(),
        [
            CoreCommand::SetPreview {
                mix: MixId::Mix2,
                input: h.id(4)
            },
            CoreCommand::Cut { mix: MixId::Mix2 }
        ]
    );
}

#[test]
fn ui_17_shortcut_override() {
    let mut h = Harness::new(0);
    h.backend.consume_keys.store(true, Ordering::Relaxed);
    h.key(Key::Space, Modifiers::NONE);
    assert_eq!(h.take(), []);
    assert_eq!(h.backend.keys.lock().unwrap()[0].key, "Space");
}

#[test]
fn preview_pfl_toggles_headphone_solo() {
    let mut h = Harness::new(2);
    let id = h.id(2);
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        snapshot.mixes[0].preview = Some(id);
        let audio = &mut Arc::make_mut(&mut snapshot.inputs[1]).audio;
        audio.solo_pfl = true;
        audio.solo = false;
    }
    h.idle();
    h.click_text("PFL");
    assert_eq!(
        h.take(),
        [
            CoreCommand::SetInputSoloPfl { id, pfl: true },
            CoreCommand::SetInputSolo { id, solo: true },
        ]
    );
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        let audio = &mut Arc::make_mut(&mut snapshot.inputs[1]).audio;
        audio.solo_pfl = true;
        audio.solo = true;
    }
    h.idle();
    h.click_text("PFL");
    assert_eq!(h.take(), [CoreCommand::SetInputSolo { id, solo: false }]);
}

#[test]
fn live_session_consent_defaults_to_cancel_and_expires_on_change() {
    for action in [
        PendingPresetAction::NewPreset,
        PendingPresetAction::CloseApp,
        PendingPresetAction::Restore,
    ] {
        let mut h = Harness::new(0);
        h.backend.snapshot.lock().unwrap().outputs.recording.active = true;
        h.app.guard_preset(&h.backend.snapshot(), action);
        h.idle();
        assert_eq!(h.app.state.open_modal, Some(ActiveModal::ConfirmInterrupt));
        h.key(Key::Escape, Modifiers::NONE);
        assert!(h.backend.sessions.lock().unwrap().is_empty());
        h.app.guard_preset(&h.backend.snapshot(), action);
        h.idle();
        h.backend
            .snapshot
            .lock()
            .unwrap()
            .outputs
            .iso_recorder
            .active = true;
        h.idle();
        h.click_text("Stop outputs and continue");
        assert!(h.backend.sessions.lock().unwrap().is_empty());
        h.click_text("Cancel");
        h.app.guard_preset(&h.backend.snapshot(), action);
        h.idle();
        h.click_text("Stop outputs and continue");
        h.idle();
        assert_eq!(h.backend.sessions.lock().unwrap().len(), 1);
    }
}

#[test]
fn picker_and_save_completion_recheck_output_activity() {
    let mut h = Harness::new(0);
    h.app
        .guard_preset(&h.backend.snapshot(), PendingPresetAction::OpenPreset);
    let picker = h.backend.file_requests.lock().unwrap().pop().unwrap();
    h.backend
        .snapshot
        .lock()
        .unwrap()
        .outputs
        .fullscreen
        .output_2_active = true;
    h.backend
        .file_results
        .lock()
        .unwrap()
        .push(FileDialogResult {
            request_id: picker.request_id,
            kind: picker.kind,
            path: Some("replacement.json".into()),
        });
    h.idle();
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::ConfirmInterrupt));
    h.click_text("Cancel");
    assert!(h.backend.sessions.lock().unwrap().is_empty());
    h.backend.snapshot.lock().unwrap().preset_dirty = true;
    let path = PathBuf::from("current.json");
    h.app.state.active_preset_path = Some(path.clone());
    h.app
        .guard_preset(&h.backend.snapshot(), PendingPresetAction::CloseApp);
    h.idle();
    h.click_text("Save");
    h.backend.snapshot.lock().unwrap().preset_dirty = false;
    h.backend
        .notices
        .lock()
        .unwrap()
        .push(UiNotice::PresetSaved { path });
    h.idle();
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::ConfirmInterrupt));
    assert!(h.backend.sessions.lock().unwrap().is_empty());
}

#[test]
fn failed_or_cancelled_save_aborts_the_destructive_action() {
    for cancel in [false, true] {
        let mut h = Harness::new(0);
        h.backend.snapshot.lock().unwrap().preset_dirty = true;
        h.backend.snapshot.lock().unwrap().outputs.recording.active = true;
        h.app
            .guard_preset(&h.backend.snapshot(), PendingPresetAction::NewPreset);
        h.idle();
        h.click_text("Save");
        let picker = h.backend.file_requests.lock().unwrap().pop().unwrap();
        h.backend
            .file_results
            .lock()
            .unwrap()
            .push(FileDialogResult {
                request_id: picker.request_id,
                kind: picker.kind,
                path: (!cancel).then(|| PathBuf::from("save.json")),
            });
        h.idle();
        if !cancel {
            h.backend
                .notices
                .lock()
                .unwrap()
                .push(UiNotice::SessionFailed("failed".into()));
            h.idle();
        }
        assert!(h.app.state.pending_preset_action.is_none());
        assert!(h.app.state.open_modal.is_none());
        assert!(h.backend.sessions.lock().unwrap().is_empty());
    }
}

#[test]
fn normalized_save_as_completes_pending_preset_actions() {
    for action in [
        PendingPresetAction::NewPreset,
        PendingPresetAction::OpenPreset,
        PendingPresetAction::CloseApp,
    ] {
        let mut h = Harness::new(0);
        h.backend.snapshot.lock().unwrap().preset_dirty = true;
        h.app.guard_preset(&h.backend.snapshot(), action);
        h.idle();
        h.click_text("Save");
        let request = h.backend.file_requests.lock().unwrap().pop().unwrap();
        assert_eq!(request.kind, FileDialogKind::SavePresetAs);
        let requested = PathBuf::from("my-preset");
        h.backend
            .file_results
            .lock()
            .unwrap()
            .push(FileDialogResult {
                request_id: request.request_id,
                kind: request.kind,
                path: Some(requested.clone()),
            });
        h.idle();
        assert_eq!(*h.backend.saves.lock().unwrap(), [requested]);
        assert_eq!(h.app.state.pending_preset_action, Some(action));

        let normalized = PathBuf::from("my-preset.json");
        h.backend.snapshot.lock().unwrap().preset_dirty = false;
        h.backend
            .notices
            .lock()
            .unwrap()
            .push(UiNotice::PresetSaved {
                path: normalized.clone(),
            });
        h.frame(Vec::new());
        assert_eq!(h.app.state.pending_preset_action, None, "{action:?}");
        h.frame(Vec::new()); // Writer completion is acknowledged separately.
        let requests = std::mem::take(&mut *h.backend.file_requests.lock().unwrap());
        match action {
            PendingPresetAction::NewPreset => {
                assert_eq!(h.take(), [CoreCommand::ResetStudio]);
                assert_eq!(h.app.state.active_preset_path, None);
            }
            PendingPresetAction::Restore => unreachable!(),
            PendingPresetAction::OpenPreset => {
                assert!(
                    matches!(requests.as_slice(), [request] if request.kind == FileDialogKind::OpenPreset)
                );
                assert_eq!(h.app.state.active_preset_path, Some(normalized));
            }
            PendingPresetAction::CloseApp => {
                assert!(
                    h.output.viewport_output[&egui::ViewportId::ROOT]
                        .commands
                        .contains(&egui::ViewportCommand::Close)
                );
                assert_eq!(h.app.state.active_preset_path, Some(normalized));
            }
        }
        h.app.save(true);
        if action == PendingPresetAction::CloseApp {
            // Acknowledged exit closes admission, including new file pickers.
            assert!(h.backend.file_requests.lock().unwrap().is_empty());
            continue;
        }
        let next_request = h.backend.file_requests.lock().unwrap().pop().unwrap();
        assert_eq!(next_request.kind, FileDialogKind::SavePresetAs);
    }
}

#[test]
fn mixer_input_afv_fits_and_is_clickable_at_small_resolutions() {
    for size in [vec2(1280.0, 720.0), vec2(1024.0, 640.0)] {
        let mut h = Harness::new(1);
        h.app.state.show_unused_buses = false;
        Arc::make_mut(&mut h.backend.snapshot.lock().unwrap().inputs[0])
            .audio
            .auto_mix = true;
        h.size = size;
        h.idle();
        if h.app.breakpoint == Breakpoint::Compact {
            h.click_text("<");
            h.idle();
        }

        let afv = h.text_pos("AFV");
        let selection_fill = h.ctx.style_of(egui::Theme::Dark).visuals.selection.bg_fill;
        let button = h
            .output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Rect(rect) if rect.fill == selection_fill && rect.rect.contains(afv) => {
                    Some((rect.rect, clipped.clip_rect))
                }
                _ => None,
            });
        let (rect, viewport) = button.expect("selected AFV button");
        assert!(
            viewport.contains_rect(rect),
            "{size:?}: AFV {rect:?} outside {viewport:?}"
        );
        h.click(afv);
        assert_eq!(
            h.take(),
            [CoreCommand::SetInputAutoMix {
                id: h.id(1),
                enabled: false
            }]
        );
    }
}

#[test]
fn vertical_controls_dispatch_configuration_and_reset_framing() {
    let mut h = Harness::new(1);
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(OutputSettingsTab::DualCanvas));
    h.idle();
    h.click_text("720×1280");
    assert!(
        matches!(&h.take()[..],[CoreCommand::SetDualCanvasConfig{config}] if (config.width,config.height)==(720,1280))
    );
    h.key(Key::Escape, Modifiers::NONE);
    let id = h.id(1);
    h.app.settings(id, InputSettingsTab::Vertical);
    h.idle();
    h.click_text("Reset");
    assert_eq!(
        h.take(),
        [CoreCommand::ClearDualCanvasInputFraming { input: id }]
    );
}

#[test]
fn disabled_second_recording_preserves_its_saved_route() {
    let mut h = Harness::new(0);
    let second = openmix_video::RecordingConfig {
        video_source: openmix_core::OutputRoutingSource::VerticalProgram,
        ..Default::default()
    };
    h.backend.output_config.lock().unwrap().dual_recording = Some(second.clone());
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(OutputSettingsTab::Recording));
    h.idle();
    assert_eq!(
        h.app.output.as_ref().unwrap().dual_recording.as_ref(),
        Some(&second)
    );
    h.click_text("Apply Output Settings");
    assert!(
        !h.take()
            .iter()
            .any(|cmd| matches!(cmd, CoreCommand::SetDualRecordingEnabled { .. }))
    );
}

#[test]
fn output_settings_reload_after_close_and_preset_changes() {
    let mut h = Harness::new(0);
    let modal = Some(ActiveModal::OutputSettings(OutputSettingsTab::Recording));
    h.app.state.open_modal = modal;
    h.idle();
    h.app.output.as_mut().unwrap().recording.directory = PathBuf::from("local-draft");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.output.is_none());

    h.app.state.open_modal = modal;
    for (index, kind) in [
        StudioEventKind::PresetLoaded {
            name: "Other".into(),
        },
        StudioEventKind::StudioReset,
    ]
    .into_iter()
    .enumerate()
    {
        h.idle();
        let directory = PathBuf::from(format!("backend-{index}"));
        h.backend.output_config.lock().unwrap().recording.directory = directory.clone();
        h.backend.events.lock().unwrap().push(StudioEvent {
            revision: u64::try_from(index).unwrap() + 1,
            timestamp_us: 0,
            kind,
        });
        h.idle();
        assert_eq!(
            h.app.output.as_ref().unwrap().recording.directory,
            directory
        );
    }
    h.click_text("Apply Output Settings");
    assert!(h.app.state.open_modal.is_none());
    assert!(h.app.output.is_none());
}

#[test]
fn invalid_meter_values_render_as_silence() {
    let mut h = Harness::new(0);
    {
        let mut meters = h.backend.meters.lock().unwrap();
        let master = &mut meters.buses[AudioBusId::Master.index()];
        master.rms_left = -0.5;
        master.rms_right = f32::NAN;
        master.peak_left = f32::INFINITY;
        master.peak_right = f32::NAN;
    }
    h.idle();
    h.text_pos("M -inf dBFS");
    assert!(
        !h.shapes()
            .iter()
            .any(|shape| matches!(shape, Shape::Rect(rect) if rect.fill == METER_RED))
    );
}

#[test]
fn output_settings_skip_invalid_stream_channels() {
    let mut h = Harness::new(0);
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        snapshot.outputs.streaming.channels[0].channel = 0;
        snapshot.outputs.streaming.channels[2].channel = u8::MAX;
    }
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(OutputSettingsTab::Streaming));
    h.idle();
    let streams: Vec<_> = h
        .texts()
        .into_iter()
        .filter(|(label, _)| label.starts_with("Stream "))
        .collect();
    assert!(matches!(streams.as_slice(), [(label, _)] if label.starts_with("Stream 2 ")));
}

impl Harness {
    fn press_control(&mut self, name: &str) {
        self.click_text(name);
        self.idle();
    }

    fn replace_text(&mut self, label: &str, value: &str) {
        self.click_text(label);
        self.key(Key::A, Modifiers::COMMAND);
        self.frame(vec![Event::Text(value.into())]);
        self.idle();
    }

    fn choose_file(&mut self, kind: FileDialogKind, path: PathBuf) {
        self.press_control("Browse");
        let request = self.backend.file_requests.lock().unwrap().pop().unwrap();
        assert_eq!(request.kind, kind);
        self.backend
            .file_results
            .lock()
            .unwrap()
            .push(FileDialogResult {
                request_id: request.request_id,
                kind,
                path: Some(path),
            });
        self.idle();
    }

    fn open_title_card(&mut self) {
        // The program monitor can also display the input's default name, "Title".
        let control = self
            .texts()
            .into_iter()
            .rev()
            .find(|(s, _)| s == "Title")
            .unwrap()
            .1;
        self.click(control);
        self.idle();
    }

    fn submit_input(&mut self) {
        let submit = self
            .texts()
            .into_iter()
            .rev()
            .find(|(s, _)| s == "Add Input")
            .unwrap()
            .1;
        self.click(submit);
        self.idle();
    }

    fn apply_commands(&mut self, studio: &mut StudioEngine) -> Vec<CoreCommand> {
        let commands = self.take();
        for command in &commands {
            studio.apply(command.clone()).unwrap();
        }
        *self.backend.snapshot.lock().unwrap() = studio.snapshot();
        self.idle();
        commands
    }
}

#[test]
fn wave3_add_all_title_templates_and_initial_overrides() {
    use openmix_core::{TitleAnimationKind, title::BUILTIN_TITLE_TEMPLATE_CATALOG};
    let mut studio = StudioEngine::new(ProductionSettings::default());
    for (template, label) in BUILTIN_TITLE_TEMPLATE_CATALOG.iter().zip([
        "Lower Third Clean",
        "Lower Third Accent",
        "Scoreboard",
        "Breaking Ticker",
        "Corner Bug",
        "Full Slate",
    ]) {
        let mut h = Harness::new(0);
        h.press_control("+ Add Input");
        h.press_control("Title / Graphic");
        if label != "Lower Third Clean" {
            h.press_control("Lower Third Clean");
            h.press_control(label);
        }
        let schema = openmix_video::inspect_title_template(template.id).unwrap();
        for key in schema.text_fields.keys().chain(schema.color_fields.keys()) {
            h.text_pos(key);
        }
        if label == "Lower Third Clean" {
            h.replace_text("Alex Morgan", "Studio guest");
            h.press_control("Slide Left");
            h.press_control("Fade");
        }
        h.submit_input();
        let commands = h.apply_commands(&mut studio);
        assert!(
            !commands.is_empty(),
            "No add command for {label}, modal {:?}",
            h.app.state.open_modal
        );
        let CoreCommand::AddInput {
            id: Some(id),
            source: InputSourceConfig::Title { template_path },
            ..
        } = &commands[0]
        else {
            panic!("missing title add: {commands:?}");
        };
        assert_eq!(template_path, template.id);
        let input = studio.state().input_by_id(*id).unwrap();
        if label == "Lower Third Clean" {
            assert_eq!(input.dynamic_fields.text["headline"], "Studio guest");
            assert_eq!(
                input.title_config.animation.intro_kind,
                TitleAnimationKind::Fade
            );
        } else {
            assert_eq!(commands.len(), 1);
        }
    }
    assert_eq!(studio.state().inputs.len(), 6);
}

fn title_studio() -> (Harness, StudioEngine, InputId) {
    let mut studio = StudioEngine::new(ProductionSettings::default());
    let mut h = Harness::new(0);
    h.press_control("+ Add Input");
    h.press_control("Title / Graphic");
    h.submit_input();
    h.apply_commands(&mut studio);
    let id = h.id(1);
    h.open_title_card();
    assert_eq!(
        h.app.state.open_modal,
        Some(ActiveModal::TitleEditor { input_id: id })
    );
    (h, studio, id)
}

#[test]
fn wave3_title_editor_closes_when_input_is_removed() {
    let (mut h, mut studio, id) = title_studio();
    studio.apply(CoreCommand::RemoveInput { id }).unwrap();
    *h.backend.snapshot.lock().unwrap() = studio.snapshot();
    h.frame(Vec::new());
    assert_eq!(h.app.state.open_modal, None);
    assert!(h.app.title_editor.is_none());
}

#[test]
fn wave3_preview_margins_transport_fields_and_motion() {
    use openmix_core::{TitleAnimationKind, TitlePlaybackPhase as Phase};
    let (mut h, mut studio, id) = title_studio();
    h.text_pos("90% Action");
    h.text_pos("80% Title");
    let target = SurfaceTarget::Input(id);
    h.app.surfaces.sync_mock(
        &[SurfaceInfo {
            target,
            generation: 1,
            width: 1280,
            height: 720,
        }],
        &mut h.textures,
    );
    let texture = h.app.surfaces.get(target).unwrap().texture_id;
    h.time += 0.016;
    h.registered_frame(RawInput {
        time: Some(h.time),
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..RawInput::default()
    });
    assert!(
        h.shapes()
            .iter()
            .any(|shape| matches!(shape, Shape::Mesh(mesh) if mesh.texture_id == texture))
    );
    h.press_control("Safe Margins");
    assert!(
        h.texts()
            .iter()
            .all(|(s, _)| !matches!(s.as_str(), "90% Action" | "80% Title"))
    );
    h.press_control("Safe Margins");
    h.text_pos("80% Title");
    for (label, phase) in [
        ("Play Intro", Phase::Intro),
        ("Play Outro", Phase::Outro),
        ("Hide", Phase::Hidden),
        ("Hold", Phase::Hold),
    ] {
        h.press_control(label);
        assert_eq!(
            h.apply_commands(&mut studio),
            [CoreCommand::TriggerTitleAnimation { id, phase }]
        );
    }
    for (label, paused) in [("Pause", true), ("Resume", false)] {
        h.press_control(label);
        assert_eq!(
            h.apply_commands(&mut studio),
            [CoreCommand::SetTitleRenderPaused { id, paused }]
        );
        if paused {
            h.text_pos("PAUSED");
        }
    }
    h.replace_text("Alex Morgan", "Live");
    h.frame(vec![Event::Text(" now".into())]);
    h.apply_commands(&mut studio);
    h.press_control("Visible");
    h.apply_commands(&mut studio);
    let fields = &studio.state().input_by_id(id).unwrap().dynamic_fields;
    assert_eq!(fields.text["headline"], "Live now");
    assert!(fields.hidden_fields.contains("headline"));
    h.press_control("Typography & Motion");
    h.replace_text("Custom font", "Studio Sans");
    h.apply_commands(&mut studio);
    h.press_control("Slide Left");
    h.press_control("Wipe Left");
    h.apply_commands(&mut studio);
    h.press_control("Auto-animate on air");
    h.apply_commands(&mut studio);
    let config = &studio.state().input_by_id(id).unwrap().title_config;
    assert_eq!(config.typography.font_family, "Studio Sans");
    assert_eq!(config.animation.intro_kind, TitleAnimationKind::WipeLeft);
    assert!(!config.animation.auto_animate_on_air);
    h.press_control("Fields & Data");
    h.text_pos("Live now");
}

#[test]
fn wave3_data_sources_and_binding_round_trip() {
    use openmix_core::{DataSourceHealth, DataSourceKind};
    let (mut h, mut studio, id) = title_studio();
    h.press_control("Manage Data Sources...");
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::DataSources));
    h.replace_text("Source name", "Scores");
    h.press_control("JSON File");
    h.press_control("CSV File");
    h.choose_file(FileDialogKind::SelectDataSourceFile, "match.tsv".into());
    h.press_control("Add Source");
    h.apply_commands(&mut studio);
    let source = &studio.state().data_sources[0];
    let source_id = source.id;
    assert!(
        matches!(&source.kind, DataSourceKind::CsvFile {path, delimiter:'\t', has_header:true, ..} if path == "match.tsv")
    );
    studio
        .apply(CoreCommand::ReportDataSourceStatus {
            id: source_id,
            health: DataSourceHealth::Active,
            row_count: 3,
            last_updated_ms: Some(12),
            preview_fields: [("points".into(), "41".into())].into(),
        })
        .unwrap();
    h.apply_commands(&mut studio);
    for label in ["ACTIVE", "Row 1 / 3", "points", "41", "Copy Selector"] {
        h.text_pos(label);
    }
    h.press_control("Next");
    h.apply_commands(&mut studio);
    h.text_pos("Row 2 / 3");
    h.press_control("Prev");
    h.press_control("Refresh");
    h.apply_commands(&mut studio);
    assert_eq!(studio.state().data_sources[0].selected_row, 0);
    assert_eq!(studio.state().data_sources[0].refresh_seq, 1);
    h.press_control("Edit");
    h.press_control("Has header row");
    h.press_control("Save Changes");
    h.apply_commands(&mut studio);
    assert!(matches!(
        studio.state().data_sources[0].kind,
        DataSourceKind::CsvFile {
            has_header: false,
            ..
        }
    ));
    h.press_control("Back to Title Editor");
    h.press_control("Unbound");
    h.press_control("Scores");
    h.replace_text("home.score", "0");
    h.replace_text("{value}", "{value} pts");
    h.press_control("Bind");
    h.apply_commands(&mut studio);
    let binding = &studio.state().data_bindings[0];
    assert_eq!(binding.input_id, id);
    assert_eq!(binding.source_id, source_id);
    assert_eq!(binding.field_name, "headline");
    assert_eq!(binding.format_template, "{value} pts");
    studio
        .apply(CoreCommand::SetInputTextField {
            id,
            field_name: "headline".into(),
            value: "41 pts".into(),
        })
        .unwrap();
    h.apply_commands(&mut studio);
    h.text_pos("Live   41 pts");
    h.press_control("Unbind");
    h.apply_commands(&mut studio);
    assert_eq!(studio.state().data_bindings, []);
    h.press_control("Manage Data Sources...");
    h.press_control("Enabled");
    h.apply_commands(&mut studio);
    assert!(!studio.state().data_sources[0].enabled);
    h.press_control("Delete");
    h.apply_commands(&mut studio);
    assert_eq!(studio.state().data_sources, []);
}

#[test]
fn wave3_custom_svg_cache_and_image_picker() {
    let path = std::env::temp_dir().join(format!("openmix-ui-{}.svg", InputId::new()));
    std::fs::write(&path, r#"<svg xmlns="http://www.w3.org/2000/svg"><image data-openmix-image="logo" href="placeholder.png"/><text data-openmix-text="guest">Visitor</text></svg>"#).unwrap();
    let mut studio = StudioEngine::new(ProductionSettings::default());
    let mut h = Harness::new(0);
    h.press_control("+ Add Input");
    h.press_control("Title / Graphic");
    h.choose_file(FileDialogKind::SelectTitleTemplate, path.clone());
    h.text_pos("Visitor");
    h.submit_input();
    h.apply_commands(&mut studio);
    let id = h.id(1);
    studio
        .apply(CoreCommand::SetInputTextField {
            id,
            field_name: "extra".into(),
            value: "External field".into(),
        })
        .unwrap();
    h.apply_commands(&mut studio);
    h.open_title_card();
    std::fs::remove_file(path).unwrap();
    h.idle();
    h.text_pos("Visitor");
    h.text_pos("External field");
    h.text_pos("placeholder.png");
    h.choose_file(FileDialogKind::SelectTitleImage, "logo.webp".into());
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::SetInputImageField {
            id,
            field_name: "logo".into(),
            path: "logo.webp".into()
        }]
    );
}

#[test]
fn wave3_redacted_http_url_with_blank_header_keeps_edits_and_shows_error() {
    let mut h = Harness::new(0);
    let mut studio = StudioEngine::new(ProductionSettings::default());
    h.press_control("Data");
    h.replace_text("Source name", "Results");
    h.press_control("JSON File");
    h.press_control("HTTP JSON");
    h.replace_text("https://", "https://example.test/live?token=private-query");
    h.press_control("Add Source");
    h.apply_commands(&mut studio);

    h.press_control("Edit");
    h.text_pos("[REDACTED]");
    h.press_control("Add Header");
    h.press_control("Save Changes");

    assert_eq!(h.take(), []);
    h.text_pos("parameter 'headers' out of range: must not be blank");
    h.text_pos("[REDACTED]");
    h.text_pos("Header name");
    h.text_pos("Save Changes");
}

#[test]
fn wave3_data_source_network_forms_keep_credentials_private() {
    use openmix_core::DataSourceKind;
    let mut h = Harness::new(0);
    let mut studio = StudioEngine::new(ProductionSettings::default());
    h.press_control("Data");
    h.replace_text("Source name", "Results");
    h.press_control("JSON File");
    h.press_control("HTTP JSON");
    h.replace_text("https://", "https://example.test/live?token=private-query");
    h.press_control("Add Header");
    h.replace_text("Header name", "Authorization");
    h.replace_text("Header value", "private-credential");
    assert!(
        h.texts()
            .iter()
            .all(|(label, _)| !label.contains("private-"))
    );
    assert!(!format!("{:?}", h.app).contains("private-"));
    h.press_control("Add Source");
    h.apply_commands(&mut studio);
    h.press_control("Edit");
    h.text_pos("[REDACTED]");
    h.press_control("Save Changes");
    let commands = h.apply_commands(&mut studio);
    let [CoreCommand::UpsertDataSource { source }] = commands.as_slice() else {
        panic!("expected update")
    };
    assert!(
        matches!(&source.kind, DataSourceKind::HttpJson {url, headers, ..} if url == "[REDACTED]" && headers["Authorization"] == "[REDACTED]")
    );
    assert!(
        matches!(&studio.state().data_sources[0].kind, DataSourceKind::HttpJson {url, headers, ..} if url.ends_with("private-query") && headers["Authorization"] == "private-credential")
    );
    h.press_control("JSON File");
    h.press_control("WebSocket JSON");
    h.replace_text("Source name", "Events");
    h.replace_text("ws:// or wss://", "wss://example.test/events");
    h.press_control("Add Source");
    h.apply_commands(&mut studio);
    assert!(matches!(
        studio.state().data_sources[1].kind,
        DataSourceKind::WebSocketJson { .. }
    ));
    h.replace_text("Source name", "Local");
    h.choose_file(FileDialogKind::SelectDataSourceFile, "news.json".into());
    h.press_control("Add Source");
    h.apply_commands(&mut studio);
    assert!(matches!(
        studio.state().data_sources[2].kind,
        DataSourceKind::JsonFile { .. }
    ));
}

#[test]
fn recovery_cancel_and_retry_preserve_the_offer_until_the_actor_commits() {
    let mut h = Harness::new(0);
    h.app.notice(UiNotice::RecoveryAvailable {
        source: "abc123".into(),
        timestamp: "2026-01-01 00:00:00 UTC".into(),
        fallback: false,
    });
    h.backend.snapshot.lock().unwrap().preset_dirty = true;
    h.backend.snapshot.lock().unwrap().outputs.recording.active = true;
    h.app
        .guard_preset(&h.backend.snapshot(), PendingPresetAction::Restore);
    h.idle();
    assert_eq!(
        h.app.state.open_modal,
        Some(ActiveModal::ConfirmDirtyPreset)
    );
    h.click_text("Don't Save");
    h.idle();
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::ConfirmInterrupt));
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.recovery_pending);
    assert!(h.backend.sessions.lock().unwrap().is_empty());
    assert!(h.app.state.recovery_banner_timestamp.is_some());
    assert!(h.backend.snapshot().preset_dirty);
    assert!(h.backend.snapshot().outputs.recording.active);
    h.backend.snapshot.lock().unwrap().preset_dirty = false;
    h.backend.snapshot.lock().unwrap().outputs.recording.active = false;
    for failure in [
        UiNotice::RecoveryFailed,
        UiNotice::GuardFailed(crate::GuardFailure::Changed),
        UiNotice::SessionFailed("failed".into()),
    ] {
        h.app
            .guard_preset(&h.backend.snapshot(), PendingPresetAction::Restore);
        assert!(h.app.recovery_pending);
        h.backend.notices.lock().unwrap().clear();
        h.app.notice(failure);
        assert!(!h.app.recovery_pending);
        assert!(h.app.state.recovery_banner_timestamp.is_some());
    }
    h.app
        .guard_preset(&h.backend.snapshot(), PendingPresetAction::Restore);
    h.idle();
    assert!(!h.app.recovery_pending);
    assert!(h.app.state.recovery_banner_timestamp.is_none());
}

#[test]
fn recovery_waits_for_confirmation_and_forgets_the_previous_save_target_only_on_success() {
    let mut h = Harness::new(0);
    let path = PathBuf::from("original.json");
    h.app.state.active_preset_path = Some(path.clone());
    h.app.notice(UiNotice::RecoveryAvailable {
        source: "abcdef01".into(),
        timestamp: "2026-01-01 00:00:00 UTC".into(),
        fallback: true,
    });
    h.idle();
    h.click_text("Discard");
    assert!(h.app.state.recovery_banner_timestamp.is_some());
    assert!(h.app.recovery_pending);
    h.app.notice(UiNotice::RecoveryFailed);
    assert!(!h.app.recovery_pending);
    assert!(h.app.state.recovery_banner_timestamp.is_some());
    assert_eq!(h.app.state.active_preset_path, Some(path));
    h.app.notice(UiNotice::RecoveryResolved { restored: true });
    assert!(h.app.state.recovery_banner_timestamp.is_none());
    assert!(h.app.state.active_preset_path.is_none());
    h.app.save(false);
    assert_eq!(
        h.backend.file_requests.lock().unwrap()[0].kind,
        FileDialogKind::SavePresetAs
    );
}

#[test]
fn external_output_live_guard_blocks_disruptive_changes_and_allows_live_routing() {
    use openmix_i18n::{Locale, Message};
    use openmix_video::{ExternalOutputBackendKind, PixelFormat};

    let mut h = Harness::new(1);
    {
        let mut cfg = h.backend.output_config.lock().unwrap();
        cfg.external.backend = ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt);
        cfg.external.device_or_target_name = "omt://127.0.0.1:6400/QA-Live".into();
        cfg.external.video_source = OutputRoutingSource::VerticalProgram;
        cfg.external.pixel_format = PixelFormat::Bgra8;
    }
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        snapshot.outputs.external.active = true;
        snapshot.outputs.external.source = OutputRoutingSource::VerticalProgram;
        snapshot.outputs.external.active_backend = "omt://127.0.0.1:6400/QA-Live".into();
    }
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(
        OutputSettingsTab::ExternalFullscreen,
    ));
    h.idle();

    let guard_text = Locale::En.text(Message::DlgExternalActiveGuard);
    assert!(
        h.texts().iter().any(|(text, _)| text == guard_text),
        "Active external output guard banner must be visible"
    );

    // Simulate a stale draft modifying target port/name while EXT is already active.
    h.app
        .output
        .as_mut()
        .expect("output draft")
        .external
        .device_or_target_name = "omt://127.0.0.1:6401/Conflict".into();
    h.idle();
    h.click_text(Locale::En.text(Message::DlgApplyOutputSettings));
    h.idle();
    assert_eq!(
        h.app.state.open_modal,
        Some(ActiveModal::OutputSettings(
            OutputSettingsTab::ExternalFullscreen
        )),
        "Conflicting apply must keep Output Settings open"
    );
    assert!(
        h.backend.video_commands.lock().unwrap().is_empty(),
        "Conflicting apply must not dispatch UpdateOutputConfig"
    );
    assert!(
        h.texts()
            .iter()
            .filter(|(text, _)| text == guard_text)
            .count()
            >= 2,
        "Conflict toast must display the localized active-output warning"
    );

    // Restoring the live target (even with padded whitespace) while changing only the
    // non-disruptive video route sends a partial live-routing update (audio_bus: None) so
    // untouched fields cannot overwrite concurrent API changes.
    {
        let draft = &mut h.app.output.as_mut().expect("output draft").external;
        draft.device_or_target_name = "  omt://127.0.0.1:6400/QA-Live  ".into();
        draft.video_source = OutputRoutingSource::Program;
    }
    h.idle();
    h.click_text(Locale::En.text(Message::DlgApplyOutputSettings));
    h.idle();
    assert_eq!(h.app.state.open_modal, None);
    assert!(
        h.backend.video_commands.lock().unwrap().is_empty(),
        "Live external routing must use the partial actor update instead of full VideoCommand"
    );
    assert_eq!(
        std::mem::take(&mut *h.backend.live_external_routing.lock().unwrap()),
        vec![(Some(OutputRoutingSource::Program), None)]
    );
    assert!(
        h.take().is_empty(),
        "External route sync must be owned atomically by the control actor"
    );
}

#[test]
fn unrelated_recording_save_preserves_live_external_route_and_custom_virtual_camera_name() {
    use openmix_i18n::{Locale, Message};
    use openmix_video::ExternalOutputBackendKind;

    let mut h = Harness::new(1);
    {
        let mut cfg = h.backend.output_config.lock().unwrap();
        cfg.external.backend = ExternalOutputBackendKind::VirtualCamera;
        cfg.external.device_or_target_name = "OpenMix Virtual Camera".into();
        cfg.external.video_source = OutputRoutingSource::Program;
    }
    {
        let mut snapshot = h.backend.snapshot.lock().unwrap();
        snapshot.outputs.external.active = true;
        snapshot.outputs.external.source = OutputRoutingSource::Program;
        snapshot.outputs.external.virtual_camera_name = "API Custom Camera".into();
    }
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(OutputSettingsTab::Recording));
    h.idle();
    // Simulate a live API route change while the Recording tab is open.
    h.backend
        .output_config
        .lock()
        .unwrap()
        .external
        .video_source = OutputRoutingSource::Preview;
    h.backend.snapshot.lock().unwrap().outputs.external.source = OutputRoutingSource::Preview;
    h.app.output.as_mut().unwrap().recording.directory = PathBuf::from("updated-rec");
    h.idle();
    h.click_text(Locale::En.text(Message::DlgApplyOutputSettings));
    h.idle();

    assert_eq!(h.app.state.open_modal, None);
    let video_cmds = std::mem::take(&mut *h.backend.video_commands.lock().unwrap());
    assert_eq!(video_cmds.len(), 1);
    assert!(matches!(
        &video_cmds[0].1,
        VideoCommand::UpdateRecordingConfig { config }
            if config.directory.as_os_str() == "updated-rec"
    ));
}

#[test]
fn vcam_start_confirmation_correlates_by_id_across_conflicts_and_subsequent_api_edits() {
    use openmix_i18n::{Locale, Message};
    use openmix_video::ExternalOutputBackendKind;

    let mut h = Harness::new(1);
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(
        OutputSettingsTab::ExternalFullscreen,
    ));
    h.idle();

    // Edit virtual camera settings and start it.
    {
        let draft = &mut h.app.output.as_mut().unwrap().external;
        draft.backend = ExternalOutputBackendKind::VirtualCamera;
        draft.device_or_target_name = "Studio Cam".into();
        draft.video_source = OutputRoutingSource::Preview;
    }
    let started = h.app.output.as_ref().unwrap().external.clone();
    h.idle();
    h.click_text(Locale::En.text(Message::DlgStartVirtualCamera));
    h.idle();
    let (req_id, _) = h
        .app
        .pending_vcam_start
        .clone()
        .expect("pending start tracked");

    // 1. An unrelated external conflict must not clear the pending start request.
    h.backend.external_conflict.store(true, Ordering::Release);
    h.idle();
    assert_eq!(
        h.app.pending_vcam_start.as_ref().map(|(id, _)| *id),
        Some(req_id)
    );

    // 2. Actor confirms req_id with actor-captured config even after a later API edit mutated
    //    live state to VerticalProgram. The baseline uses the actor-captured config, and
    //    switching to Recording and applying does not send any stale external routing update.
    h.backend
        .output_config
        .lock()
        .unwrap()
        .external
        .video_source = OutputRoutingSource::VerticalProgram;
    h.backend.snapshot.lock().unwrap().outputs.external.active = true;
    h.backend.snapshot.lock().unwrap().outputs.external.source =
        OutputRoutingSource::VerticalProgram;
    h.backend
        .vcam_start_outcomes
        .lock()
        .unwrap()
        .push((req_id, Some(started.clone())));
    h.idle();
    assert!(h.app.pending_vcam_start.is_none());
    assert_eq!(h.app.output_base.as_ref().unwrap().external, started);
    assert_eq!(h.app.output.as_ref().unwrap().external, started);
    h.app.output.as_mut().unwrap().recording.directory = PathBuf::from("after-vcam");
    h.click_text(Locale::En.text(Message::DlgApplyOutputSettings));
    h.idle();
    assert!(h.backend.live_external_routing.lock().unwrap().is_empty());

    // 3. A correlated failure (None) clears pending_vcam_start without advancing output_base.
    h.backend.snapshot.lock().unwrap().outputs.external.active = false;
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(
        OutputSettingsTab::ExternalFullscreen,
    ));
    h.idle();
    let initial_base = h.app.output_base.as_ref().unwrap().external.clone();
    h.app
        .output
        .as_mut()
        .unwrap()
        .external
        .device_or_target_name = "Rejected Cam".into();
    h.idle();
    h.click_text(Locale::En.text(Message::DlgStartVirtualCamera));
    h.idle();
    let (fail_id, _) = h
        .app
        .pending_vcam_start
        .clone()
        .expect("second pending start tracked");
    h.backend
        .vcam_start_outcomes
        .lock()
        .unwrap()
        .push((fail_id, None));
    h.idle();
    assert!(h.app.pending_vcam_start.is_none());
    assert_eq!(h.app.output_base.as_ref().unwrap().external, initial_base);
}

#[test]
fn reload_clears_pending_vcam_start_so_delayed_confirmation_is_ignored() {
    use openmix_i18n::{Locale, Message};

    let mut h = Harness::new(1);
    h.app.state.open_modal = Some(ActiveModal::OutputSettings(
        OutputSettingsTab::ExternalFullscreen,
    ));
    h.idle();
    h.app
        .output
        .as_mut()
        .unwrap()
        .external
        .device_or_target_name = "Before Reload".into();
    h.idle();
    h.click_text(Locale::En.text(Message::DlgStartVirtualCamera));
    h.idle();
    let (reload_id, delayed_cfg) = h
        .app
        .pending_vcam_start
        .clone()
        .expect("pending start before reload");
    h.click_text(Locale::En.text(Message::DlgReload));
    h.idle();
    assert!(h.app.pending_vcam_start.is_none());
    let reloaded_base = h.app.output_base.as_ref().unwrap().external.clone();
    h.backend
        .vcam_start_outcomes
        .lock()
        .unwrap()
        .push((reload_id, Some(delayed_cfg)));
    h.idle();
    assert_eq!(h.app.output_base.as_ref().unwrap().external, reloaded_base);
}

#[test]
fn auto_switch_pill_opens_the_panel_and_arm_resume_drive_commands() {
    use openmix_core::AutoSwitchStatus;
    use openmix_i18n::{Locale, Message};
    let mut studio = StudioEngine::new(ProductionSettings::default());
    let mut h = Harness::new(0);
    for index in 0..2 {
        studio
            .apply(CoreCommand::AddInput {
                id: None,
                title: format!("Host {}", index + 1),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::VideoFile {
                    path: format!("host-{index}.mp4"),
                },
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
    }
    *h.backend.snapshot.lock().unwrap() = studio.snapshot();
    h.idle();

    h.press_control(Locale::En.text(Message::AutoPill));
    assert_eq!(h.app.state.open_modal, Some(ActiveModal::AutoSwitch));
    h.press_control(Locale::En.text(Message::AutoArm));
    assert_eq!(
        h.apply_commands(&mut studio),
        [CoreCommand::SetAutoSwitchEnabled { enabled: true }]
    );
    assert!(studio.state().auto_switch.config.enabled);

    // Presets apply immediately; adding a speaker stays a draft until Apply.
    h.press_control(Locale::En.text(Message::AutoPresetPanel));
    assert!(matches!(
        h.apply_commands(&mut studio).as_slice(),
        [CoreCommand::SetAutoSwitchConfig { config }]
            if config.dominance_margin_db.to_bits() == 5.0_f32.to_bits()
                && config.max_shot_duration_ms == 25_000
    ));
    h.press_control(Locale::En.text(Message::AutoAddSpeaker));
    assert_eq!(h.take(), []);
    h.press_control(Locale::En.text(Message::Apply));
    assert!(matches!(
        h.apply_commands(&mut studio).as_slice(),
        [CoreCommand::SetAutoSwitchConfig { config }] if config.speakers.len() == 1
    ));

    // Resume is only live during a manual override.
    h.press_control(Locale::En.text(Message::AutoResumeNow));
    assert_eq!(h.take(), []);
    let mut snapshot = studio.snapshot();
    snapshot.auto_switch.status = AutoSwitchStatus::ManualOverrideHold;
    *h.backend.snapshot.lock().unwrap() = snapshot;
    h.idle();
    h.press_control(Locale::En.text(Message::AutoResumeNow));
    assert_eq!(h.take(), [CoreCommand::ClearAutoSwitchOverride]);
}

#[test]
fn auto_switch_pill_reports_state_by_color_and_countdown() {
    use crate::dialogs::auto_switch::pill;
    use openmix_core::{AutoSwitchRuntimeState, AutoSwitchStatus};
    let runtime = AutoSwitchRuntimeState {
        override_remaining_ms: 7_200,
        ..AutoSwitchRuntimeState::default()
    };
    let (off, off_color) = pill(AutoSwitchStatus::Disabled, &runtime);
    let (live, live_color) = pill(AutoSwitchStatus::Active, &runtime);
    let (hold, hold_color) = pill(AutoSwitchStatus::ManualOverrideHold, &runtime);
    assert_eq!(
        (off.as_str(), live.as_str(), hold.as_str()),
        ("AUTO", "AUTO", "AUTO 8s")
    );
    assert_ne!(off_color, live_color);
    assert_ne!(live_color, hold_color);
    assert_eq!(pill(AutoSwitchStatus::Armed, &runtime).1, live_color);
    let fresh = AutoSwitchRuntimeState::default();
    assert_eq!(
        pill(AutoSwitchStatus::ManualOverrideHold, &fresh).0,
        "AUTO HOLD"
    );
}
