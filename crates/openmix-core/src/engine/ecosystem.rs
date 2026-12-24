use super::{Dispatch, StudioEngine, tx::Tx};
use crate::{
    CoreCommand as C, CoreError, InputId, InputSourceConfig, OutputRoutingSource, PtzConfig,
    PtzPresetSlot, StudioEventKind as E,
    validate::{float_range, int_range},
};

fn invalid(field: &'static str) -> CoreError {
    CoreError::InvalidParameter {
        field,
        detail: "invalid value or incompatible input".into(),
    }
}
impl StudioEngine {
    fn edit_slot(
        &mut self,
        id: InputId,
        slot: u8,
        tx: &mut Tx,
        edit: impl FnOnce(&mut PtzConfig),
    ) -> Result<(), CoreError> {
        int_range("slot", slot, 1, crate::MAX_PTZ_PRESETS)?;
        let mut config = self.state.inputs[self.require_input(id)?]
            .ptz
            .clone()
            .ok_or_else(|| invalid("ptz"))?;
        edit(&mut config);
        config.validate()?;
        let saved = config.presets.iter().any(|p| p.slot == slot);
        if self
            .modify_input(id, |r| {
                r.ptz = Some(config);
                if !saved && r.ptz_status.active_preset == Some(slot) {
                    r.ptz_status.active_preset = None;
                }
            })?
            .is_some()
        {
            tx.dirty();
            tx.event(if saved {
                E::PtzPresetUpdated { id, slot }
            } else {
                E::PtzPresetRemoved { id, slot }
            });
        }
        Ok(())
    }
    #[allow(clippy::too_many_lines)]
    pub(super) fn dispatch_ecosystem(
        &mut self,
        cmd: C,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            C::SetExternalOutputSource { source } => {
                if let OutputRoutingSource::Input(id) = source {
                    self.require_input(id)?;
                }
                let out = &mut self.state.outputs.external;
                if out.source != source {
                    out.source = source;
                    tx.dirty();
                    tx.event(E::ExternalOutputConfigured {
                        source,
                        virtual_camera_name: out.virtual_camera_name.clone(),
                    });
                }
            }
            C::SetVirtualCameraName { name } => {
                if name.trim().is_empty() || name.chars().any(char::is_control) {
                    return Err(invalid("name"));
                }
                let out = &mut self.state.outputs.external;
                if out.virtual_camera_name != name {
                    out.virtual_camera_name.clone_from(&name);
                    tx.dirty();
                    tx.event(E::ExternalOutputConfigured {
                        source: out.source,
                        virtual_camera_name: name,
                    });
                }
            }
            C::ReportExternalOutputStatus {
                backend,
                frames_sent,
                last_error,
            } => {
                let out = &mut self.state.outputs.external;
                if out.active_backend != backend
                    || out.frames_sent != frames_sent
                    || out.last_error != last_error
                {
                    out.active_backend = backend;
                    out.frames_sent = frames_sent;
                    out.last_error = last_error;
                    tx.touch();
                }
            }
            C::ReportExternalOutputFailed {
                error,
                start_revision,
            } => {
                let out = &mut self.state.outputs.external;
                if start_revision.is_some_and(|rev| !out.active || out.start_revision != rev) {
                    return Ok(Dispatch::Handled);
                }
                let was_active = out.active;
                if was_active
                    || out.elapsed_ms != 0
                    || out.frames_sent != 0
                    || !out.active_backend.is_empty()
                    || out.last_error.as_deref() != Some(error.as_str())
                {
                    out.active = false;
                    out.start_revision = 0;
                    out.elapsed_ms = 0;
                    out.frames_sent = 0;
                    out.active_backend.clear();
                    out.last_error = Some(error);
                    self.timers.external_us = 0;
                    if was_active {
                        tx.event(E::OutputStateChanged {
                            output: crate::OutputEventKind::External { active: false },
                        });
                    } else {
                        tx.touch();
                    }
                }
            }
            C::UpdateWebBrowserConfig { id, config } => {
                config.validate()?;
                if !matches!(
                    self.state.inputs[self.require_input(id)?].source,
                    InputSourceConfig::WebBrowser(_)
                ) {
                    return Err(invalid("source"));
                }
                if self
                    .modify_input(id, |r| r.source = InputSourceConfig::WebBrowser(config))?
                    .is_some()
                {
                    tx.dirty();
                    tx.event(E::WebBrowserConfigUpdated { id });
                }
            }
            C::SetInputPtzConfig { id, config } => {
                if let Some(cfg) = &config {
                    cfg.validate()?;
                }
                let enabled = config.as_ref().is_some_and(|c| c.enabled);
                if self
                    .modify_input(id, |r| {
                        if r.ptz != config {
                            r.ptz = config;
                            r.ptz_status = crate::PtzRuntimeStatus::default();
                        }
                    })?
                    .is_some()
                {
                    tx.dirty();
                    tx.event(E::PtzConfigUpdated { id, enabled });
                }
            }
            C::PtzSavePreset {
                id,
                slot,
                name,
                remote_token,
                pan,
                tilt,
                zoom,
                recall_speed,
            } => {
                self.edit_slot(id, slot, tx, |cfg| {
                    let index = cfg.presets.partition_point(|p| p.slot < slot);
                    if cfg.presets.get(index).is_none_or(|p| p.slot != slot) {
                        cfg.presets.insert(
                            index,
                            PtzPresetSlot {
                                slot,
                                ..PtzPresetSlot::default()
                            },
                        );
                    }
                    let p = &mut cfg.presets[index];
                    if let Some(name) = name {
                        p.name = name;
                    }
                    if remote_token.is_some() {
                        p.remote_token = remote_token;
                    }
                    p.pan = pan.unwrap_or(p.pan);
                    p.tilt = tilt.unwrap_or(p.tilt);
                    p.zoom = zoom.unwrap_or(p.zoom);
                    p.recall_speed = recall_speed.unwrap_or(p.recall_speed);
                })?;
            }
            C::PtzRemovePreset { id, slot } => {
                self.edit_slot(id, slot, tx, |cfg| cfg.presets.retain(|p| p.slot != slot))?;
            }
            C::ReportPtzStatus { id, status } => {
                float_range("pan", status.pan, -1., 1.)?;
                float_range("tilt", status.tilt, -1., 1.)?;
                float_range("zoom", status.zoom, 0., 1.)?;
                if let Some(slot) = status.active_preset {
                    int_range("slot", slot, 1, crate::MAX_PTZ_PRESETS)?;
                }
                if self
                    .modify_input(id, |r| {
                        if r.ptz.as_ref().is_some_and(|cfg| cfg.enabled) {
                            r.ptz_status = status;
                        }
                    })?
                    .is_some()
                {
                    tx.touch();
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }
}
