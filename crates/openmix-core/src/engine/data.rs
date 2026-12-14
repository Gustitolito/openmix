//! Synchronous feed configuration and bounded worker feedback.
use super::{Dispatch, StudioEngine, tx::Tx, visual::validate_field_name};
use crate::{
    CoreCommand, CoreError, DataSourceId, DataSourcePreset, DataSourceRecord, DynamicFieldUpdate,
    InputDynamicFields,
};
use std::collections::BTreeMap;

impl StudioEngine {
    fn source_index(&self, id: DataSourceId) -> Result<usize, CoreError> {
        self.state
            .data_sources
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| CoreError::InvalidParameter {
                field: "source_id",
                detail: format!("unknown data source {id}"),
            })
    }

    fn update_source(
        &mut self,
        id: DataSourceId,
        tx: &mut Tx,
        update: impl FnOnce(&mut DataSourceRecord),
    ) -> Result<(), CoreError> {
        let i = self.source_index(id)?;
        let source = &mut self.state.data_sources[i];
        let before = source.clone();
        update(source);
        if before != *source {
            if before.selected_row == source.selected_row {
                tx.touch();
            } else {
                tx.dirty();
            }
        }
        Ok(())
    }

    pub(super) fn dispatch_data(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::UpsertDataSource { mut source } => {
                let existing = self.source_index(source.id).ok();
                if let Some(i) = existing {
                    source
                        .kind
                        .restore_redacted_url(&self.state.data_sources[i].kind);
                }
                source.validate()?;
                if let Some(i) = existing {
                    let old = &mut self.state.data_sources[i];
                    source.kind.restore_redacted_headers(&old.kind);
                    if DataSourcePreset::from(&*old) == source {
                        return Ok(Dispatch::Handled);
                    }
                    if old.kind == source.kind && old.enabled == source.enabled {
                        old.name = source.name;
                        old.selected_row = source.selected_row;
                    } else {
                        *old = source.into();
                    }
                } else {
                    self.state.data_sources.push(source.into());
                }
                tx.dirty();
            }
            CoreCommand::RemoveDataSource { id } => {
                let i = self.source_index(id)?;
                self.state.data_sources.remove(i);
                self.state.data_bindings.retain(|b| b.source_id != id);
                tx.dirty();
            }
            CoreCommand::SetDataSourceRow { id, row } => self.update_source(id, tx, |s| {
                s.selected_row = row.min(s.row_count.saturating_sub(1));
            })?,
            CoreCommand::StepDataSourceRow { id, delta } => self.update_source(id, tx, |s| {
                s.selected_row = s
                    .selected_row
                    .saturating_add_signed(delta)
                    .min(s.row_count.saturating_sub(1));
            })?,
            CoreCommand::RequestDataSourceRefresh { id } => {
                self.update_source(id, tx, |s| s.refresh_seq = s.refresh_seq.saturating_add(1))?;
            }
            CoreCommand::ReportDataSourceStatus {
                id,
                health,
                row_count,
                last_updated_ms,
                preview_fields,
            } => self.update_source(id, tx, |s| {
                s.health = health;
                s.row_count = row_count;
                if row_count > 0 {
                    s.selected_row = s.selected_row.min(row_count - 1);
                }
                s.last_updated_ms = last_updated_ms;
                s.preview_fields = preview_fields
                    .into_iter()
                    .take(64)
                    .map(|(k, v)| (k, v.chars().take(256).collect()))
                    .collect();
            })?,
            CoreCommand::UpsertDataBinding { binding } => {
                binding.validate()?;
                self.require_input(binding.input_id)?;
                self.source_index(binding.source_id)?;
                if let Some(old) = self
                    .state
                    .data_bindings
                    .iter_mut()
                    .find(|b| b.target() == binding.target())
                {
                    if *old == binding {
                        return Ok(Dispatch::Handled);
                    }
                    *old = binding;
                } else {
                    self.state.data_bindings.push(binding);
                }
                tx.dirty();
            }
            CoreCommand::RemoveDataBinding {
                input_id,
                field_name,
                target_kind,
            } => {
                self.require_input(input_id)?;
                validate_field_name(&field_name)?;
                let bindings = &mut self.state.data_bindings;
                let count = bindings.len();
                bindings.retain(|b| b.target() != (input_id, &field_name, target_kind));
                if count != bindings.len() {
                    tx.dirty();
                }
            }
            CoreCommand::ApplyDynamicFieldBatch { updates } => self.apply_batch(updates, tx)?,
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    // Stage all changes before committing anything. Emit at most one event per input.
    fn apply_batch(
        &mut self,
        updates: Vec<DynamicFieldUpdate>,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let mut staged = BTreeMap::new();
        for update in updates {
            let (id, name) = match &update {
                DynamicFieldUpdate::Text {
                    input_id,
                    field_name,
                    ..
                }
                | DynamicFieldUpdate::Image {
                    input_id,
                    field_name,
                    ..
                }
                | DynamicFieldUpdate::Color {
                    input_id,
                    field_name,
                    ..
                } => (*input_id, field_name),
            };
            validate_field_name(name)?;
            let index = self.require_input(id)?;
            let fields: &mut InputDynamicFields = staged
                .entry(id)
                .or_insert_with(|| self.state.inputs[index].dynamic_fields.clone());
            match update {
                DynamicFieldUpdate::Text {
                    field_name, value, ..
                } => {
                    fields.text.insert(field_name, value);
                }
                DynamicFieldUpdate::Image {
                    field_name, path, ..
                } => {
                    fields.image.insert(field_name, path);
                }
                DynamicFieldUpdate::Color {
                    field_name, rgba, ..
                } => {
                    fields.color.insert(field_name, rgba);
                }
            }
        }
        for (id, fields) in staged {
            self.update_input_config(id, tx, |r| r.dynamic_fields = fields)?;
        }
        Ok(())
    }
}
