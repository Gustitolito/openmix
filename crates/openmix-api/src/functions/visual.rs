use super::{Resolve, clear_value, integer, on_off, pair, resolve_input};
use crate::{ApiError, http::query::parse_hex_rgba};
use openmix_core::{CoreCommand as C, DataSourceId, LayerConfig, LayerSlot, TitlePlaybackPhase};

fn slot(raw: &str) -> Result<LayerSlot, ApiError> {
    LayerSlot::from_number(integer(raw)?)
        .ok_or_else(|| ApiError::invalid("Value", "expected layer slot 1..=10"))
}

pub(super) fn commands(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    if r.name == "SetAlpha" && matches!(r.params.selected_index, None | Some(-1)) {
        return Err(ApiError::Unsupported("whole-input opacity is not supported in v1; specify SelectedIndex=1..10 for layer opacity".into()));
    }
    let input = r.record()?;
    let id = input.id;
    let layers = &input.layers;
    let parent = id;
    Ok(vec![match r.name {
        "SetLayer" | "SetMultiViewOverlay" => {
            let (raw_slot, target) = pair(r.value)?;
            let layer_slot = slot(raw_slot)?;
            let layer = if clear_value(target) {
                None
            } else {
                Some(LayerConfig::new(resolve_input(r.snapshot, r.mix, target)?))
            };
            C::SetLayer {
                parent,
                layer_slot,
                layer,
            }
        }
        "MoveLayer" | "MoveMultiViewOverlay" => {
            let (from, to) = pair(r.value)?;
            let (from, to) = (slot(from)?, slot(to)?);
            return Ok(vec![
                C::SetLayer {
                    parent,
                    layer_slot: to,
                    layer: layers.get(from).cloned(),
                },
                C::SetLayer {
                    parent,
                    layer_slot: from,
                    layer: layers.get(to).cloned(),
                },
            ]);
        }
        "LayerOnOff"
        | "MultiViewOverlay"
        | "LayerOn"
        | "MultiViewOverlayOn"
        | "LayerOff"
        | "MultiViewOverlayOff" => {
            let layer_slot = slot(r.value)?;
            let current = layers.get(layer_slot).is_some_and(|l| l.visible);
            let visible = if r.name == "LayerOnOff" {
                !current
            } else {
                on_off(r.name, current)
            };
            C::SetLayerVisibility {
                parent,
                layer_slot,
                visible,
            }
        }
        "SetZoom" | "SetPanX" | "SetPanY" => {
            let mut transform = input.transform;
            let value = r.number()?;
            match r.name {
                "SetPanX" => transform.pan_x = value,
                "SetPanY" => transform.pan_y = value,
                _ => {
                    transform.zoom_x = value;
                    transform.zoom_y = value;
                }
            }
            C::SetInputTransform { id, transform }
        }
        "SetAlpha" => {
            let layer_slot = r
                .params
                .selected_index
                .and_then(|i| u8::try_from(i).ok())
                .and_then(LayerSlot::from_number)
                .ok_or_else(|| ApiError::invalid("SelectedIndex", "expected layer slot 1..=10"))?;
            let mut layer = layers
                .get(layer_slot)
                .cloned()
                .ok_or_else(|| ApiError::invalid("SelectedIndex", "layer is empty"))?;
            layer.opacity = r.number()? / 255.0;
            C::SetLayer {
                parent,
                layer_slot,
                layer: Some(layer),
            }
        }
        "ColourCorrectionReset" => C::ResetInputColorCorrection { id },
        _ => correction(r, input)?,
    }])
}

pub(super) fn title(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let input = r.record()?;
    let id = input.id;
    let fields = &input.dynamic_fields;
    let index = r
        .params
        .selected_index
        .and_then(|index| usize::try_from(index).ok());
    let field = |key: Option<&String>, fallback: &str| {
        if r.params.selected_name.is_empty() {
            key.map_or_else(|| fallback.into(), String::clone)
        } else {
            r.params.selected_name.clone()
        }
    };
    Ok(vec![match r.name {
        "PauseRender" | "ResumeRender" => C::SetTitleRenderPaused {
            id,
            paused: r.name == "PauseRender",
        },
        "TitlePlayIntro" | "TitlePlayOutro" => C::TriggerTitleAnimation {
            id,
            phase: if r.name == "TitlePlayIntro" {
                TitlePlaybackPhase::Intro
            } else {
                TitlePlaybackPhase::Outro
            },
        },
        name if name.starts_with("SetTextVisible") || name.starts_with("SetImageVisible") => {
            let field_name = if name.starts_with("SetText") {
                field(index.and_then(|i| fields.text.keys().nth(i)), "Text")
            } else {
                field(index.and_then(|i| fields.image.keys().nth(i)), "Image")
            };
            let visible = on_off(name, !fields.hidden_fields.contains(&field_name));
            C::SetInputFieldVisibility {
                id,
                field_name,
                visible,
            }
        }
        "SetText" => C::SetInputTextField {
            id,
            field_name: field(index.and_then(|i| fields.text.keys().nth(i)), "Text"),
            value: r.value.into(),
        },
        "SetImage" => C::SetInputImageField {
            id,
            field_name: field(index.and_then(|i| fields.image.keys().nth(i)), "Image"),
            path: r.value.into(),
        },
        _ => C::SetInputColorField {
            id,
            field_name: field(index.and_then(|i| fields.color.keys().nth(i)), "Color"),
            rgba: parse_hex_rgba(r.value)?,
        },
    }])
}

pub(super) fn data_source(r: &Resolve<'_>) -> Result<C, ApiError> {
    let (name, row) = if r.name == "DataSourceSelectRow" {
        let (source, row) = r
            .value
            .rsplit_once(',')
            .ok_or_else(|| ApiError::invalid("Value", "expected source,row"))?;
        (source.trim(), integer(row)?)
    } else {
        (r.value.trim(), 0)
    };
    let sources = &r.snapshot.data_sources;
    let uuid = uuid::Uuid::parse_str(name).ok().map(DataSourceId);
    let id = sources
        .iter()
        .find(|s| Some(s.id) == uuid)
        .or_else(|| sources.iter().find(|s| s.name == name))
        .or_else(|| {
            let folded = name.to_lowercase();
            sources.iter().find(|s| s.name.to_lowercase() == folded)
        })
        .ok_or_else(|| ApiError::invalid("Value", "unknown data source"))?
        .id;
    Ok(match r.name {
        "DataSourceSelectRow" => C::SetDataSourceRow { id, row },
        "DataSourceRefresh" => C::RequestDataSourceRefresh { id },
        "DataSourceNextRow" => C::StepDataSourceRow { id, delta: 1 },
        "DataSourcePreviousRow" => C::StepDataSourceRow { id, delta: -1 },
        _ => unreachable!("data source catalog"),
    })
}

fn correction(r: &Resolve<'_>, input: &openmix_core::InputRecord) -> Result<C, ApiError> {
    let name = r.name;
    let mut config = input.color_correction;
    let value = r.number()?;
    config.enabled = true;
    match name {
        "SetCCSaturation" => config.saturation = value,
        "SetCCHue" => config.hue_deg = value,
        _ => {
            let (channels, suffix) = if let Some(suffix) = name.strip_prefix("SetCCLift") {
                (&mut config.lift, suffix)
            } else if let Some(suffix) = name.strip_prefix("SetCCGamma") {
                (&mut config.gamma, suffix)
            } else {
                (
                    &mut config.gain,
                    name.strip_prefix("SetCCGain").expect("catalog gain"),
                )
            };
            match suffix {
                "R" => channels[0] = value,
                "G" => channels[1] = value,
                "B" => channels[2] = value,
                _ => channels.fill(value),
            }
        }
    }
    Ok(C::SetInputColorCorrection {
        id: input.id,
        config,
    })
}
