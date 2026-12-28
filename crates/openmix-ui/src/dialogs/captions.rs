use egui::Ui;
use openmix_core::{
    AudioBusId, CaptionAlignment, CaptionAudioSource, CaptionPosition, CaptionSidecarFormat,
    CaptionSourceMode, ClosedCaptionMode, CoreCommand, StudioSnapshot,
};
use openmix_core::{CaptionConfig, CaptionSttStatus};
use openmix_i18n::Message as M;

use crate::app::StudioApp;
use crate::backend::FileDialogKind;
use crate::i18n::tr;

fn valid_config(config: &CaptionConfig, snapshot: &StudioSnapshot) -> bool {
    config
        .validate(|id| {
            snapshot
                .inputs
                .iter()
                .any(|input| input.id == id)
                .then_some(())
                .ok_or(openmix_core::CoreError::InputNotFound(id))
        })
        .is_ok()
}

#[test]
fn rejects_missing_caption_input() {
    let snapshot =
        openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default()).snapshot();
    let config = CaptionConfig {
        audio_source: CaptionAudioSource::Input(openmix_core::InputId::new()),
        ..Default::default()
    };
    assert!(!valid_config(&config, &snapshot));
    assert!(valid_config(&CaptionConfig::default(), &snapshot));
}

impl StudioApp {
    pub(crate) fn captions_panel(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        self.caption_composer(ui, snapshot);
        ui.separator();
        let config = self
            .caption_draft
            .get_or_insert_with(|| snapshot.captions.config.clone());
        ui.checkbox(&mut config.enabled, tr(M::CaptionsEnabled));
        ui.checkbox(&mut config.open_captions_enabled, tr(M::CaptionsOpen));
        ui.checkbox(&mut config.open_captions_vertical, tr(M::CaptionsVertical));
        ui.checkbox(&mut config.closed_captions_enabled, tr(M::CaptionsClosed));
        let mut picker = None;
        ui.collapsing(tr(M::CaptionsSource), |ui| {
            picker = source(ui, config, snapshot);
        });
        ui.collapsing(tr(M::CaptionsStyle), |ui| style(ui, config));
        ui.collapsing(tr(M::CaptionsMode), |ui| embedded(ui, config));
        ui.add(
            egui::Slider::new(&mut config.clear_after_ms, 0..=60_000)
                .text(tr(M::CaptionsAutoClear)),
        );
        let valid = valid_config(config, snapshot);
        if !valid {
            ui.label(tr(M::CaptionsInvalid));
        }
        let apply = ui
            .add_enabled(
                valid && *config != snapshot.captions.config,
                egui::Button::new(tr(M::Apply)),
            )
            .clicked()
            .then(|| config.clone());
        if let Some(config) = apply {
            self.core(CoreCommand::SetCaptionConfig { config });
        }
        if let Some(kind) = picker {
            self.request_dialog(kind);
        }
    }
    fn caption_composer(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        ui.heading(tr(M::CaptionsLiveText));
        ui.label(tr(M::CaptionsSpeaker));
        ui.text_edit_singleline(&mut self.caption_speaker);
        let send = ui.text_edit_singleline(&mut self.caption_text).lost_focus()
            && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if (ui.button(tr(M::CaptionsSend)).clicked() || send)
            && !self.caption_text.trim().is_empty()
        {
            let speaker =
                (!self.caption_speaker.trim().is_empty()).then(|| self.caption_speaker.clone());
            let text = std::mem::take(&mut self.caption_text);
            let _ = self.core(CoreCommand::PushCaptionText {
                text,
                is_final: true,
                speaker,
            });
        }
        if ui.button(tr(M::CaptionsClear)).clicked() {
            let _ = self.core(CoreCommand::ClearCaptions);
        }
        ui.separator();
        ui.label(tr(M::CaptionsActiveLines));
        for line in &snapshot.captions.runtime.active_lines {
            ui.monospace(line);
        }
        ui.label(format!(
            "{}: {}",
            tr(M::CaptionsStatus),
            tr(match &snapshot.captions.runtime.stt_status {
                CaptionSttStatus::Idle => M::CaptionsIdle,
                CaptionSttStatus::Listening => M::CaptionsListening,
                CaptionSttStatus::Transcribing => M::CaptionsTranscribing,
                CaptionSttStatus::Error(_) => M::CaptionsError,
            })
        ));
        ui.label(format!(
            "{}: {}",
            tr(M::CaptionsPackets),
            snapshot.captions.runtime.cea608_packets_emitted
        ));
        ui.label(tr(M::CaptionsRecent));
        egui::ScrollArea::vertical()
            .max_height(150.0)
            .show(ui, |ui| {
                for cue in snapshot.captions.runtime.recent_cues.iter().rev() {
                    ui.label(cue.display_text().as_ref());
                }
            });
    }
}

fn source(ui: &mut Ui, c: &mut CaptionConfig, snapshot: &StudioSnapshot) -> Option<FileDialogKind> {
    let mut picker = None;
    ui.horizontal_wrapped(|ui| {
        for (mode, key) in [
            (CaptionSourceMode::LiveText, M::CaptionsSourceLiveText),
            (CaptionSourceMode::LocalHttpStt, M::CaptionsSourceHttp),
            (CaptionSourceMode::LocalCommandStt, M::CaptionsSourceCli),
        ] {
            ui.selectable_value(&mut c.source_mode, mode, tr(key));
        }
    });
    if c.source_mode == CaptionSourceMode::LiveText {
        return None;
    }
    ui.label(tr(M::CaptionsLanguage));
    ui.text_edit_singleline(&mut c.language);
    ui.label(tr(M::CaptionsAudioSource));
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(
            &mut c.audio_source,
            CaptionAudioSource::Master,
            tr(M::CaptionsMaster),
        );
        for bus in AudioBusId::ALL
            .into_iter()
            .filter(|bus| *bus != AudioBusId::Master)
        {
            ui.selectable_value(
                &mut c.audio_source,
                CaptionAudioSource::Bus(bus),
                format!("{} {}", tr(M::CaptionsBus), bus.wire_token()),
            );
        }
        for input in &snapshot.inputs {
            ui.selectable_value(
                &mut c.audio_source,
                CaptionAudioSource::Input(input.id),
                input.title.as_str(),
            );
        }
    });
    if c.source_mode == CaptionSourceMode::LocalHttpStt {
        ui.label(tr(M::CaptionsEndpoint));
        ui.add(egui::TextEdit::singleline(&mut c.stt_endpoint_url).password(true));
        ui.checkbox(&mut c.allow_remote_stt, tr(M::CaptionsAllowRemote));
    } else {
        for (path, key, kind) in [
            (
                &mut c.stt_command_path,
                M::CaptionsCli,
                FileDialogKind::SelectCaptionCli,
            ),
            (
                &mut c.stt_model_path,
                M::CaptionsModel,
                FileDialogKind::SelectCaptionModel,
            ),
        ] {
            ui.label(tr(key));
            ui.horizontal_wrapped(|ui| {
                ui.text_edit_singleline(path);
                if ui.button(tr(M::CaptionsBrowse)).clicked() {
                    picker = Some(kind);
                }
            });
        }
    }
    ui.add(egui::Slider::new(&mut c.vad_threshold_db, -70.0..=-6.0).text(tr(M::CaptionsVad)));
    ui.add(egui::Slider::new(&mut c.chunk_duration_ms, 500..=10_000).text(tr(M::CaptionsChunk)));
    ui.add(egui::Slider::new(&mut c.silence_flush_ms, 150..=3000).text(tr(M::CaptionsSilence)));
    picker
}
fn style(ui: &mut Ui, c: &mut CaptionConfig) {
    let s = &mut c.style;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::CaptionsPosition));
        for (pos, key) in [
            (CaptionPosition::Top, M::CaptionsPositionTop),
            (CaptionPosition::Bottom, M::CaptionsPositionBottom),
            (CaptionPosition::CustomY, M::CaptionsPositionCustom),
        ] {
            ui.selectable_value(&mut s.position, pos, tr(key));
        }
    });
    if s.position == CaptionPosition::CustomY {
        ui.add(
            egui::Slider::new(&mut s.custom_y_pct, 0.05..=0.95).text(tr(M::CaptionsPositionCustom)),
        );
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::CaptionsAlignment));
        for (alignment, key) in [
            (CaptionAlignment::Left, M::CaptionsLeft),
            (CaptionAlignment::Center, M::CaptionsCenter),
            (CaptionAlignment::Right, M::CaptionsRight),
        ] {
            ui.selectable_value(&mut s.alignment, alignment, tr(key));
        }
    });
    ui.add(egui::Slider::new(&mut s.font_size_px, 16..=120).text(tr(M::CaptionsFontSize)));
    ui.add(egui::Slider::new(&mut s.max_lines, 1..=4).text(tr(M::CaptionsMaxLines)));
    ui.add(egui::Slider::new(&mut s.max_chars_per_line, 16..=80).text(tr(M::CaptionsChars)));
    ui.label(tr(M::CaptionsTextColor));
    ui.text_edit_singleline(&mut s.text_color);
    ui.label(tr(M::CaptionsBackground));
    ui.text_edit_singleline(&mut s.background_color);
    ui.add(egui::Slider::new(&mut s.background_opacity, 0.0..=1.0).text(tr(M::CaptionsOpacity)));
    ui.add(egui::Slider::new(&mut s.safe_margin_pct, 0.0..=0.25).text(tr(M::CaptionsMargin)));
}
fn embedded(ui: &mut Ui, c: &mut CaptionConfig) {
    ui.add(egui::Slider::new(&mut c.cea608_channel, 1..=4).text(tr(M::CaptionsChannel)));
    ui.horizontal_wrapped(|ui| {
        for (mode, name) in [
            (ClosedCaptionMode::RollUp2, "Roll-Up 2"),
            (ClosedCaptionMode::RollUp3, "Roll-Up 3"),
            (ClosedCaptionMode::RollUp4, "Roll-Up 4"),
            (ClosedCaptionMode::PopOn, "Pop-On"),
        ] {
            ui.selectable_value(&mut c.cea608_mode, mode, name);
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::CaptionsSidecar));
        for (fmt, name) in [
            (CaptionSidecarFormat::None, tr(M::CaptionsNone)),
            (CaptionSidecarFormat::WebVtt, "WebVTT (.vtt)"),
            (CaptionSidecarFormat::SubRip, "SubRip (.srt)"),
        ] {
            ui.selectable_value(&mut c.sidecar_export, fmt, name);
        }
    });
}
