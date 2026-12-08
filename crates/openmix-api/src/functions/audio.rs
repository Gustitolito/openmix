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

pub(super) fn commands(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let name = r.name;
    let audio = &r.snapshot.audio;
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
