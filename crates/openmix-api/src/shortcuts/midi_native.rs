//! Cross-platform native MIDI backend built on `midir` (feature `midi-backend`).
//!
//! Preserves a single persistent `mpsc::Sender` across live `reconfigure()` and
//! `rescan()` calls, breaks the callback `Arc` ownership cycle by storing
//! callback state separately from connection handles, and degrades gracefully
//! when no MIDI hardware or OS sequencer is available.

#![forbid(unsafe_code)]

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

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
        seq: 0,
        generation: 0,
    })
}

/// Callback-shared state kept separate from connection ownership (no `Arc` cycle — M6).
struct CallbackState {
    tx: mpsc::Sender<MidiInboundEvent>,
    last_inbound: Mutex<Option<MidiInboundEvent>>,
    seq: AtomicU64,
    conn_gen: AtomicU64,
    generation: AtomicU64,
}

#[derive(Default)]
struct NativeMidiInner {
    shutting_down: bool,
    enabled: bool,
    input_conn: Option<MidiInputConnection<()>>,
    output_conn: Option<MidiOutputConnection>,
    output_device_name: Option<String>,
    inventory: MidiDeviceInventory,
}

/// Cross-platform native MIDI backend wrapping `midir` connections inside a
/// `Mutex<Option<...>>` so it is `Send + Sync + Debug`.
pub struct NativeMidiBackend {
    callback: Arc<CallbackState>,
    inbound_rx: Mutex<Option<mpsc::Receiver<MidiInboundEvent>>>,
    inner: Mutex<NativeMidiInner>,
}

impl std::fmt::Debug for NativeMidiBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.inner.lock().expect("midi inner mutex");
        f.debug_struct("NativeMidiBackend")
            .field("available", &inner.inventory.available)
            .field("enabled", &inner.enabled)
            .field("input_connected", &inner.input_conn.is_some())
            .field("output_connected", &inner.output_conn.is_some())
            .field("output_device_name", &inner.output_device_name)
            .finish_non_exhaustive()
    }
}

impl Drop for NativeMidiBackend {
    fn drop(&mut self) {
        self.callback.generation.fetch_add(1, Ordering::Release);
        if let Ok(mut inner) = self.inner.lock() {
            inner.enabled = false;
            inner.input_conn = None;
            inner.output_conn = None;
            inner.output_device_name = None;
        }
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
        let (tx, rx) = mpsc::channel(256);
        let backend = Self {
            callback: Arc::new(CallbackState {
                tx,
                last_inbound: Mutex::new(None),
                seq: AtomicU64::new(0),
                conn_gen: AtomicU64::new(0),
                generation: AtomicU64::new(0),
            }),
            inbound_rx: Mutex::new(Some(rx)),
            inner: Mutex::default(),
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
        if !inner.enabled {
            return Err("MIDI transport is disabled".into());
        }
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

    #[expect(
        clippy::too_many_lines,
        reason = "MIDI reconfigure handles shutdown guard, device scan, input and output setup atomically"
    )]
    fn reconfigure(&self, settings: &MidiOscSettings) -> Result<(), String> {
        let mut inner = self.inner.lock().expect("midi inner mutex");
        if inner.shutting_down {
            return Err("MIDI backend is shutting down".into());
        }
        let expected_conn_gen = self.callback.conn_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.callback.generation.fetch_add(1, Ordering::AcqRel);
        inner.enabled = false;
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
        inner.enabled = true;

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
                    let cb_state = self.callback.clone();
                    let cb_name = name.clone();
                    match midi_in.connect(
                        &port,
                        "openmix-in",
                        move |_stamp, message, ()| {
                            if cb_state.conn_gen.load(Ordering::Acquire) != expected_conn_gen {
                                return;
                            }
                            let event_gen = cb_state.generation.load(Ordering::Acquire);
                            if let Some(mut event) = parse_midi_message(&cb_name, message) {
                                event.seq = cb_state.seq.fetch_add(1, Ordering::Relaxed) + 1;
                                event.generation = event_gen;
                                if let Ok(mut guard) = cb_state.last_inbound.try_lock() {
                                    *guard = Some(event.clone());
                                }
                                let _ = cb_state.tx.try_send(event);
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
        self.callback
            .last_inbound
            .lock()
            .expect("midi last_inbound mutex")
            .clone()
    }

    fn generation(&self) -> u64 {
        self.callback.generation.load(Ordering::Acquire)
    }

    fn invalidate_generation(&self) {
        self.callback.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut last) = self.callback.last_inbound.lock() {
            *last = None;
        }
    }

    fn shutdown(&self) {
        let mut inner = self.inner.lock().expect("midi inner mutex");
        inner.shutting_down = true;
        self.callback.conn_gen.fetch_add(1, Ordering::AcqRel);
        self.callback.generation.fetch_add(1, Ordering::AcqRel);
        inner.enabled = false;
        inner.input_conn = None;
        inner.output_conn = None;
        inner.output_device_name = None;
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

    #[test]
    fn native_midi_backend_handles_disabled_and_shutdown_cleanly() {
        let backend = NativeMidiBackend::new();
        let inv = backend.list_devices();
        assert!(inv.available || inv.error.is_some());
        assert!(backend.send_message(None, [0x90, 60, 127]).is_err());
        let g0 = backend.generation();
        backend.shutdown();
        assert!(backend.generation() > g0);
    }
}
