use super::{format_xml_bool as flag, format_xml_float as float};
use crate::{ApiError, XmlRootMode};
use openmix_core::{
    AudioBusId, AudioMeterFrame, InputId, InputRecord, MixId, OverlayState, StereoMeterReading,
    StudioSnapshot,
};
use std::fmt::Write;

struct Xml(String);

fn escaped(value: &str) -> String {
    let valid: String = value.chars().filter(|&c| matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')).collect();
    quick_xml::escape::escape(valid).into_owned()
}

impl Xml {
    fn start(&mut self, name: &str, attrs: &[(&str, &str)], empty: bool) {
        let _ = write!(self.0, "<{name}");
        for (key, value) in attrs {
            let _ = write!(self.0, " {key}=\"{}\"", escaped(value));
        }
        self.0.push_str(if empty { "/>" } else { ">" });
    }
    fn end(&mut self, name: &str) {
        let _ = write!(self.0, "</{name}>");
    }
    fn text(&mut self, value: &str) {
        self.0.push_str(&escaped(value));
    }
    fn element(&mut self, name: &str, value: &str) {
        self.start(name, &[], false);
        self.text(value);
        self.end(name);
    }
}

fn slot(snapshot: &StudioSnapshot, id: Option<InputId>) -> String {
    id.and_then(|id| snapshot.input_by_id(id))
        .map_or(0, |input| input.slot.get())
        .to_string()
}

pub fn render_snapshot(
    snapshot: &StudioSnapshot,
    meters: &AudioMeterFrame,
    mode: &XmlRootMode,
    preset: Option<&str>,
) -> Result<String, ApiError> {
    let root = mode.effective_root_tag()?;
    let mut xml = Xml(String::new());
    xml.start(root, &[], false);
    xml.element("version", env!("CARGO_PKG_VERSION"));
    xml.element("application", "OpenMix");
    if let Some(preset) = preset {
        xml.element("preset", preset);
    }
    xml.start("inputs", &[], false);
    for input in &snapshot.inputs {
        render_input(&mut xml, input, meters.inputs.get(&input.id));
    }
    xml.end("inputs");
    xml.start("overlays", &[], false);
    for overlay in &snapshot.overlays {
        let number = overlay.channel.number().to_string();
        let mut attrs = vec![("number", number.as_str())];
        if overlay.state == OverlayState::Previewing {
            attrs.push(("preview", "True"));
        }
        let off = overlay.state == OverlayState::Off;
        xml.start("overlay", &attrs, off);
        if !off {
            xml.text(&slot(snapshot, overlay.input));
            xml.end("overlay");
        }
    }
    xml.end("overlays");
    render_mix(&mut xml, snapshot, MixId::Main);
    xml.element("fadeToBlack", flag(snapshot.mixes[0].fade_to_black.active));
    xml.start("transitions", &[], false);
    for transition in &snapshot.transitions.slots {
        xml.start(
            "transition",
            &[
                ("number", &transition.slot.number().to_string()),
                ("effect", &format!("{:?}", transition.effect)),
                ("duration", &transition.duration_ms.to_string()),
            ],
            true,
        );
    }
    xml.end("transitions");
    render_outputs(&mut xml, snapshot);
    let replay = &snapshot.replay;
    xml.start(
        "replay",
        &[
            ("recording", if replay.recording { "true" } else { "false" }),
            ("channel", replay.selected_channel.label()),
            ("bank", &(replay.selected_bank + 1).to_string()),
            ("events", &replay.events.len().to_string()),
            (
                "bufferMs",
                &replay
                    .runtime
                    .buffer_end_ms
                    .saturating_sub(replay.runtime.buffer_start_ms)
                    .to_string(),
            ),
        ],
        true,
    );
    for mix in MixId::ALL.into_iter().skip(1) {
        render_mix(&mut xml, snapshot, mix);
    }
    render_audio(&mut xml, snapshot, meters);
    xml.start("dynamic", &[], false);
    for (i, id) in snapshot.dynamic_slots.inputs.iter().enumerate() {
        xml.element(
            &format!("input{}", i + 1),
            &id.map_or_else(String::new, |id| id.to_string()),
        );
    }
    for (i, value) in snapshot.dynamic_slots.values.iter().enumerate() {
        xml.element(&format!("value{}", i + 1), value);
    }
    xml.end("dynamic");
    xml.end(root);
    Ok(xml.0)
}

fn render_mix(xml: &mut Xml, snapshot: &StudioSnapshot, mix: MixId) {
    let bus = snapshot.mix(mix);
    if mix != MixId::Main {
        xml.start("mix", &[("number", &(mix.index() + 1).to_string())], false);
    }
    xml.element("preview", &slot(snapshot, bus.preview));
    xml.element("active", &slot(snapshot, bus.program));
    if mix != MixId::Main {
        xml.end("mix");
    }
}

fn render_outputs(xml: &mut Xml, snapshot: &StudioSnapshot) {
    let state = &snapshot.outputs;
    xml.start(
        "recording",
        &[
            ("duration", &(state.recording.elapsed_ms / 1000).to_string()),
            (
                "filename1",
                state.recording.filename.as_deref().unwrap_or_default(),
            ),
        ],
        false,
    );
    xml.text(flag(state.recording.active));
    xml.end("recording");
    xml.element("external", flag(state.external.active));
    let [a, b, c] = state
        .streaming
        .channels
        .each_ref()
        .map(|channel| flag(channel.status.is_active()));
    xml.start(
        "streaming",
        &[("channel1", a), ("channel2", b), ("channel3", c)],
        false,
    );
    xml.text(flag(state.streaming.any_active()));
    xml.end("streaming");
    xml.element("playList", flag(state.playlist.active));
    xml.element("multiCorder", flag(state.iso_recorder.active));
    xml.element("fullscreen", flag(state.fullscreen.active));
}

fn render_audio(xml: &mut Xml, snapshot: &StudioSnapshot, meters: &AudioMeterFrame) {
    xml.start("audio", &[], false);
    for bus in &snapshot.audio.buses {
        let meter = meters.buses[bus.id.index()];
        let [volume, left, right] = [bus.volume, meter.peak_left, meter.peak_right].map(float);
        let mut attrs = vec![
            ("volume", volume.as_str()),
            ("muted", flag(bus.muted)),
            ("meterF1", left.as_str()),
            ("meterF2", right.as_str()),
        ];
        if bus.id == AudioBusId::Master {
            let phones = float(snapshot.audio.headphones.volume);
            attrs.push(("headphonesVolume", &phones));
            xml.start("master", &attrs, true);
        } else {
            attrs.extend([
                ("sendToMaster", flag(bus.send_to_master)),
                ("name", bus.name.as_str()),
            ]);
            xml.start(&format!("bus{}", bus.id.wire_token()), &attrs, true);
        }
    }
    xml.end("audio");
}

fn render_input(xml: &mut Xml, input: &InputRecord, meter: Option<&StereoMeterReading>) {
    let playback = &input.playback;
    let audio = &input.audio;
    let meter = meter
        .filter(|_| audio.has_audio)
        .copied()
        .unwrap_or_default();
    let [volume, balance, gain, left, right] = [
        audio.volume,
        audio.balance,
        audio.gain_db,
        meter.peak_left,
        meter.peak_right,
    ]
    .map(float);
    let key = input.id.to_string();
    let number = input.slot.get().to_string();
    let kind = format!("{:?}", input.kind());
    let state = format!("{:?}", playback.state);
    let position = playback.position_ms.to_string();
    let duration = playback.duration_ms.to_string();
    let buses = audio.buses.to_wire_string();
    let mut attrs = vec![
        ("key", key.as_str()),
        ("number", &number),
        ("type", &kind),
        ("title", &input.title),
        ("shortTitle", &input.short_title),
        ("state", &state),
        ("position", &position),
        ("duration", &duration),
        ("loop", flag(playback.loop_enabled)),
        ("muted", flag(audio.muted)),
        ("volume", &volume),
        ("balance", &balance),
        ("solo", flag(audio.solo)),
        ("audiobusses", &buses),
        ("meterF1", &left),
        ("meterF2", &right),
        ("gainDb", &gain),
    ];
    let mark_in = playback.mark_in_ms.map(|n| n.to_string());
    let mark_out = playback.mark_out_ms.map(|n| n.to_string());
    let selected = playback.active_playlist_index.map(|n| n.to_string());
    for (name, value) in [
        ("markIn", mark_in.as_deref()),
        ("markOut", mark_out.as_deref()),
        ("selectedIndex", selected.as_deref()),
    ] {
        if let Some(value) = value {
            attrs.push((name, value));
        }
    }
    xml.start("input", &attrs, false);
    xml.text(&input.title);
    render_layers(xml, input);
    render_fields(xml, input);
    xml.end("input");
}

fn render_layers(xml: &mut Xml, input: &InputRecord) {
    for (layer_slot, layer) in input.layers.iter() {
        xml.start(
            "overlay",
            &[
                ("index", &layer_slot.index().to_string()),
                ("key", &layer.source.to_string()),
            ],
            false,
        );
        let t = &layer.transform;
        let c = &layer.crop;
        let [px, py, zx, zy, x1, y1, x2, y2] = [
            t.pan_x,
            t.pan_y,
            t.zoom_x,
            t.zoom_y,
            c.left,
            c.top,
            1.0 - c.right,
            1.0 - c.bottom,
        ]
        .map(float);
        xml.start(
            "position",
            &[
                ("panX", &px),
                ("panY", &py),
                ("zoomX", &zx),
                ("zoomY", &zy),
                ("cropX1", &x1),
                ("cropY1", &y1),
                ("cropX2", &x2),
                ("cropY2", &y2),
            ],
            true,
        );
        xml.end("overlay");
    }
}

fn render_fields(xml: &mut Xml, input: &InputRecord) {
    for (tag, values) in [
        ("text", &input.dynamic_fields.text),
        ("image", &input.dynamic_fields.image),
    ] {
        for (index, (name, value)) in values.iter().enumerate() {
            field(xml, tag, index, name, value);
        }
    }
    for (index, (name, [r, g, b, a])) in input.dynamic_fields.color.iter().enumerate() {
        field(
            xml,
            "color",
            index,
            name,
            &format!("#{r:02X}{g:02X}{b:02X}{a:02X}"),
        );
    }
}

fn field(xml: &mut Xml, tag: &str, index: usize, name: &str, value: &str) {
    xml.start(tag, &[("index", &index.to_string()), ("name", name)], false);
    xml.text(value);
    xml.end(tag);
}
