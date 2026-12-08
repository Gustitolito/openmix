//! Audio control-plane commands (per-input, buses, headphones).

use crate::audio::{
    AudioBusId, AudioBusState, validate_balance, validate_delay_ms, validate_gain_db,
    validate_volume,
};
use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::{AudioControlDelta, StudioEventKind};

use super::tx::Tx;
use super::{Dispatch, StudioEngine};

impl StudioEngine {
    pub(super) fn dispatch_audio(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetInputVolume { id, volume } => {
                self.require_input(id)?;
                validate_volume(volume)?;
                self.update_input_audio(id, tx, |a| a.volume = volume)?;
            }
            CoreCommand::SetInputGainDb { id, gain_db } => {
                self.require_input(id)?;
                validate_gain_db(gain_db)?;
                self.update_input_audio(id, tx, |a| a.gain_db = gain_db)?;
            }
            CoreCommand::SetInputBalance { id, balance } => {
                self.require_input(id)?;
                validate_balance(balance)?;
                self.update_input_audio(id, tx, |a| a.balance = balance)?;
            }
            CoreCommand::SetInputMute { id, muted } => {
                self.update_input_audio(id, tx, |a| a.muted = muted)?;
            }
            CoreCommand::ToggleInputMute { id } => {
                self.update_input_audio(id, tx, |a| a.muted = !a.muted)?;
            }
            CoreCommand::SetInputSolo { id, solo } => {
                self.update_input_audio(id, tx, |a| a.solo = solo)?;
            }
            CoreCommand::SetInputSoloPfl { id, pfl } => {
                self.update_input_audio(id, tx, |a| a.solo_pfl = pfl)?;
            }
            CoreCommand::SetInputAutoMix { id, enabled } => {
                self.update_input_audio(id, tx, |a| a.auto_mix = enabled)?;
            }
            CoreCommand::SetInputAudioBuses { id, buses } => {
                self.update_input_audio(id, tx, |a| a.buses = buses)?;
            }
            CoreCommand::ToggleInputAudioBus { id, bus } => {
                self.update_input_audio(id, tx, |a| a.buses.toggle(bus.routing_flag()))?;
            }
            CoreCommand::SetInputAudioDelay { id, delay_ms } => {
                self.require_input(id)?;
                validate_delay_ms(delay_ms)?;
                self.update_input_audio(id, tx, |a| a.delay_ms = delay_ms)?;
            }
            CoreCommand::SetInputAudioChannelMode { id, mode } => {
                self.require_input(id)?;
                mode.validate()?;
                self.update_input_audio(id, tx, |a| a.channel_mode = mode)?;
            }
            CoreCommand::SetInputAudioDsp { id, dsp } => {
                self.require_input(id)?;
                dsp.validate()?;
                self.update_input_audio(id, tx, |a| a.dsp = dsp)?;
            }
            other => return self.dispatch_bus_audio(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_bus_audio(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetBusVolume { bus, volume } => {
                validate_volume(volume)?;
                self.update_bus(bus, tx, |b| b.volume = volume);
            }
            CoreCommand::SetBusGainDb { bus, gain_db } => {
                validate_gain_db(gain_db)?;
                self.update_bus(bus, tx, |b| b.gain_db = gain_db);
            }
            CoreCommand::SetBusMute { bus, muted } => self.update_bus(bus, tx, |b| b.muted = muted),
            CoreCommand::ToggleBusMute { bus } => self.update_bus(bus, tx, |b| b.muted = !b.muted),
            CoreCommand::SetBusSolo { bus, solo } => {
                if bus == AudioBusId::Master {
                    return Err(CoreError::InvalidParameter {
                        field: "bus",
                        detail: "solo is only applicable to buses A..G".to_owned(),
                    });
                }
                self.update_bus(bus, tx, |b| b.solo = solo);
            }
            CoreCommand::SetBusSendToMaster { bus, enabled } => {
                if bus == AudioBusId::Master {
                    return Err(CoreError::InvalidParameter {
                        field: "bus",
                        detail: "send_to_master is only applicable to buses A..G".to_owned(),
                    });
                }
                self.update_bus(bus, tx, |b| b.send_to_master = enabled);
            }
            CoreCommand::SetBusDsp { bus, dsp } => {
                dsp.validate()?;
                self.update_bus(bus, tx, |b| b.dsp = dsp);
            }
            CoreCommand::SetHeadphones { headphones } => {
                headphones.validate()?;
                if self.state.audio.headphones != headphones {
                    self.state.audio.headphones = headphones;
                    tx.audio(AudioControlDelta::HeadphonesUpdated { state: headphones });
                    tx.event(StudioEventKind::HeadphonesChanged);
                    tx.dirty();
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    /// Persisted bus edit: emits `BusUpdated` + `AudioBusChanged` when anything changed.
    fn update_bus<F>(&mut self, bus: AudioBusId, tx: &mut Tx, f: F)
    where
        F: FnOnce(&mut AudioBusState),
    {
        let state = &mut self.state.audio.buses[bus.index()];
        let previous = state.clone();
        f(state);
        if *state == previous {
            return;
        }
        let state = state.clone();
        tx.event(StudioEventKind::AudioBusChanged {
            bus,
            muted: state.muted,
            solo: state.solo,
            volume: state.volume,
        });
        tx.audio(AudioControlDelta::BusUpdated { state });
        tx.dirty();
    }
}
