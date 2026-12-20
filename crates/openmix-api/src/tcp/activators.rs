use super::protocol::TcpResponse;
use openmix_core::{AudioBusId, InputState, MixId, StudioSnapshot};
use std::collections::BTreeMap;

type Key = (String, Option<u32>);
pub(super) type Activators = BTreeMap<Key, String>;

pub(super) fn snapshot(s: &StudioSnapshot) -> Activators {
    let mut out = Activators::new();
    for input in &s.inputs {
        let id = Some(input.id);
        let slot = Some(input.slot.get());
        let mut flag = |name: &str, value: bool| {
            out.insert((name.into(), slot), u8::from(value).to_string());
        };
        for mix in MixId::ALL {
            let suffix = if mix == MixId::Main {
                String::new()
            } else {
                format!("Mix{}", mix.index() + 1)
            };
            flag(&format!("Input{suffix}"), s.mix(mix).program == id);
            flag(&format!("InputPreview{suffix}"), s.mix(mix).preview == id);
        }
        for (index, assigned) in s.dynamic_slots.inputs.iter().enumerate() {
            flag(&format!("InputDynamic{}", index + 1), *assigned == id);
        }
        flag("InputPlaying", input.playback.state == InputState::Running);
        flag("InputAudio", !input.audio.muted && input.audio.has_audio);
        flag("InputAudioAuto", input.audio.auto_mix);
        flag("InputSolo", input.audio.solo);
        for bus in AudioBusId::ALL {
            flag(
                &format!("Input{}Audio", bus_name(bus)),
                input.audio.buses.routes_to(bus),
            );
        }
        for overlay in &s.overlays {
            flag(
                &format!("Overlay{}", overlay.channel.number()),
                overlay.is_active() && overlay.input == id,
            );
        }
        out.insert(
            ("InputVolume".into(), slot),
            format!("{:.4}", input.audio.volume / 100.0),
        );
    }
    let outputs = &s.outputs;
    let mut flag = |name: &str, value: bool| {
        out.insert((name.into(), None), u8::from(value).to_string());
    };
    for overlay in &s.overlays {
        flag(
            &format!("Overlay{}Any", overlay.channel.number()),
            overlay.is_active(),
        );
    }
    flag("FadeToBlack", s.mixes[0].fade_to_black.active);
    flag("RundownActive", s.rundown.is_active());
    flag("RundownHold", s.rundown.is_held());
    flag("RundownAutoAdvance", s.rundown.auto_advance_enabled());
    flag("RundownOvertime", s.rundown.is_overtime());
    flag("RundownFault", s.rundown.has_fault());
    flag("Recording", outputs.recording.active);
    flag("Streaming", outputs.streaming.any_active());
    flag("External", outputs.external.active);
    flag("MultiCorder", outputs.iso_recorder.active);
    flag(
        "Fullscreen",
        outputs.fullscreen.active || outputs.fullscreen.output_2_active,
    );
    flag("MasterHeadphones", !s.audio.headphones.muted);
    for bus in &s.audio.buses {
        let name = bus_name(bus.id);
        flag(&format!("{name}Audio"), !bus.muted);
        if bus.id != AudioBusId::Master {
            flag(&format!("{name}Solo"), bus.solo);
        }
    }
    for bus in &s.audio.buses {
        out.insert(
            (format!("{}Volume", bus_name(bus.id)), None),
            format!("{:.4}", bus.volume / 100.0),
        );
    }
    out
}

fn bus_name(bus: AudioBusId) -> String {
    if bus == AudioBusId::Master {
        "Master".into()
    } else {
        format!("Bus{}", bus.wire_token())
    }
}

pub(super) fn line((name, input_slot): &Key, value: &str) -> TcpResponse {
    TcpResponse::ActsOk {
        name: name.clone(),
        input_slot: *input_slot,
        value: value.into(),
    }
}
