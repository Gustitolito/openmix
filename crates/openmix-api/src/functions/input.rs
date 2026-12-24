use super::{Resolve, integer, resolve_input};
use crate::{ApiError, http::query::parse_hex_rgba};
use openmix_core::{
    CoreCommand as C, FrameRate, InputCategory, InputSourceConfig as Source, SlotNumber,
    TestPatternKind,
};

pub(super) fn commands(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let mix = r.mix;
    match r.name {
        "PreviewInput" => {
            return Ok(vec![C::SetPreview {
                mix,
                input: r.id()?,
            }]);
        }
        "ActiveInput" => {
            return Ok(vec![C::CutDirect {
                mix,
                input: r.id()?,
            }]);
        }
        "PreviewInputNext" | "PreviewInputPrevious" => {
            let rack = &r.snapshot.inputs;
            let Some(last) = rack.len().checked_sub(1) else {
                return Err(ApiError::EmptyPreview);
            };
            let position = r
                .snapshot
                .mix(mix)
                .preview
                .and_then(|id| r.snapshot.input_index(id));
            let index = if r.name == "PreviewInputNext" {
                position.filter(|i| *i < last).map_or(0, |i| i + 1)
            } else {
                position.and_then(|i| i.checked_sub(1)).unwrap_or(last)
            };
            return Ok(vec![C::SetPreview {
                mix,
                input: rack[index].id,
            }]);
        }
        "NextCue" => return Ok(vec![C::NextCue { input: r.id()? }]),
        "PreviousCue" => return Ok(vec![C::PreviousCue { input: r.id()? }]),
        "JumpToCue" => {
            return Ok(vec![C::JumpToCue {
                input: r.id()?,
                cue: openmix_core::CueId(
                    r.value
                        .trim()
                        .parse()
                        .map_err(|_| ApiError::invalid("Value", "expected cue UUID"))?,
                ),
            }]);
        }
        "AddInput" => return Ok(vec![add_source(r)?]),
        _ => {}
    }
    playback(r)
}

fn playback(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let record = r.record()?;
    let id = record.id;
    let p = &record.playback;
    Ok(vec![match r.name {
        "Play" => C::PlayInput { id },
        "Pause" => C::PauseInput { id },
        "PlayPause" => C::PlayPauseInput { id },
        "Restart" => C::RestartInput { id },
        "SetPosition" => C::SeekInput {
            id,
            position_ms: seek(r.value, p.position_ms)?,
        },
        "LoopOn" | "LoopOff" => C::SetInputLoop {
            id,
            enabled: r.name == "LoopOn",
        },
        "SetRate" => C::SetInputPlaybackRate {
            id,
            rate: r.number()?,
        },
        "MarkIn" | "MarkOut" | "MarkReset" | "MarkResetIn" | "MarkResetOut" => {
            C::SetInputMarkPoints {
                id,
                mark_in_ms: match r.name {
                    "MarkIn" => Some(p.position_ms),
                    "MarkReset" | "MarkResetIn" => None,
                    _ => p.mark_in_ms,
                },
                mark_out_ms: match r.name {
                    "MarkOut" => Some(p.position_ms),
                    "MarkReset" | "MarkResetOut" => None,
                    _ => p.mark_out_ms,
                },
            }
        }
        "RemoveInput" => C::RemoveInput { id },
        "MoveInput" => C::ReorderInput {
            id,
            new_slot: SlotNumber::new(integer(r.value)?)
                .ok_or_else(|| ApiError::invalid("Value", "expected a positive slot"))?,
        },
        "SetInputName" => C::RenameInput {
            id,
            title: r.value.into(),
            short_title: None,
        },
        "CreateVirtualInput" => add(
            format!("{} (Virtual)", record.title),
            Source::Virtual { source_input: id },
        ),
        "ResetInput" => return Ok(reset(id)),
        "NextItem" | "PreviousItem" | "SelectIndex" => {
            let Source::Playlist { items, .. } = &record.source else {
                return Err(openmix_core::CoreError::NotAPlaylistInput(id).into());
            };
            let index = match r.name {
                "SelectIndex" => integer::<usize>(r.value)?
                    .checked_sub(1)
                    .ok_or_else(|| ApiError::invalid("Value", "expected a 1-based index"))?,
                "NextItem" => p
                    .active_playlist_index
                    .and_then(|i| (i + 1 < items.len()).then_some(i + 1))
                    .unwrap_or(0),
                _ => p
                    .active_playlist_index
                    .and_then(|i| i.checked_sub(1))
                    .unwrap_or(items.len().saturating_sub(1)),
            };
            C::SelectPlaylistItem { id, index }
        }
        name if name.starts_with("Auto") => {
            let enabled = name.ends_with("On");
            C::SetInputAutoPlayback {
                id,
                auto_play: if name.starts_with("AutoPlay") {
                    enabled
                } else {
                    p.auto_play_on_transition
                },
                auto_restart: if name.starts_with("AutoRestart") {
                    enabled
                } else {
                    p.auto_restart_on_transition
                },
                auto_pause_out: if name.starts_with("AutoPause") {
                    enabled
                } else {
                    p.auto_pause_on_transition_out
                },
            }
        }
        _ => unreachable!(),
    }])
}

fn seek(raw: &str, current: u64) -> Result<u64, ApiError> {
    let raw = raw.trim();
    if let Some(delta) = raw.strip_prefix("+=") {
        Ok(current.saturating_add(integer(delta)?))
    } else if let Some(delta) = raw.strip_prefix("-=") {
        Ok(current.saturating_sub(integer(delta)?))
    } else {
        integer(raw)
    }
}

fn add(title: String, source: Source) -> C {
    C::AddInput {
        id: None,
        title,
        short_title: None,
        category: InputCategory::None,
        source,
        insert_at: None,
        auto_assign_bus: true,
    }
}

fn add_source(r: &Resolve<'_>) -> Result<C, ApiError> {
    let (kind, arg) = r.value.split_once('|').unwrap_or((r.value, ""));
    let arg = arg.trim();
    let path = || arg.to_owned();
    let source = match kind.trim().to_ascii_lowercase().as_str() {
        "blank" => Source::Blank,
        "video" | "videofile" => Source::VideoFile { path: path() },
        "image" => Source::Image { path: path() },
        "imagesequence" => Source::ImageSequence {
            directory: path(),
            fps: r.snapshot.production.frame_rate,
        },
        "audio" | "audiofile" => Source::AudioFile { path: path() },
        "audiodevice" => Source::AudioDevice {
            device_id: path(),
            channels: 2,
            sample_rate_hz: None,
            loopback: false,
            app_audio: None,
        },
        "capture" | "capturedevice" => Source::CaptureDevice {
            device_id: path(),
            width: None,
            height: None,
            fps: None::<FrameRate>,
            pixel_format: None,
        },
        "screen" | "screencapture" => Source::ScreenCapture {
            target: openmix_core::ScreenCaptureTarget::Display(integer(arg)?),
            capture_cursor: true,
        },
        "title" => Source::Title {
            template_path: path(),
        },
        "playlist" => Source::Playlist {
            items: serde_json::from_str(arg)
                .map_err(|e| ApiError::invalid("Value", &e.to_string()))?,
            shuffle: false,
        },
        "virtual" => Source::Virtual {
            source_input: resolve_input(r.snapshot, r.mix, arg)?,
        },
        "mix" => Source::Mix {
            mix: openmix_core::MixId::try_from(integer::<u8>(arg)?)?,
        },
        "color" | "colour" => Source::Color {
            rgba: parse_hex_rgba(arg)?,
        },
        "testpattern" => Source::TestPattern {
            pattern: pattern(arg)?,
            animated: false,
        },
        "networkstream" => {
            let protocol = match arg
                .split_once("://")
                .map(|(protocol, _)| protocol.to_ascii_lowercase())
                .as_deref()
            {
                Some("srt") => openmix_core::StreamProtocol::Srt,
                Some("rtmp" | "rtmps") => openmix_core::StreamProtocol::Rtmp,
                Some("rtsp" | "rtsps") => openmix_core::StreamProtocol::Rtsp,
                Some("http" | "https") => openmix_core::StreamProtocol::HttpHls,
                Some("ndi") => openmix_core::StreamProtocol::Ndi,
                Some("webrtc") => openmix_core::StreamProtocol::WebRtc,
                Some("omt") => openmix_core::StreamProtocol::Omt,
                _ => return Err(ApiError::invalid("Value", "unknown stream protocol")),
            };
            Source::NetworkStream {
                protocol,
                url: path(),
                latency_ms: 0,
            }
        }
        _ => return Err(ApiError::invalid("Value", "unknown input type")),
    };
    let title = if arg.is_empty() {
        kind.trim()
    } else {
        arg.rsplit(['/', '\\'])
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(arg)
    };
    Ok(add(title.into(), source))
}

fn pattern(raw: &str) -> Result<TestPatternKind, ApiError> {
    match raw.to_ascii_lowercase().as_str() {
        "" | "smptebars" => Ok(TestPatternKind::SmpteBars),
        "colorbars75" => Ok(TestPatternKind::ColorBars75),
        "checkerboard" => Ok(TestPatternKind::Checkerboard),
        "movingsweep" => Ok(TestPatternKind::MovingSweep),
        "grid" => Ok(TestPatternKind::Grid),
        _ => Err(ApiError::invalid("Value", "unknown test pattern")),
    }
}
fn reset(id: openmix_core::InputId) -> Vec<C> {
    vec![
        C::ResetInputTransform { id },
        C::SetInputCrop {
            id,
            crop: openmix_core::CropRect::default(),
        },
        C::SetInputFitMode {
            id,
            fit_mode: openmix_core::AspectFitMode::default(),
        },
        C::SetInputChromaKey {
            id,
            config: openmix_core::ChromaKeyConfig::default(),
        },
        C::SetInputLumaKey {
            id,
            config: openmix_core::LumaKeyConfig::default(),
        },
        C::ResetInputColorCorrection { id },
    ]
}
