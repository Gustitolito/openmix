//! Cross-platform native MIDI backend built on `midir` (feature `midi-backend`).
//!
//! Preserves a single persistent `mpsc::Sender` across live `reconfigure()` and
//! `rescan()` calls, and degrades gracefully when no MIDI hardware or OS
//! sequencer is available.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use midir::{MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use openmix_core::MidiOscSettings;
use tokio::sync::mpsc;

use super::model::{MidiBackend, MidiDeviceInventory, MidiInboundEvent, MidiMessageKind};

/// Parses a standard 3-byte MIDI channel-voice message into a [`MidiInboundEvent`].
#[must_use]
pub fn parse_midi_message(device: &str, bytes: &[u8]) -> Option<MidiInboundEvent> {
    let status = *bytes.first()?;
    if status >= 0xF0 {
        return None;
    }
    let msg_type = status & 0xF0;
    let channel = (status & 0x0F) + 1;
    let data1 = bytes.get(1).copied()?;
    let data2 = bytes.get(2).copied()?;
    let (kind, number, value) = match msg_type {
        0x80 => (MidiMessageKind::NoteOff, data1 & 0x7F, data2 & 0x7F),
        0x90 => {
            let vel = data2 & 0x7F;
            let kind = if vel == 0 {
                MidiMessageKind::NoteOff
            } else {
                MidiMessageKind::NoteOn
            };
            (kind, data1 & 0x7F, vel)
        }
        0xB0 => (MidiMessageKind::ControlChange, data1 & 0x7F, data2 & 0x7F),
        0xE0 => {
            let raw = u16::from(data1 & 0x7F) | (u16::from(data2 & 0x7F) << 7);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "14-bit pitch bend scaled linearly to 0..=127"
            )]
            let scaled = ((f32::from(raw) / 16_383.0) * 127.0).round() as u8;
            (MidiMessageKind::PitchBend, 0, scaled.min(127))
        }
        _ => return None,
    };
    Some(MidiInboundEvent {
        device: device.to_owned(),
        channel,
        kind,
        number,
        value,
    })
}

#[derive(Default)]
struct NativeMidiInner {
    input_conn: Option<MidiInputConnection<()>>,
    output_conn: Option<MidiOutputConnection>,
    output_device_name: Option<String>,
    inventory: MidiDeviceInventory,
    last_inbound: Option<MidiInboundEvent>,
}

/// Cross-platform native MIDI backend wrapping `midir` connections inside a
/// `Mutex<Option<...>>` so it is `Send + Sync + Debug`.
pub struct NativeMidiBackend {
    inbound_tx: mpsc::Sender<MidiInboundEvent>,
    inbound_rx: Mutex<Option<mpsc::Receiver<MidiInboundEvent>>>,
    inner: Arc<Mutex<NativeMidiInner>>,
}

impl std::fmt::Debug for NativeMidiBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.inner.lock().expect("midi inner mutex");
        f.debug_struct("NativeMidiBackend")
            .field("available", &inner.inventory.available)
            .field("input_connected", &inner.input_conn.is_some())
            .field("output_connected", &inner.output_conn.is_some())
            .field("output_device_name", &inner.output_device_name)
            .finish_non_exhaustive()
    }
}

impl Default for NativeMidiBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeMidiBackend {
    #[must_use]
    pub fn new() -> Self {
        let (inbound_tx, inbound_rx) = mpsc::channel(256);
        let backend = Self {
            inbound_tx,
            inbound_rx: Mutex::new(Some(inbound_rx)),
            inner: Arc::default(),
        };
        let _ = backend.rescan();
        backend
    }

    fn scan_devices() -> MidiDeviceInventory {
        let mut available = false;
        let mut errors = Vec::new();
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();

        match MidiInput::new("openmix-midi-scan") {
            Ok(midi_in) => {
                available = true;
                for port in midi_in.ports() {
                    if let Ok(name) = midi_in.port_name(&port) {
                        inputs.push(name);
                    }
                }
            }
            Err(err) => errors.push(format!("input unavailable: {err}")),
        }
        match MidiOutput::new("openmix-midi-scan") {
            Ok(midi_out) => {
                available = true;
                for port in midi_out.ports() {
                    if let Ok(name) = midi_out.port_name(&port) {
                        outputs.push(name);
                    }
                }
            }
            Err(err) => errors.push(format!("output unavailable: {err}")),
        }
        MidiDeviceInventory {
            available,
            inputs,
            outputs,
            error: (!errors.is_empty()).then(|| errors.join("; ")),
        }
    }
}

impl MidiBackend for NativeMidiBackend {
    fn send_message(&self, device: Option<&str>, bytes: [u8; 3]) -> Result<(), String> {
        let mut inner = self.inner.lock().expect("midi inner mutex");
        if let Some(requested) = device
            && inner.output_device_name.as_deref() != Some(requested)
        {
            return Err(format!("MIDI output device '{requested}' is not connected"));
        }
        let Some(conn) = inner.output_conn.as_mut() else {
            return Err("no MIDI output device connected".into());
        };
        conn.send(&bytes)
            .map_err(|e| format!("MIDI send failed: {e}"))
    }

    fn take_inbound_rx(&self) -> Option<mpsc::Receiver<MidiInboundEvent>> {
        self.inbound_rx
            .lock()
            .expect("midi inbound rx mutex")
            .take()
    }

    fn reconfigure(&self, settings: &MidiOscSettings) -> Result<(), String> {
        let mut inner = self.inner.lock().expect("midi inner mutex");
        inner.input_conn = None;
        inner.output_conn = None;
        inner.output_device_name = None;
        let inventory = Self::scan_devices();
        inner.inventory = inventory.clone();
        if !settings.midi_enabled {
            return Ok(());
        }
        if !inventory.available {
            return Err(inventory
                .error
                .unwrap_or_else(|| "OS MIDI subsystem unavailable".into()));
        }

        let mut errors = Vec::new();
        match MidiInput::new("openmix-midi-in") {
            Ok(midi_in) => {
                let ports = midi_in.ports();
                let selected = match settings.midi_input_device.as_deref() {
                    Some(wanted) if !wanted.is_empty() => ports
                        .into_iter()
                        .find(|p| midi_in.port_name(p).is_ok_and(|name| name == wanted)),
                    _ => ports.into_iter().next(),
                };
                if let Some(port) = selected {
                    let name = midi_in
                        .port_name(&port)
                        .unwrap_or_else(|_| "MIDI In".to_owned());
                    let tx = self.inbound_tx.clone();
                    let inner_ref = self.inner.clone();
                    let cb_name = name.clone();
                    match midi_in.connect(
                        &port,
                        "openmix-in",
                        move |_stamp, message, ()| {
                            if let Some(event) = parse_midi_message(&cb_name, message) {
                                if let Ok(mut guard) = inner_ref.try_lock() {
                                    guard.last_inbound = Some(event.clone());
                                }
                                let _ = tx.try_send(event);
                            }
                        },
                        (),
                    ) {
                        Ok(conn) => inner.input_conn = Some(conn),
                        Err(err) => {
                            errors.push(format!("failed to open MIDI input '{name}': {err}"));
                        }
                    }
                } else if let Some(wanted) = settings.midi_input_device.as_deref()
                    && !wanted.is_empty()
                {
                    errors.push(format!("MIDI input device '{wanted}' not found"));
                }
            }
            Err(err) => errors.push(format!("MIDI input init failed: {err}")),
        }

        match MidiOutput::new("openmix-midi-out") {
            Ok(midi_out) => {
                let ports = midi_out.ports();
                let selected = match settings.midi_output_device.as_deref() {
                    Some(wanted) if !wanted.is_empty() => ports
                        .into_iter()
                        .find(|p| midi_out.port_name(p).is_ok_and(|name| name == wanted)),
                    _ => ports.into_iter().next(),
                };
                if let Some(port) = selected {
                    let name = midi_out
                        .port_name(&port)
                        .unwrap_or_else(|_| "MIDI Out".to_owned());
                    match midi_out.connect(&port, "openmix-out") {
                        Ok(conn) => {
                            inner.output_device_name = Some(name);
                            inner.output_conn = Some(conn);
                        }
                        Err(err) => {
                            errors.push(format!("failed to open MIDI output '{name}': {err}"));
                        }
                    }
                } else if let Some(wanted) = settings.midi_output_device.as_deref()
                    && !wanted.is_empty()
                {
                    errors.push(format!("MIDI output device '{wanted}' not found"));
                }
            }
            Err(err) => errors.push(format!("MIDI output init failed: {err}")),
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    fn list_devices(&self) -> MidiDeviceInventory {
        self.inner
            .lock()
            .expect("midi inner mutex")
            .inventory
            .clone()
    }

    fn rescan(&self) -> MidiDeviceInventory {
        let inventory = Self::scan_devices();
        self.inner.lock().expect("midi inner mutex").inventory = inventory.clone();
        inventory
    }

    fn last_inbound(&self) -> Option<MidiInboundEvent> {
        self.inner
            .lock()
            .expect("midi inner mutex")
            .last_inbound
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_note_cc_and_pitch_bend_messages() {
        let note_on = parse_midi_message("Pad", &[0x90, 60, 100]).unwrap();
        assert_eq!(note_on.channel, 1);
        assert_eq!(note_on.kind, MidiMessageKind::NoteOn);
        assert_eq!((note_on.number, note_on.value), (60, 100));

        // NoteOn velocity 0 normalizes to NoteOff
        let note_off = parse_midi_message("Pad", &[0x92, 60, 0]).unwrap();
        assert_eq!(note_off.channel, 3);
        assert_eq!(note_off.kind, MidiMessageKind::NoteOff);

        let cc = parse_midi_message("Fader", &[0xB1, 7, 64]).unwrap();
        assert_eq!(cc.channel, 2);
        assert_eq!(cc.kind, MidiMessageKind::ControlChange);
        assert_eq!((cc.number, cc.value), (7, 64));

        let pb_max = parse_midi_message("Wheel", &[0xE0, 0x7F, 0x7F]).unwrap();
        assert_eq!(pb_max.kind, MidiMessageKind::PitchBend);
        assert_eq!(pb_max.value, 127);

        assert!(parse_midi_message("SysEx", &[0xF0, 0x7E, 0xF7]).is_none());
    }
}
