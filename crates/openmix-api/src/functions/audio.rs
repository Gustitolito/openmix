use super::{Resolve, integer, on_off};
use crate::{ApiError, http::query::parse_relative_or_abs_f32};
use openmix_core::{AudioBusId, AudioBusRouting, CoreCommand as C};

fn volume(raw: &str, current: f32) -> Result<f32, ApiError> {
    if raw.trim().starts_with("+=") || raw.trim().starts_with("-=") {
        parse_relative_or_abs_f32(raw, current, 0.0, 100.0, "Value")
    } else {
        super::number(raw)
    }
}

pub(super) fn dispatch(
    dispatcher: &super::ApiDispatcher,
    r: &Resolve<'_>,
) -> Result<Vec<C>, ApiError> {
    match r.name {
        "SetVolumeFade" => {
            let (to, duration) = crate::http::query::parse_volume_fade_value(r.value)?;
            let input = r.record()?;
            dispatcher.start_fade(input.id, input.audio.volume, to, duration);
        }
        "ResetLoudness" => dispatcher.sink.reset_loudness()?,
        _ => return commands(r),
    }
    Ok(Vec::new())
}

fn commands(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let name = r.name;
    let audio = &r.snapshot.audio;
    match name {
        "ToggleDucking" => {
            return Ok(vec![C::SetAudioDuckingEnabled {
                enabled: !audio.ducking.enabled,
            }]);
        }
        "SetDuckingEnabled" => {
            let enabled = match r.value.trim().to_ascii_lowercase().as_str() {
                "true" | "on" | "1" => true,
                "false" | "off" | "0" => false,
                _ => return Err(ApiError::invalid("Value", "expected a boolean")),
            };
            return Ok(vec![C::SetAudioDuckingEnabled { enabled }]);
        }
        "ApplyAudioDspPreset" => {
            let preset = serde_json::from_value(serde_json::Value::String(r.value.trim().into()))
                .map_err(|_| ApiError::invalid("Value", "unknown DSP preset"))?;
            let bus = r.params.channel.trim();
            return Ok(vec![
                match (r.params.input.trim().is_empty(), bus.is_empty()) {
                    (false, true) => C::ApplyInputAudioDspPreset {
                        id: r.id()?,
                        preset,
                    },
                    (true, false) => C::ApplyBusAudioDspPreset {
                        bus: wire_bus(bus)?,
                        preset,
                    },
                    _ => {
                        return Err(ApiError::invalid(
                            "Input",
                            "specify exactly one Input or Bus",
                        ));
                    }
                },
            ]);
        }
        _ => {}
    }
    if name == "SetHeadphonesVolume" {
        let mut headphones = audio.headphones;
        headphones.volume = r.number()?;
        return Ok(vec![C::SetHeadphones { headphones }]);
    }
    if name == "SetMasterVolume" || name.starts_with("SetBus") {
        let bus = if name == "SetMasterVolume" {
            AudioBusId::Master
        } else {
            wire_bus(&name[6..7])?
        };
        return Ok(vec![C::SetBusVolume {
            bus,
            volume: volume(r.value, audio.bus(bus).volume)?,
        }]);
    }
    if name.starts_with("BusX") {
        return r
            .value
            .split(',')
            .map(|token| {
                let bus = wire_bus(token)?;
                let state = audio.bus(bus);
                if name.contains("SendToMaster") {
                    if bus == AudioBusId::Master {
                        return Err(ApiError::invalid("Value", "expected an auxiliary bus"));
                    }
                    Ok(C::SetBusSendToMaster {
                        bus,
                        enabled: on_off(name, state.send_to_master),
                    })
                } else if name.contains("Solo") {
                    if bus == AudioBusId::Master {
                        return Err(ApiError::invalid("Value", "expected an auxiliary bus"));
                    }
                    Ok(C::SetBusSolo {
                        bus,
                        solo: on_off(name, state.solo),
                    })
                } else {
                    Ok(bus_mute(name, bus))
                }
            })
            .collect();
    }
    if name.starts_with("Bus") || name.starts_with("MasterAudio") {
        let bus = if name.starts_with("Master") {
            AudioBusId::Master
        } else {
            wire_bus(&name[3..4])?
        };
        return Ok(vec![bus_mute(name, bus)]);
    }
    input_commands(r)
}

fn input_commands(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let name = r.name;
    let input = r.record()?;
    let id = input.id;
    Ok(vec![match name {
        "Audio" => C::ToggleInputMute { id },
        "AudioOn" | "AudioOff" => C::SetInputMute {
            id,
            muted: name.ends_with("Off"),
        },
        "AudioAuto" | "AudioAutoOn" | "AudioAutoOff" => C::SetInputAutoMix {
            id,
            enabled: on_off(name, input.audio.auto_mix),
        },
        "Solo" | "SoloOn" | "SoloOff" => C::SetInputSolo {
            id,
            solo: on_off(name, input.audio.solo),
        },
        "SetVolume" => C::SetInputVolume {
            id,
            volume: volume(r.value, input.audio.volume)?,
        },
        "SetBalance" => C::SetInputBalance {
            id,
            balance: r.number()?,
        },
        "SetGain" => C::SetInputGainDb {
            id,
            gain_db: r.number()?,
        },
        "SetAudioDelay" => C::SetInputAudioDelay {
            id,
            delay_ms: integer(r.value)?,
        },
        "AudioBus" if !r.value.contains(',') => C::ToggleInputAudioBus {
            id,
            bus: wire_bus(r.value)?,
        },
        "AudioBus" | "AudioBusOn" | "AudioBusOff" => {
            let mask = AudioBusRouting::from_wire_str(r.value)?;
            let mut buses = input.audio.buses;
            match name {
                "AudioBusOn" => buses.insert(mask),
                "AudioBusOff" => buses.remove(mask),
                _ => buses.toggle(mask),
            }
            C::SetInputAudioBuses { id, buses }
        }
        _ => unreachable!(),
    }])
}

fn wire_bus(token: &str) -> Result<AudioBusId, ApiError> {
    AudioBusId::from_wire_token(token.trim())
        .ok_or_else(|| ApiError::invalid("Value", "expected bus M or A..G"))
}

fn bus_mute(name: &str, bus: AudioBusId) -> C {
    if name.ends_with("On") || name.ends_with("Off") {
        C::SetBusMute {
            bus,
            muted: name.ends_with("Off"),
        }
    } else {
        C::ToggleBusMute { bus }
    }
}
