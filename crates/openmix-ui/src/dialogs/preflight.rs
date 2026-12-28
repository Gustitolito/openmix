use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use egui::{Color32, Ui};
use openmix_core::{
    StudioSnapshot,
    preflight::{
        Check, CheckCode, CheckTarget, Freshness, MediaTarget, ProtectedRoute, RelinkError,
        Severity,
    },
};
use openmix_i18n::Message as M;

use crate::{
    FileDialogKind, PreflightView, RelinkMatch, RelinkSelection, RelinkUpdate, StudioApp,
    i18n::{format, tr},
};

#[derive(Debug, Default)]
pub(crate) struct PreflightPanel {
    generation: Option<u64>,
    selected: BTreeMap<MediaTarget, PathBuf>,
}

impl StudioApp {
    pub(crate) fn preflight_panel(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let view = self.backend.preflight();
        let update = self.backend.relink_update();
        let pending = view.assessment.freshness == Freshness::Pending
            || matches!(update, RelinkUpdate::Pending);
        if pending {
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!pending, egui::Button::new(tr(M::PreflightRefresh)))
                .clicked()
            {
                self.backend.dismiss_relink();
                self.backend.refresh_preflight();
            }
            if ui
                .add_enabled(
                    !pending && !view.media.is_empty(),
                    egui::Button::new(tr(M::PreflightFindFolder)),
                )
                .clicked()
            {
                self.preflight_panel.generation = None;
                self.request_dialog(FileDialogKind::RelinkMedia {
                    target: None,
                    directory: true,
                    generation: view.generation,
                });
            }
            ui.label(tr(freshness(view.assessment.freshness)));
            if let Some(revision) = view.assessment.revision {
                ui.weak(format(
                    M::PreflightRevision,
                    &[("revision", &revision.to_string())],
                ));
            }
        });

        match update {
            RelinkUpdate::Pending => {
                ui.spinner();
                ui.label(tr(M::PreflightValidating));
            }
            RelinkUpdate::Preview {
                generation,
                matches,
            } => {
                if generation != view.generation || view.assessment.freshness != Freshness::Fresh {
                    ui.colored_label(Color32::YELLOW, tr(M::PreflightRelinkStale));
                    self.backend.dismiss_relink();
                } else {
                    self.folder_preview(ui, generation, &matches);
                }
            }
            RelinkUpdate::Applied => {
                ui.label(tr(M::PreflightApplied));
            }
            RelinkUpdate::Failed(error) => {
                ui.colored_label(Color32::LIGHT_RED, tr(relink_error(error)));
            }
            RelinkUpdate::Idle => {}
        }
        ui.separator();
        self.readiness_checks(ui, snapshot, &view, pending);
    }

    fn readiness_checks(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        view: &PreflightView,
        pending: bool,
    ) {
        let mut issues = view.media.iter().peekable();
        for (index, check) in view.assessment.checks.iter().enumerate() {
            let issue = issues.next_if(|issue| issue.check_index == index);
            ui.horizontal_wrapped(|ui| {
                let color = match check.severity {
                    Severity::Pass => Color32::LIGHT_GREEN,
                    Severity::Warning => Color32::YELLOW,
                    Severity::Error => Color32::LIGHT_RED,
                    Severity::Unknown => Color32::GRAY,
                };
                ui.colored_label(color, tr(check_message(check.code)));
                ui.strong(tr(target_message(check.target)));
                if !check.details.cameras.is_empty() {
                    for camera in &check.details.cameras {
                        ui.weak(format!("#{camera}"));
                    }
                } else if let Some(channel) = check.details.channel {
                    ui.weak(format!("#{channel}"));
                }
                if let Some(input) = check.item_id.and_then(|id| snapshot.input_by_id(id)) {
                    ui.label(&input.title);
                }
                if let Some(cue) = check
                    .details
                    .cue_id
                    .and_then(|id| snapshot.rundown.cue_by_id(id))
                {
                    ui.label(&cue.title);
                }
                details(ui, check);
                if let Some(directory) = &check.details.directory {
                    ui.label(directory.display().to_string());
                }
                if let Some(issue) = issue {
                    ui.label(issue.path.display().to_string());
                    if ui
                        .add_enabled(!pending, egui::Button::new(tr(M::PreflightRelink)))
                        .clicked()
                    {
                        self.request_dialog(FileDialogKind::RelinkMedia {
                            target: Some(issue.target.clone()),
                            directory: issue.directory,
                            generation: view.generation,
                        });
                    }
                }
            });
        }
    }

    fn folder_preview(&mut self, ui: &mut Ui, generation: u64, matches: &[RelinkMatch]) {
        if self.preflight_panel.generation != Some(generation) {
            self.preflight_panel.generation = Some(generation);
            self.preflight_panel.selected = matches
                .iter()
                .filter_map(|item| {
                    if let [only] = item.candidates.as_ref() {
                        Some((item.target.clone(), only.clone()))
                    } else {
                        None
                    }
                })
                .collect();
        }
        ui.group(|ui| {
            ui.heading(tr(M::PreflightFolderPreview));
            if matches.is_empty() {
                ui.label(tr(M::PreflightNoMatches));
            }
            let selected = &mut self.preflight_panel.selected;
            for item in matches {
                ui.vertical(|ui| {
                    ui.label(item.original.display().to_string());
                    let mut choice = selected.get(&item.target).cloned();
                    egui::ComboBox::from_id_salt(("preflight match", &item.target))
                        .selected_text(choice.as_ref().map_or_else(
                            || {
                                tr(if item.candidates.len() > 1 {
                                    M::PreflightChooseMatch
                                } else {
                                    M::PreflightSkip
                                })
                                .to_owned()
                            },
                            |path| path.display().to_string(),
                        ))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut choice, None, tr(M::PreflightSkip));
                            for path in item.candidates.iter() {
                                ui.selectable_value(
                                    &mut choice,
                                    Some(path.clone()),
                                    path.display().to_string(),
                                );
                            }
                        });
                    if let Some(path) = choice {
                        selected.insert(item.target.clone(), path);
                    } else {
                        selected.remove(&item.target);
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !selected.is_empty(),
                        egui::Button::new(tr(M::PreflightApplyMatches)),
                    )
                    .clicked()
                {
                    let replacements = std::mem::take(selected).into_iter().collect();
                    self.backend.apply_relink(RelinkSelection {
                        generation,
                        replacements,
                    });
                    self.preflight_panel.generation = None;
                }
                if ui.button(tr(M::PreflightDismiss)).clicked() {
                    self.backend.dismiss_relink();
                    self.preflight_panel.generation = None;
                }
            });
        });
    }
}

fn details(ui: &mut Ui, check: &Check) {
    if let Some(bus) = check.details.audio_bus {
        ui.label(crate::mixer::bus_name(bus));
    }
    if let Some(bytes) = check.details.available_bytes {
        ui.label(format(
            M::PreflightAvailableSpace,
            &[("mib", &(bytes / (1024 * 1024)).to_string())],
        ));
    }
    if let (Some(codec), Some(preference)) = (check.details.codec, check.details.preferred_encoder)
    {
        ui.label(format!("{codec:?} · {preference:?}"));
        if let Some(listed) = check.details.listed_encoder {
            ui.weak(format(
                M::PreflightListedEncoder,
                &[("encoder", &format!("{listed:?}"))],
            ));
        }
        if check.details.software_fallback_listed == Some(true) {
            ui.weak(tr(M::PreflightSoftwareFallback));
        }
    }
    if let Some(protocol) = check.details.protocol {
        use openmix_core::StreamProtocol as P;
        ui.weak(match protocol {
            P::Srt => "SRT",
            P::Rtmp => "RTMP",
            P::Rtsp => "RTSP",
            P::HttpHls => "HLS",
            P::Ndi => "NDI",
            P::WebRtc => "WebRTC",
            P::Sdi => "SDI",
            P::Custom => "Custom",
            P::Omt => "OMT",
        });
    }
    if let Some(origin) = check.details.tool_origin {
        use openmix_core::preflight::ToolOrigin as O;
        ui.weak(tr(match origin {
            O::Bundled => M::PreflightBundled,
            O::Override => M::PreflightOverride,
            O::SearchPath => M::PreflightSearchPath,
        }));
    }
}

const fn freshness(state: Freshness) -> M {
    match state {
        Freshness::Unchecked => M::PreflightUnchecked,
        Freshness::Pending => M::PreflightPending,
        Freshness::Fresh => M::PreflightCurrent,
        Freshness::Stale => M::PreflightStale,
        Freshness::TimedOut => M::PreflightTimeout,
    }
}

const fn check_message(code: CheckCode) -> M {
    use CheckCode as C;
    match code {
        C::MediaReadable => M::PreflightMediaReadable,
        C::MediaMissing => M::PreflightMediaMissing,
        C::MediaInaccessible => M::PreflightMediaInaccessible,
        C::MediaUnsupported => M::PreflightMediaUnsupported,
        C::MediaUnchecked => M::PreflightMediaUnchecked,
        C::MediaTrimStale => M::TrimStale,
        C::DevicePresent => M::PreflightDevicePresent,
        C::DeviceMissing => M::PreflightDeviceMissing,
        C::DeviceBusy => M::PreflightDeviceBusy,
        C::DevicePermissionDenied => M::PreflightDevicePermission,
        C::DeviceUnknown => M::PreflightDeviceUnknown,
        C::AudioBusAvailable => M::PreflightAudioBusAvailable,
        C::CaptionSttUnavailable => M::CaptionSttUnavailable,
        C::DualCanvasDisabledForRoute => M::DualCanvasDisabledForRoute,
        C::AudioBusUnavailable => M::PreflightAudioBusUnavailable,
        C::DestinationWritable => M::PreflightDiskWritable,
        C::DestinationInaccessible => M::PreflightDiskInaccessible,
        C::DiskLow => M::PreflightDiskLow,
        C::DiskInsufficient => M::PreflightDiskInsufficient,
        C::DiskUnknown => M::PreflightDiskUnknown,
        C::ToolAvailable => M::PreflightToolAvailable,
        C::ToolUnavailable => M::PreflightToolUnavailable,
        C::EncoderUnavailable => M::PreflightEncoderUnavailable,
        C::EncoderHeadroomUnknown => M::PreflightEncoderUnknown,
        C::RundownTargetMissing => M::RunFault,
        C::MediaPluginUnavailable => M::PreflightPluginUnavailable,
    }
}

const fn target_message(target: CheckTarget) -> M {
    use CheckTarget as T;
    match target {
        T::InputMedia => M::PreflightInputMedia,
        T::PlaylistEntry => M::PreflightPlaylistEntry,
        T::Stinger => M::PreflightStinger,
        T::TitleTemplate => M::PreflightTitleTemplate,
        T::TitleImage => M::PreflightTitleImage,
        T::VideoCapture => M::PreflightVideoCapture,
        T::AudioCapture => M::PreflightAudioCapture,
        T::ProgramRecording => M::PreflightProgramRecording,
        T::DualRecording => M::PreflightDualRecording,
        T::IsoRecording => M::PreflightIsoRecording,
        T::ExternalOutput => M::External,
        T::Stream => M::PreflightStream,
        T::Ffmpeg => M::PreflightFfmpeg,
        T::Ffprobe => M::PreflightFfprobe,
        T::RundownCue => M::RunCue,
        T::ReplayStorage => M::PreflightReplayStorage,
        T::Captions => M::CaptionsTitle,
        T::Plugin => M::PreflightPlugin,
    }
}

const fn relink_error(error: RelinkError) -> M {
    use ProtectedRoute as P;
    match error {
        RelinkError::Stale => M::PreflightRelinkStale,
        RelinkError::InvalidReplacement => M::PreflightInvalidReplacement,
        RelinkError::Busy => M::PreflightBusy,
        RelinkError::TimedOut => M::PreflightRelinkTimeout,
        RelinkError::Protected(route) => match route {
            P::ProgramTransitionOrOverlay => M::PreflightClearProgram,
            P::Recording => M::PreflightClearRecording,
            P::Streaming => M::PreflightClearStreaming,
            P::Iso => M::PreflightClearIso,
            P::Replay => M::PreflightClearReplay,
            P::External => M::PreflightClearExternal,
            P::VirtualCamera => M::PreflightClearCamera,
            P::Fullscreen => M::PreflightClearFullscreen,
        },
    }
}
