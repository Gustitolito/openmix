use super::{ApiDispatcher, Resolve, integer};
use crate::{ApiError, auth::validate_sandboxed_path};
use openmix_core::{
    CoreCommand as C, MixId, OutputRoutingSource, PresetFormat, StudioPreset, deserialize_preset,
    serialize_preset,
};
use std::{io::Write, path::Path};

fn active(name: &str, current: bool) -> bool {
    if name.starts_with("StartStop") {
        !current
    } else {
        name.starts_with("Start")
    }
}

pub(super) fn commands(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let name = r.name;
    let state = &r.snapshot.outputs;
    Ok(vec![match name {
        "SetCaptionsEnabled"
        | "ToggleCaptions"
        | "ClearCaptions"
        | "PushCaptionText"
        | "SetDualCanvasEnabled"
        | "ToggleDualCanvas"
        | "SetDualCanvasProgram"
        | "SetDualCanvasSafeArea"
        | "SetMultiviewLayout" => display_command(r)?,
        _ if name.ends_with("Recording") => C::SetRecording {
            active: active(name, state.recording.active),
        },
        _ if name.ends_with("Streaming") => {
            let channel = if r.params.channel.is_empty() {
                match r.value.trim() {
                    "" => None,
                    "0" => Some(1),
                    "1" => Some(2),
                    "2" => Some(3),
                    _ => return Err(ApiError::invalid("Value", "expected stream index 0..=2")),
                }
            } else {
                let n = integer::<u8>(&r.params.channel)?;
                if !(1..=3).contains(&n) {
                    return Err(ApiError::invalid("Channel", "expected 1..=3"));
                }
                Some(n)
            };
            let current = channel.map_or_else(
                || state.streaming.any_active(),
                |n| {
                    state.streaming.channels[usize::from(n - 1)]
                        .status
                        .is_active()
                },
            );
            C::SetStreaming {
                channel,
                active: active(name, current),
            }
        }
        _ if name.ends_with("External") => C::SetExternalOutput {
            active: active(name, state.external.active),
        },
        _ if name.ends_with("IsoRecord") || name.ends_with("MultiCorder") => C::SetIsoRecorder {
            active: active(name, state.iso_recorder.active),
        },
        "Fullscreen" | "FullscreenOn" | "FullscreenOff" => C::SetFullscreen {
            output_index: 1,
            active: super::on_off(name, state.fullscreen.active),
        },
        "Fullscreen2" | "Fullscreen2On" | "Fullscreen2Off" => C::SetFullscreen {
            output_index: 2,
            active: super::on_off(name, state.fullscreen.output_2_active),
        },
        "SetOutputFullscreen" | "SetOutputFullscreen2" => {
            let output_index = if name.ends_with('2') { 2 } else { 1 };
            let source = match r.value.trim().to_ascii_lowercase().as_str() {
                "output" => OutputRoutingSource::Program,
                "preview" => OutputRoutingSource::Preview,
                "verticalprogram" => OutputRoutingSource::VerticalProgram,
                "multiview" => OutputRoutingSource::Multiview,
                "mix2" => OutputRoutingSource::Mix(MixId::Mix2),
                "mix3" => OutputRoutingSource::Mix(MixId::Mix3),
                "mix4" => OutputRoutingSource::Mix(MixId::Mix4),
                "input" => OutputRoutingSource::Input(r.id()?),
                _ => {
                    return Err(ApiError::invalid(
                        "Value",
                        "expected Output, Preview, VerticalProgram, Multiview, Mix2, Mix3, Mix4 or Input",
                    ));
                }
            };
            C::SetFullscreenSource {
                output_index,
                source,
            }
        }
        "StartPlayList" | "StopPlayList" | "SelectPlayList" => C::SetPlaylistActive {
            active: if name == "SelectPlayList" {
                state.playlist.active
            } else {
                name == "StartPlayList"
            },
            playlist_name: (!r.value.is_empty()).then(|| r.value.into()),
        },
        "NextPlayListEntry" => C::SetSessionPlaylistIndex {
            index: state.playlist.current_item_index.saturating_add(1),
        },
        "PreviousPlayListEntry" => C::SetSessionPlaylistIndex {
            index: state.playlist.current_item_index.saturating_sub(1),
        },
        _ => unreachable!(),
    }])
}

fn display_command(r: &Resolve<'_>) -> Result<C, ApiError> {
    let state = &r.snapshot.outputs;
    Ok(match r.name {
        "SetMultiviewLayout" => {
            let layout = openmix_core::MultiviewLayout::ALL
                .into_iter()
                .find(|layout| format!("{layout:?}").eq_ignore_ascii_case(r.value.trim()))
                .ok_or_else(|| ApiError::invalid("Value", "expected a MultiView layout name"))?;
            C::SetMultiviewLayout { layout }
        }

        "SetCaptionsEnabled" => C::SetCaptionsEnabled {
            enabled: enabled_value(r.value)?,
        },
        "ToggleCaptions" => C::SetCaptionsEnabled {
            enabled: !r.snapshot.captions.config.enabled,
        },
        "ClearCaptions" => C::ClearCaptions,
        "PushCaptionText" => C::PushCaptionText {
            text: r.value.to_owned(),
            is_final: true,
            speaker: Some(r.params.selected_name.clone()),
        },
        "SetDualCanvasEnabled" => C::SetDualCanvasEnabled {
            enabled: enabled_value(r.value)?,
        },
        "ToggleDualCanvas" => C::SetDualCanvasEnabled {
            enabled: !state.dual_canvas.enabled,
        },
        "SetDualCanvasProgram" => C::SetDualCanvasProgram {
            input: if r.params.input.trim().is_empty() {
                None
            } else {
                Some(r.id()?)
            },
        },
        "SetDualCanvasSafeArea" => C::SetDualCanvasSafeArea {
            safe_area: serde_json::from_value(serde_json::Value::String(r.value.trim().into()))
                .map_err(|_| {
                    ApiError::invalid(
                        "Value",
                        "expected None, Reels, TikTok, Shorts or Broadcast9x16",
                    )
                })?,
        },
        _ => unreachable!(),
    })
}

fn format(path: &Path) -> Result<PresetFormat, ApiError> {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if filename.ends_with(".omx.json") {
        Ok(PresetFormat::Json)
    } else if filename.ends_with(".omx.toml") {
        Ok(PresetFormat::Toml)
    } else {
        Err(ApiError::invalid(
            "Value",
            "expected a .omx.json or .omx.toml path",
        ))
    }
}

impl ApiDispatcher {
    pub(super) async fn file_action(&self, r: &Resolve<'_>) -> Result<Option<C>, ApiError> {
        let raw = r.value.to_owned();
        let sandbox = self.sandbox.clone();
        match r.name {
            "OpenPreset" | "SavePreset" => {
                let snapshot = r.snapshot.clone();
                let save = r.name == "SavePreset";
                let command = tokio::task::spawn_blocking(move || {
                    let path = validate_sandboxed_path(&raw, sandbox.as_deref())?;
                    let format = format(&path)?;
                    if !save {
                        let preset = deserialize_preset(&std::fs::read_to_string(path)?, format)?;
                        return Ok::<_, ApiError>(C::LoadPreset {
                            preset: Box::new(preset),
                        });
                    }
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Untitled")
                        .trim_end_matches(".omx");
                    let preset = StudioPreset::from_snapshot(&snapshot, name, "");
                    let contents = serialize_preset(&preset, format)?;
                    let parent = path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
                    temp.write_all(contents.as_bytes())?;
                    temp.as_file().sync_all()?;
                    temp.persist(&path).map_err(|e| e.error)?;
                    Ok(C::MarkPresetSavedAt {
                        revision: snapshot.revision,
                    })
                })
                .await
                .map_err(|e| ApiError::Io(e.to_string()))??;
                Ok(Some(command))
            }
            _ => {
                let path = tokio::task::spawn_blocking(move || {
                    validate_sandboxed_path(&raw, sandbox.as_deref())
                })
                .await
                .map_err(|e| ApiError::Io(e.to_string()))??;
                let capture = self.capture.as_ref().ok_or_else(|| {
                    ApiError::Unsupported("snapshot capture sink is unavailable".into())
                })?;
                if r.name == "SnapshotInput" {
                    capture.capture_input(r.id()?, &path).await
                } else {
                    capture.capture_program(&path).await
                }
                .map_err(ApiError::Io)?;
                Ok(None)
            }
        }
    }
}

fn enabled_value(value: &str) -> Result<bool, ApiError> {
    Ok(match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" => true,
        "false" | "0" | "off" => false,
        _ => return Err(ApiError::invalid("Value", "expected a boolean")),
    })
}
