use super::*;
use crate::i18n::{Language, decimal, format, locale, tr, with_locale};
use openmix_i18n::{Locale, Message};

#[test]
fn native_preference_round_trips_and_recovers_from_bad_storage() {
    for (system, expected) in [
        (Some("pT_PT.UTF-8@euro"), Locale::PtBr),
        (Some("ES-mx"), Locale::Es),
        (Some("ja_JP.UTF-8"), Locale::En),
        (None, Locale::En),
    ] {
        for unavailable in [None, Some(""), Some("auto"), Some("fr"), Some("en???")] {
            let language = Language::load(system, unavailable);
            assert_eq!(language.effective(), expected);
            assert_eq!(language.stored(), "auto");
        }
        for lang in Locale::ALL {
            let mut language = Language::load(system, None);
            language.preference = Some(lang);
            language.pseudo = true;
            let restarted = Language::load(system, Some(language.stored()));
            assert_eq!(restarted.effective(), lang);
            assert!(!restarted.pseudo);
        }
    }
    assert_eq!(
        Language::load(Some("pt"), Some("ES")).effective(),
        Locale::Es
    );
}

#[test]
fn nested_scopes_expand_only_presentation_text_and_restore_after_unwind() {
    assert_eq!(locale(), Locale::En);
    with_locale(Locale::Es, false, || {
        assert_eq!(decimal(42.25, 2), "42,25");
        assert_eq!(
            tr(Message::DesktopSettings),
            Locale::Es.text(Message::DesktopSettings)
        );
        with_locale(Locale::PtBr, true, || {
            for key in [
                Message::DesktopSettings,
                Message::DesktopSaveChanges,
                Message::DesktopSearchHint,
            ] {
                let label = tr(key);
                assert!(label.starts_with('[') && label.ends_with(']'));
                assert!(label.contains('á'));
                assert!(
                    (label.chars().count() - 2) * 10 >= Locale::En.text(key).chars().count() * 13
                );
            }
            let name = "<b>{number} & {input}</b> Ç";
            let text = format(
                Message::DesktopOverlayInput,
                &[("input", name), ("number", "7")],
            );
            assert!(text.contains(name) && text.contains('7'));
        });
        let interrupted = std::panic::catch_unwind(|| {
            with_locale(Locale::PtBr, true, || panic!("interrupted frame"));
        });
        assert!(interrupted.is_err());
        assert_eq!(locale(), Locale::Es);
    });
    assert_eq!(locale(), Locale::En);
    assert_eq!(decimal(42.25, 2), "42.25");
}

#[test]
fn language_follows_the_app_across_reset_load_and_live_notices() {
    let mut h = Harness::new(1);
    let mut second = Harness::new(0);
    assert_eq!(h.app.locale(), Locale::En);
    h.app.state.search_focus_requested = true;
    h.app.state.search_query = "Camera".into();
    h.app.state.mixer_filter = MixerFilter::BusesOnly;
    h.app.state.show_unused_buses = false;
    h.app.state.active_mix = MixId::Mix2;
    h.idle();
    let focus = h
        .ctx
        .memory(egui::Memory::focused)
        .expect("focused search field");
    let revision = h.backend.snapshot.lock().unwrap().revision;
    let detail = "E_IO <file>{reason} & {path}";
    h.app.notice(UiNotice::FileIoError(detail.into()));
    for lang in [Locale::Es, Locale::PtBr, Locale::En] {
        h.app.set_locale(lang);
        h.idle();
        second.idle();
        h.text_pos(lang.text(Message::DesktopSettings));
        second.text_pos(Locale::En.text(Message::DesktopSettings));
        assert_eq!(locale(), Locale::En);
        assert_eq!(h.ctx.memory(egui::Memory::focused), Some(focus));
        assert_eq!(h.app.state.search_query, "Camera");
        assert_eq!(h.app.state.mixer_filter, MixerFilter::BusesOnly);
        assert!(!h.app.state.show_unused_buses);
        assert_eq!(h.app.state.active_mix, MixId::Mix2);
        assert_eq!(
            h.app.state.toasts[0].text,
            lang.format(Message::DesktopFileError, &[("reason", detail)])
                .unwrap()
        );
    }
    assert_eq!(h.backend.snapshot.lock().unwrap().revision, revision);
    assert_eq!(h.take(), []);
    assert!(h.backend.audio.lock().unwrap().is_empty());
    assert!(h.backend.video_commands.lock().unwrap().is_empty());

    h.app.set_locale(Locale::PtBr);
    for kind in [
        StudioEventKind::StudioReset,
        StudioEventKind::PresetLoaded {
            name: "Untitled".into(),
        },
    ] {
        h.backend.events.lock().unwrap().push(StudioEvent {
            revision: revision + 1,
            timestamp_us: 0,
            kind,
        });
        h.idle();
        assert_eq!(h.app.locale(), Locale::PtBr);
        assert_eq!(h.app.language.stored(), "pt-BR");
    }
    // Loaded text can coincide with the English placeholder.
    h.text_pos("Untitled");
}

#[test]
fn settings_switches_in_place_and_can_restore_os_selection() {
    let mut h = Harness::new(0);
    h.app.language = Language::load(Some("pt_PT"), Some("en"));
    h.click_text("Settings");
    h.idle();
    let modal = h.app.state.open_modal;
    let directory = PathBuf::from("custom/{input}/show");
    h.app.output.as_mut().unwrap().recording.directory = directory.clone();
    h.click_text(Locale::En.text(Message::DesktopSpanish));
    h.idle();
    assert_eq!(h.app.locale(), Locale::Es);
    assert_eq!(h.app.language.stored(), "es");
    h.text_pos(Locale::Es.text(Message::DesktopOutputSettings));
    h.click_text(Locale::Es.text(Message::DesktopSystemLanguage));
    h.idle();
    assert_eq!(h.app.locale(), Locale::PtBr);
    assert_eq!(h.app.language.stored(), "auto");
    h.text_pos(Locale::PtBr.text(Message::Language));
    assert_eq!(h.app.state.open_modal, modal);
    assert_eq!(
        h.app.output.as_ref().unwrap().recording.directory,
        directory
    );
    assert_eq!(h.take(), []);
}

fn scaled_frame(h: &mut Harness, scale: f32, events: Vec<Event>) {
    h.time += 0.016;
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        time: Some(h.time),
        events,
        ..RawInput::default()
    };
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(scale);
    h.registered_frame(input);
}

fn visible_text(shape: &Shape, label: &str) -> Option<Rect> {
    match shape {
        Shape::Vec(items) => items.iter().find_map(|item| visible_text(item, label)),
        Shape::Text(text) if text.galley.text() == label && !text.galley.elided => {
            Some(text.galley.rect.translate(text.pos.to_vec2()))
        }
        _ => None,
    }
}

fn click_visible(h: &mut Harness, scale: f32, key: Message, case: &str) {
    let label = with_locale(h.app.locale(), h.app.language.pseudo, || tr(key));
    click_visible_label(h, scale, label, case);
}

fn click_visible_label(h: &mut Harness, scale: f32, label: &str, case: &str) {
    let viewport = Rect::from_min_size(Pos2::ZERO, h.size);
    let (bounds, clip) = h
        .output
        .shapes
        .iter()
        .find_map(|item| {
            visible_text(&item.shape, label).map(|rect| (rect, item.clip_rect.intersect(viewport)))
        })
        .unwrap_or_else(|| panic!("{case}: missing {label}"));
    assert!(
        bounds.is_positive() && clip.expand(0.5).contains_rect(bounds),
        "{case}: clipped {label} {bounds:?} outside {clip:?}"
    );
    let pos = bounds.center();
    scaled_frame(h, scale, vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        scaled_frame(
            h,
            scale,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
    }
    scaled_frame(h, scale, vec![]);
}

#[test]
fn desktop_action_hit_tests_across_locales_native_dpi_and_zoom() {
    for size in [
        vec2(1920.0, 1080.0),
        vec2(1280.0, 720.0),
        vec2(1024.0, 640.0),
    ] {
        for (scale, zoom) in [(1.0, 1.0), (1.25, 1.0), (1.5, 1.0), (2.0, 1.0), (1.0, 1.25)] {
            for (lang, pseudo) in Locale::ALL
                .map(|lang| (lang, false))
                .into_iter()
                .chain([(Locale::En, true)])
            {
                let mut h = Harness::new(1);
                h.size = size;
                h.app.state.ui_scale = zoom;
                h.app.set_locale(lang);
                h.app.set_pseudo_locale(pseudo);
                let case = format!("{size:?}, DPI={scale}, zoom={zoom}, {lang:?}, pseudo={pseudo}");
                for _ in 0..3 {
                    scaled_frame(&mut h, scale, vec![]);
                }
                assert!(
                    (h.ctx.pixels_per_point() - scale * zoom).abs() < 0.01,
                    "{case}"
                );
                let input = h.id(1);
                {
                    let mut snapshot = h.backend.snapshot.lock().unwrap();
                    snapshot.mixes[0].preview = Some(input);
                    snapshot.outputs.dual_canvas.enabled = true;
                    snapshot.outputs.dual_canvas.safe_area =
                        openmix_core::VerticalSafeAreaPreset::Broadcast9x16;
                    snapshot
                        .transitions
                        .stinger_mut(openmix_core::StingerSlot::Stinger8)
                        .input_id = Some(input);
                }
                scaled_frame(&mut h, scale, vec![]);
                for channel in openmix_core::OverlayChannel::ALL {
                    click_visible_label(&mut h, scale, &channel.number().to_string(), &case);
                    assert_eq!(
                        h.take(),
                        [CoreCommand::OverlayToggle { channel, input }],
                        "{case}"
                    );
                }
                click_visible(&mut h, scale, Message::EffectStinger, &case);
                let stinger8 = with_locale(lang, pseudo, || {
                    crate::deck::effect_name(openmix_core::TransitionKind::Stinger8)
                });
                click_visible_label(&mut h, scale, &stinger8, &case);
                click_visible(&mut h, scale, Message::DesktopRunStinger, &case);
                assert_eq!(
                    h.take(),
                    [CoreCommand::StartTransition {
                        mix: MixId::Main,
                        kind: openmix_core::TransitionKind::Stinger8,
                        duration_ms: None,
                        target_input: None,
                    }],
                    "{case}"
                );
                click_visible(&mut h, scale, Message::Cut, &case);
                assert_eq!(h.take(), [CoreCommand::Cut { mix: MixId::Main }], "{case}");
                click_visible(&mut h, scale, Message::DesktopRecordShort, &case);
                assert_eq!(
                    h.take(),
                    [CoreCommand::SetRecording { active: true }],
                    "{case}"
                );
                click_visible(&mut h, scale, Message::DesktopRed, &case);
                assert_eq!(
                    h.app.state.active_category,
                    Some(InputCategory::Red),
                    "{case}"
                );
                if h.app.breakpoint != Breakpoint::Compact {
                    click_visible(&mut h, scale, Message::DesktopBuses, &case);
                    assert_eq!(h.app.state.mixer_filter, MixerFilter::BusesOnly, "{case}");
                }
                click_visible(&mut h, scale, Message::DesktopSettings, &case);
                assert!(
                    matches!(h.app.state.open_modal, Some(ActiveModal::OutputSettings(_))),
                    "{case}"
                );
                scaled_frame(&mut h, scale, vec![]);
                let (key, selected) = if lang == Locale::Es {
                    (Message::DesktopEnglish, Locale::En)
                } else {
                    (Message::DesktopSpanish, Locale::Es)
                };
                click_visible(&mut h, scale, key, &case);
                assert_eq!(h.app.locale(), selected, "{case}");
                assert!(h.take().is_empty(), "{case}");
            }
        }
    }
}

#[test]
fn expanded_confirmation_preserves_untrusted_titles_and_cancel_is_actionable() {
    let mut h = Harness::new(1);
    let id = h.id(1);
    let title = "<cam> {input} {title} & {slot}";
    Arc::make_mut(&mut h.backend.snapshot.lock().unwrap().inputs[0]).title = title.into();
    h.app.set_pseudo_locale(true);
    h.app.state.open_modal = Some(ActiveModal::ConfirmRemoveOnAir { input_id: id });
    h.size = vec2(1024.0, 640.0);
    for _ in 0..3 {
        scaled_frame(&mut h, 2.0, vec![]);
    }
    assert!(h.texts().iter().any(|(text, _)| text.contains(title)));
    click_visible(
        &mut h,
        2.0,
        Message::Cancel,
        "1024x640, DPI=2, pseudo, remove",
    );
    assert!(h.app.state.open_modal.is_none());
    assert_eq!(h.take(), []);
    assert_eq!(h.backend.snapshot.lock().unwrap().inputs[0].title, title);
}

#[test]
fn stinger_8_source_selector_stays_open_and_assigns_input() {
    let mut h = Harness::new(2);
    let input = h.id(1);
    let title = "Stinger Source Clip";
    Arc::make_mut(&mut h.backend.snapshot.lock().unwrap().inputs[0]).title = title.into();
    h.size = vec2(1280.0, 720.0);
    scaled_frame(&mut h, 1.0, vec![]);
    let click_topmost = |h: &mut Harness, label: &str| {
        let viewport = Rect::from_min_size(Pos2::ZERO, h.size);
        let (bounds, clip) = h
            .output
            .shapes
            .iter()
            .rev()
            .find_map(|item| {
                visible_text(&item.shape, label)
                    .map(|rect| (rect, item.clip_rect.intersect(viewport)))
            })
            .unwrap_or_else(|| panic!("stinger8 submenu: missing {label}"));
        assert!(
            bounds.is_positive() && clip.expand(0.5).contains_rect(bounds),
            "stinger8 submenu: clipped {label} {bounds:?} outside {clip:?}"
        );
        let pos = bounds.center();
        scaled_frame(h, 1.0, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            scaled_frame(
                h,
                1.0,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        scaled_frame(h, 1.0, vec![]);
    };
    click_topmost(&mut h, tr(Message::EffectStinger));
    let stinger8 = crate::deck::effect_name(openmix_core::TransitionKind::Stinger8);
    click_topmost(&mut h, &stinger8);
    click_topmost(&mut h, tr(Message::DesktopUnassigned));
    click_topmost(&mut h, title);
    let commands = h.take();
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            CoreCommand::ConfigureStinger { config }
                if config.slot == openmix_core::StingerSlot::Stinger8
                    && config.input_id == Some(input)
        )),
        "expected ConfigureStinger for Stinger8 with input {input}, got {commands:?}"
    );
}

#[test]
fn preset_saved_toast_renders_horizontally_without_narrow_column_collapse() {
    let mut h = Harness::new(2);
    h.app.select_language(Some(Locale::PtBr));
    h.size = vec2(1920.0, 1080.0);
    h.backend
        .notices
        .lock()
        .unwrap()
        .push(crate::UiNotice::PresetSaved {
            path: std::path::PathBuf::from("preset-qa-auto-switch.json"),
        });
    // egui runs an initial sizing pass for newly shown anchored Areas, so render two frames.
    for _ in 0..2 {
        scaled_frame(&mut h, 1.0, vec![]);
    }
    let label = with_locale(Locale::PtBr, false, || {
        tr(Message::DesktopPresetSaved).to_owned()
    });
    let rect = h
        .output
        .shapes
        .iter()
        .rev()
        .find_map(|item| visible_text(&item.shape, &label))
        .unwrap_or_else(|| panic!("expected toast {label:?} to be visible"));
    assert!(
        rect.width() >= 60.0 && rect.height() <= 36.0,
        "toast {label:?} collapsed into narrow column: {rect:?}"
    );
}

#[test]
fn broadcast_audio_actions_are_reachable_in_every_locale() {
    for lang in Locale::ALL {
        let mut h = Harness::new(1);
        h.app.set_locale(lang);
        h.idle();
        click_visible(&mut h, 1.0, Message::DspDuckButton, "Mixer");
        assert_eq!(h.app.state.open_modal, Some(ActiveModal::DuckingLoudness));
        h.idle();
        click_visible(&mut h, 1.0, Message::DspEbuStandard, "Loudness");
        assert_eq!(
            h.take(),
            [CoreCommand::SetLoudnessTarget {
                target: openmix_core::LoudnessTargetConfig::for_standard(
                    openmix_core::LoudnessStandard::EbuR128
                )
            }]
        );
        click_visible(&mut h, 1.0, Message::DspAdd, "Ducking");
        assert!(
            matches!(&h.take()[..],[CoreCommand::SetAudioDuckingConfig{config}] if config.rules.len()==1 && !config.rules[0].enabled)
        );
        let bus = AudioBusId::Master;
        h.app.state.open_modal = Some(ActiveModal::BusDsp { bus });
        h.idle();
        click_visible(&mut h, 1.0, Message::DspVoice, "DSP preset");
        assert_eq!(
            h.take(),
            [CoreCommand::ApplyBusAudioDspPreset {
                bus,
                preset: openmix_core::AudioDspPresetKind::BroadcastVoice
            }]
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "checks all 4 automation tabs with real clicks across locales, pseudo-locale, DPI, zoom, Slot(1000), and session reset"
)]
fn automation_dialog_renders_all_tabs_across_locales_and_preserves_target() {
    use crate::dialogs::AutomationTab;
    use openmix_core::{
        InputTarget, MixId, PersistedKeyModifiers, PersistedShortcutAction, PersistedShortcutRule,
        PersistedTriggerSource, SlotNumber,
    };

    for (locale, pseudo, scale, zoom) in [
        (Locale::En, false, 1.0_f32, 1.0_f32),
        (Locale::PtBr, false, 1.5_f32, 1.0_f32),
        (Locale::Es, false, 2.0_f32, 1.0_f32),
        (Locale::En, true, 1.0_f32, 1.25_f32),
    ] {
        let mut h = Harness::new(2);
        h.app.set_locale(locale);
        h.app.set_pseudo_locale(pseudo);
        h.size = vec2(1280.0, 800.0);
        h.app.state.open_modal = Some(ActiveModal::ShortcutsAndTriggers);
        let session = h.backend.snapshot().session_revision;
        h.app.automation.sync_session(session);
        h.ctx.set_zoom_factor(zoom);

        let tabs = with_locale(locale, pseudo, || {
            [
                (
                    AutomationTab::Macros,
                    tr(Message::MacrosTabTitle).to_owned(),
                ),
                (
                    AutomationTab::Shortcuts,
                    tr(Message::MacrosTabShortcuts).to_owned(),
                ),
                (
                    AutomationTab::Activators,
                    tr(Message::MacrosTabActivators).to_owned(),
                ),
                (
                    AutomationTab::MidiOsc,
                    tr(Message::MacrosTabMidiOsc).to_owned(),
                ),
            ]
        });

        // Run two warm-up frames so egui lays out the newly opened modal.
        for _ in 0..2 {
            with_locale(locale, pseudo, || scaled_frame(&mut h, scale, vec![]));
        }

        // Real pointer click hit-testing across all 4 tabs.
        for (expected_tab, label) in &tabs {
            let rect = h
                .output
                .shapes
                .iter()
                .rev()
                .find_map(|item| visible_text(&item.shape, label))
                .unwrap_or_else(|| {
                    panic!("locale {locale:?} pseudo={pseudo} dpi={scale} zoom={zoom}: missing {label:?}")
                });
            let pos = rect.center();
            with_locale(locale, pseudo, || {
                scaled_frame(&mut h, scale, vec![Event::PointerMoved(pos)]);
                for pressed in [true, false] {
                    scaled_frame(
                        &mut h,
                        scale,
                        vec![
                            Event::PointerMoved(pos),
                            Event::PointerButton {
                                pos,
                                button: PointerButton::Primary,
                                pressed,
                                modifiers: Modifiers::NONE,
                            },
                        ],
                    );
                }
                scaled_frame(&mut h, scale, vec![]);
            });
            assert_eq!(
                h.app.automation.tab, *expected_tab,
                "locale {locale:?} pseudo={pseudo}: clicking {label:?} did not activate {expected_tab:?}"
            );
        }

        // M7: Slot(1000) must survive editing without clamping down to 999.
        h.app.automation.tab = AutomationTab::Shortcuts;
        let slot_1000 = SlotNumber::new(1000).unwrap();
        h.app.automation.shortcut_edit = Some(PersistedShortcutRule {
            id: uuid::Uuid::new_v4(),
            title: "High Slot".into(),
            enabled: true,
            trigger: PersistedTriggerSource::Keyboard {
                key: "F1".into(),
                modifiers: PersistedKeyModifiers::default(),
                global: false,
            },
            action: PersistedShortcutAction {
                function: "CutDirect".into(),
                target: Some(InputTarget::Slot(slot_1000)),
                value: String::new(),
                duration_ms: 0,
                selected_name: None,
                selected_index: None,
                mix: MixId::Main,
                channel: None,
                delay_ms: 0,
            },
        });
        with_locale(locale, pseudo, || scaled_frame(&mut h, scale, vec![]));
        assert_eq!(
            h.app
                .automation
                .shortcut_edit
                .as_ref()
                .and_then(|r| r.action.target.clone()),
            Some(InputTarget::Slot(slot_1000)),
            "locale {locale:?}: InputTarget::Slot(1000) must not be clamped"
        );

        // NEW-M3: Session change clears stale drafts.
        h.app.automation.sync_session(session + 1);
        assert!(h.app.automation.shortcut_edit.is_none());
        assert!(h.app.automation.macro_edit.is_none());
        assert!(h.app.automation.activator_edit.is_none());
        assert!(h.app.automation.midi_osc_draft.is_none());
    }
}

#[test]
fn input_dsp_modal_fits_eq_curve_without_clipping_and_localizes_labels() {
    use crate::InputSettingsTab;

    let mut h = Harness::new(1);
    h.size = vec2(1280.0, 800.0);
    h.app.set_locale(Locale::PtBr);
    let input_id = h.backend.snapshot().inputs[0].id;
    h.app.state.open_modal = Some(ActiveModal::InputSettings {
        input_id,
        tab: InputSettingsTab::AudioDsp,
    });
    for _ in 0..2 {
        scaled_frame(&mut h, 1.0, vec![]);
    }
    let eq_bottom_tick = h
        .output
        .shapes
        .iter()
        .rev()
        .find_map(|item| {
            let rect = visible_text(&item.shape, "20000")?;
            (rect.bottom() <= item.clip_rect.bottom() && rect.bottom() <= 800.0).then_some(rect)
        })
        .expect("EQ curve bottom frequency axis ('20000') must be unclipped on initial open");
    assert!(eq_bottom_tick.top() > 0.0);
    let gate_pt = with_locale(Locale::PtBr, false, || {
        tr(Message::PanelSettingsGate).to_owned()
    });
    assert!(
        !gate_pt.eq_ignore_ascii_case("Gate"),
        "pt-BR gate label must be localized, got {gate_pt:?}"
    );
    let atten_pt = with_locale(Locale::PtBr, false, || {
        tr(Message::DspAttenuation).to_owned()
    });
    assert!(
        !atten_pt.to_ascii_lowercase().contains("sidechain"),
        "pt-BR attenuation label must not contain English 'sidechain', got {atten_pt:?}"
    );
}

#[test]
fn mixer_header_displays_true_peak_and_keeps_silence_neutral() {
    use crate::dialogs::audio_dsp::{lufs_color, true_peak_color};
    use crate::palette::{METER_GREEN, METER_RED, METER_YELLOW, TEXT_SECONDARY};
    use openmix_core::{AudioMeterFrame, LoudnessReading, LoudnessTargetConfig};

    let target = LoudnessTargetConfig::default();
    assert_eq!(lufs_color(-120.0, target), TEXT_SECONDARY);
    assert_eq!(true_peak_color(-120.0, target), TEXT_SECONDARY);
    assert_eq!(lufs_color(target.target_lufs, target), METER_GREEN);
    assert_eq!(lufs_color(target.target_lufs - 3.0, target), METER_YELLOW);
    assert_eq!(lufs_color(target.target_lufs + 3.0, target), METER_RED);
    assert_eq!(
        true_peak_color(target.true_peak_ceiling_dbtp - 2.0, target),
        METER_GREEN
    );
    assert_eq!(
        true_peak_color(target.true_peak_ceiling_dbtp + 0.5, target),
        METER_RED
    );

    let mut h = Harness::new(1);
    h.size = vec2(1280.0, 800.0);
    h.app.set_locale(Locale::PtBr);
    *h.backend.meters.lock().unwrap() = AudioMeterFrame {
        master_loudness: LoudnessReading {
            momentary_lufs: -18.5,
            short_term_lufs: -18.5,
            integrated_lufs: -19.2,
            true_peak_dbtp: -2.4,
        },
        ..AudioMeterFrame::default()
    };
    for _ in 0..2 {
        scaled_frame(&mut h, 1.0, vec![]);
    }
    assert!(
        h.output
            .shapes
            .iter()
            .any(|item| visible_text(&item.shape, "-18,5 LUFS").is_some()),
        "Desktop mixer header must display LUFS"
    );
    assert!(
        h.output
            .shapes
            .iter()
            .any(|item| visible_text(&item.shape, "-2,4 dBTP").is_some()),
        "Desktop mixer header must display True-Peak dBTP"
    );
}

#[test]
fn macro_function_picker_keeps_popup_open_and_initial_preset_propagates() {
    use crate::dialogs::AutomationTab;
    use openmix_core::{InputCategory, MacroDefinition, MacroStep, MacroStepKind};

    let mut mock = MockUiBackend::new(1);
    mock.function_names = vec!["CutDirect".into(), "Fade".into(), "SetVolume".into()];
    mock.initial_preset_name = Some("qa-r16".into());
    mock.initial_preset_path = Some(PathBuf::from("I:/OpenMix/qa-r16.openmix.json"));
    let backend = Arc::new(mock);
    let app = StudioApp::new(backend.clone());
    assert_eq!(app.preset_name.as_deref(), Some("qa-r16"));
    assert_eq!(
        app.state.active_preset_path.as_deref(),
        Some(std::path::Path::new("I:/OpenMix/qa-r16.openmix.json"))
    );

    // Blank initial_preset_name falls back to the preset file stem.
    let mut blank_mock = MockUiBackend::new(0);
    blank_mock.initial_preset_name = Some("   ".into());
    blank_mock.initial_preset_path = Some(PathBuf::from("I:/OpenMix/fallback-show.openmix.json"));
    let fallback_app = StudioApp::new(Arc::new(blank_mock));
    assert_eq!(
        fallback_app.preset_name.as_deref(),
        Some("fallback-show.openmix")
    );

    let mut picker_h = Harness {
        backend,
        app,
        ctx: egui::Context::default(),
        textures: MockTextureRegistry::default(),
        size: vec2(1280.0, 800.0),
        time: 0.0,
        output: egui::FullOutput::default(),
    };
    picker_h.app.set_locale(Locale::PtBr);
    picker_h.app.state.open_modal = Some(ActiveModal::ShortcutsAndTriggers);
    let session = picker_h.backend.snapshot().session_revision;
    picker_h.app.automation.sync_session(session);
    picker_h.app.automation.tab = AutomationTab::Macros;
    picker_h.app.automation.macro_edit = Some(MacroDefinition {
        id: uuid::Uuid::new_v4(),
        name: "Abertura QA".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![MacroStep {
            enabled: true,
            label: String::new(),
            continue_on_error: false,
            kind: MacroStepKind::Function {
                function: "CutDirect".into(),
                target: None,
                value: String::new(),
                duration_ms: 0,
                selected_name: None,
                selected_index: None,
                mix: openmix_core::MixId::Main,
                channel: None,
            },
        }],
    });
    picker_h.idle();
    picker_h.idle();
    picker_h.click_text("CutDirect");
    picker_h.idle();
    let search_hint = with_locale(Locale::PtBr, false, || {
        tr(Message::MacrosFunctionSearch).to_owned()
    });
    picker_h.click_text(&search_hint);
    picker_h.idle();
    picker_h.click_text("SetVolume");
    picker_h.idle();
    assert!(
        !picker_h.texts().iter().any(|(t, _)| t == &search_hint),
        "selecting a function must close the ComboBox popup"
    );
    let selected_fn = picker_h
        .app
        .automation
        .macro_edit
        .as_ref()
        .and_then(|m| m.steps.first())
        .and_then(|s| match &s.kind {
            MacroStepKind::Function { function, .. } => Some(function.as_str()),
            MacroStepKind::Wait { .. } => None,
        });
    assert_eq!(selected_fn, Some("SetVolume"));
}
