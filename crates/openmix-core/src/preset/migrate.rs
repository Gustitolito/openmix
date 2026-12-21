//! Deterministic migrations of the persisted preset representation.

use serde::Deserialize;
use serde_json::Value;

use super::{
    LoadedPreset, PRESET_SCHEMA_VERSION, PresetFormat, PresetMigrationReport, StudioPreset,
    check_header, invalid,
};
use crate::CoreError;

#[derive(Deserialize)]
struct Header {
    metadata: VersionMetadata,
}

#[derive(Deserialize)]
struct VersionMetadata {
    format: String,
    schema_version: u32,
}

type Migration = fn(&mut Value, &mut Vec<String>) -> Result<(), CoreError>;

struct Step {
    from: u32,
    id: &'static str,
    apply: Migration,
}

// The pre-1.0 releases already wrote schema v1. Their additive fields use
// Serde defaults, so no version steps are needed for those releases.
const STEPS: &[Step] = &[];

impl StudioPreset {
    /// Loads a JSON preset, applying any registered migrations before validation.
    pub fn load_json_migrated(input: &str) -> Result<LoadedPreset, CoreError> {
        let format = PresetFormat::Json;
        let value = serde_json::from_str(input).map_err(|err| parse_error(format, err))?;
        load_json_value(value, format)
    }

    /// Loads a TOML preset, applying any registered migrations before validation.
    pub fn load_toml_migrated(input: &str) -> Result<LoadedPreset, CoreError> {
        let format = PresetFormat::Toml;
        let value: toml::Value = toml::from_str(input).map_err(|err| parse_error(format, err))?;
        let metadata: VersionMetadata = value
            .get("metadata")
            .cloned()
            .ok_or_else(|| parse_error(format, "missing field `metadata`"))?
            .try_into()
            .map_err(|err| parse_error(format, err))?;
        let version = metadata.schema_version;
        check_header(&metadata.format, version)?;
        check_toml_floats(&value)?;
        if version < PRESET_SCHEMA_VERSION {
            let value = serde_json::to_value(value).map_err(|err| parse_error(format, err))?;
            return load_json_value(value, format);
        }
        let preset = value.try_into().map_err(|err| parse_error(format, err))?;
        finish(preset, report(version, PRESET_SCHEMA_VERSION))
    }

    /// Loads and validates a JSON preset.
    pub fn from_json(input: &str) -> Result<Self, CoreError> {
        Self::load_json_migrated(input).map(|loaded| loaded.preset)
    }

    /// Loads and validates a TOML preset.
    pub fn from_toml(input: &str) -> Result<Self, CoreError> {
        Self::load_toml_migrated(input).map(|loaded| loaded.preset)
    }
}

fn finish(
    mut preset: StudioPreset,
    report: PresetMigrationReport,
) -> Result<LoadedPreset, CoreError> {
    preset.canonicalize_floats()?;
    preset.validate()?;
    preset.canonicalize_extensions();
    Ok(LoadedPreset { preset, report })
}

fn check_toml_floats(value: &toml::Value) -> Result<(), CoreError> {
    match value {
        toml::Value::Float(value) if !value.is_finite() => {
            Err(invalid("TOML preset contains a non-finite float"))
        }
        toml::Value::Array(values) => values.iter().try_for_each(check_toml_floats),
        toml::Value::Table(values) => values.values().try_for_each(check_toml_floats),
        _ => Ok(()),
    }
}

fn parse_error(format: PresetFormat, error: impl std::fmt::Display) -> CoreError {
    CoreError::PresetParseError {
        format,
        message: error.to_string(),
    }
}

fn load_json_value(value: Value, format: PresetFormat) -> Result<LoadedPreset, CoreError> {
    let (value, report) = migrate_value(value)?;
    let preset = serde_json::from_value(value).map_err(|err| parse_error(format, err))?;
    finish(preset, report)
}

fn report(source_schema_version: u32, target_schema_version: u32) -> PresetMigrationReport {
    PresetMigrationReport {
        source_schema_version,
        target_schema_version,
        steps_applied: Vec::new(),
        normalized_legacy_fields: Vec::new(),
    }
}

fn migrate_value(value: Value) -> Result<(Value, PresetMigrationReport), CoreError> {
    let header = Header::deserialize(&value).map_err(|err| parse_error(PresetFormat::Json, err))?;
    let version = header.metadata.schema_version;
    check_header(&header.metadata.format, version)?;
    apply_steps(value, report(version, PRESET_SCHEMA_VERSION), STEPS)
}

fn apply_steps(
    mut value: Value,
    mut report: PresetMigrationReport,
    steps: &[Step],
) -> Result<(Value, PresetMigrationReport), CoreError> {
    for version in report.source_schema_version..report.target_schema_version {
        let step = steps
            .iter()
            .find(|step| step.from == version)
            .ok_or_else(|| invalid(format!("missing migration from schema version {version}")))?;
        (step.apply)(&mut value, &mut report.normalized_legacy_fields)?;
        *value
            .pointer_mut("/metadata/schema_version")
            .ok_or_else(|| invalid("migration removed metadata.schema_version"))? =
            (version + 1).into();
        report.steps_applied.push(step.id.to_owned());
    }
    Ok((value, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_unsupported_versions_before_decoding_body() {
        for version in [0, PRESET_SCHEMA_VERSION + 1] {
            let value = json!({"metadata": {"format": super::super::PRESET_FORMAT_ID, "schema_version": version}});
            assert!(matches!(
                migrate_value(value),
                Err(CoreError::UnsupportedPresetVersion { found, max_supported })
                    if found == version && max_supported == PRESET_SCHEMA_VERSION
            ));
        }
    }

    #[test]
    fn registry_chains_steps_in_version_order_and_requires_every_step() {
        let steps = [
            Step {
                from: 2,
                id: "second",
                apply: |value, _| {
                    assert_eq!(value["metadata"]["schema_version"], 2);
                    assert_eq!(value["replacement"], 42);
                    value["replacement"] = json!(43);
                    Ok(())
                },
            },
            Step {
                from: 1,
                id: "first",
                apply: |value, normalized| {
                    value["replacement"] = value.as_object_mut().unwrap().remove("legacy").unwrap();
                    normalized.push("legacy".to_owned());
                    Ok(())
                },
            },
        ];
        let source = json!({"metadata":{"schema_version":1},"legacy":42});
        assert!(apply_steps(source.clone(), report(1, 3), &steps[..1]).is_err());
        let (value, report) = apply_steps(source, report(1, 3), &steps).unwrap();
        assert_eq!(
            value,
            json!({"metadata":{"schema_version":3},"replacement":43})
        );
        assert_eq!(report.steps_applied, ["first", "second"]);
        assert_eq!(report.normalized_legacy_fields, ["legacy"]);
    }
}
