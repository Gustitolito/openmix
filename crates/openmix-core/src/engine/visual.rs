//! Visual pipeline, `MultiView` layers, and dynamic title field commands.

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::graph;
use crate::ids::{InputId, LayerSlot};
use crate::input::InputRecord;
use crate::visual::{ColorCorrectionConfig, LayerConfig, Transform2D3D};

use super::tx::Tx;
use super::{Dispatch, StudioEngine};

pub(super) fn validate_field_name(field_name: &str) -> Result<(), CoreError> {
    if field_name.trim().is_empty() {
        Err(CoreError::InvalidParameter {
            field: "field_name",
            detail: "dynamic field name must not be blank".to_owned(),
        })
    } else {
        Ok(())
    }
}

impl StudioEngine {
    pub(super) fn dispatch_visual(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetInputFieldVisibility {
                id,
                field_name,
                visible,
            } => {
                validate_field_name(&field_name)?;
                self.update_input_config(id, tx, |r| {
                    if visible {
                        r.dynamic_fields.hidden_fields.remove(&field_name);
                    } else {
                        r.dynamic_fields.hidden_fields.insert(field_name);
                    }
                })?;
            }
            CoreCommand::SetTitleConfig { id, config } => {
                config.validate()?;
                self.update_input_config(id, tx, |r| {
                    // A settings edit must not replay or roll back a transport request.
                    r.title_config.animation = config.animation;
                    r.title_config.typography = config.typography;
                })?;
            }
            CoreCommand::TriggerTitleAnimation { id, phase } => {
                self.update_input_config(id, tx, |r| {
                    r.title_config.trigger_seq = r.title_config.trigger_seq.saturating_add(1);
                    r.title_config.desired_phase = phase;
                })?;
            }
            CoreCommand::SetTitleRenderPaused { id, paused } => {
                self.update_input_config(id, tx, |r| {
                    r.title_config.animation.render_paused = paused;
                })?;
            }
            CoreCommand::SetInputTransform { id, transform } => {
                self.require_input(id)?;
                transform.validate()?;
                self.update_input_config(id, tx, |r| r.transform = transform)?;
            }
            CoreCommand::ResetInputTransform { id } => {
                self.update_input_config(id, tx, |r| r.transform = Transform2D3D::default())?;
            }
            CoreCommand::SetInputCrop { id, crop } => {
                self.require_input(id)?;
                crop.validate()?;
                self.update_input_config(id, tx, |r| r.crop = crop)?;
            }
            CoreCommand::SetInputFitMode { id, fit_mode } => {
                self.update_input_config(id, tx, |r| r.fit_mode = fit_mode)?;
            }
            CoreCommand::SetInputChromaKey { id, config } => {
                self.require_input(id)?;
                config.validate()?;
                self.update_input_config(id, tx, |r| r.chroma_key = config)?;
            }
            CoreCommand::SetInputLumaKey { id, config } => {
                self.require_input(id)?;
                config.validate()?;
                self.update_input_config(id, tx, |r| r.luma_key = config)?;
            }
            CoreCommand::SetInputColorCorrection { id, config } => {
                self.require_input(id)?;
                config.validate()?;
                self.update_input_config(id, tx, |r| r.color_correction = config)?;
            }
            CoreCommand::ResetInputColorCorrection { id } => {
                self.update_input_config(id, tx, |r| {
                    r.color_correction = ColorCorrectionConfig::default();
                })?;
            }
            other => return self.dispatch_layers(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_layers(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetLayer {
                parent,
                layer_slot,
                layer,
            } => self.set_layer(parent, layer_slot, layer, tx)?,
            CoreCommand::SetLayerVisibility {
                parent,
                layer_slot,
                visible,
            } => self.edit_layer(parent, layer_slot, tx, |layer| layer.visible = visible)?,
            CoreCommand::SetLayerTransform {
                parent,
                layer_slot,
                transform,
            } => {
                self.require_input(parent)?;
                transform.validate()?;
                self.edit_layer(parent, layer_slot, tx, |layer| layer.transform = transform)?;
            }
            CoreCommand::SetLayerCrop {
                parent,
                layer_slot,
                crop,
            } => {
                self.require_input(parent)?;
                crop.validate()?;
                self.edit_layer(parent, layer_slot, tx, |layer| layer.crop = crop)?;
            }
            CoreCommand::SetInputTextField {
                id,
                field_name,
                value,
            } => {
                self.require_input(id)?;
                validate_field_name(&field_name)?;
                self.update_input_config(id, tx, |r| {
                    r.dynamic_fields.text.insert(field_name, value);
                })?;
            }
            CoreCommand::SetInputImageField {
                id,
                field_name,
                path,
            } => {
                self.require_input(id)?;
                validate_field_name(&field_name)?;
                self.update_input_config(id, tx, |r| {
                    r.dynamic_fields.image.insert(field_name, path);
                })?;
            }
            CoreCommand::SetInputColorField {
                id,
                field_name,
                rgba,
            } => {
                self.require_input(id)?;
                validate_field_name(&field_name)?;
                self.update_input_config(id, tx, |r| {
                    r.dynamic_fields.color.insert(field_name, rgba);
                })?;
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    fn set_layer(
        &mut self,
        parent: InputId,
        layer_slot: LayerSlot,
        layer: Option<LayerConfig>,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        self.require_input(parent)?;
        if let Some(layer) = &layer {
            self.require_input(layer.source)?;
            layer.validate()?;
            graph::check_attach(&self.state.inputs, parent, layer.source)?;
        }
        self.update_input_config(parent, tx, |r| r.layers.slots[layer_slot.index()] = layer)
    }

    /// Edits an existing (populated) layer slot.
    fn edit_layer<F>(
        &mut self,
        parent: InputId,
        layer_slot: LayerSlot,
        tx: &mut Tx,
        f: F,
    ) -> Result<(), CoreError>
    where
        F: FnOnce(&mut LayerConfig),
    {
        let index = self.require_input(parent)?;
        if self.state.inputs[index].layers.get(layer_slot).is_none() {
            return Err(CoreError::InvalidParameter {
                field: "layer_slot",
                detail: format!("{layer_slot} is empty on input {parent}"),
            });
        }
        self.update_input_config(parent, tx, |r: &mut InputRecord| {
            if let Some(layer) = r.layers.slots[layer_slot.index()].as_mut() {
                f(layer);
            }
        })
    }
}
