use crate::ApiError;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseInsensitiveParams(BTreeMap<String, String>);

impl<K: AsRef<str>, V: Into<String>> FromIterator<(K, V)> for CaseInsensitiveParams {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self(
            iter.into_iter()
                .map(|(k, v)| (k.as_ref().to_ascii_lowercase(), v.into()))
                .collect(),
        )
    }
}

impl CaseInsensitiveParams {
    #[must_use]
    pub fn from_query(raw: &str) -> Self {
        form_urlencoded::parse(raw.as_bytes()).collect()
    }
    pub fn from_json(value: &Value) -> Result<Self, ApiError> {
        value
            .as_object()
            .ok_or_else(|| ApiError::invalid("body", "expected a JSON object"))?
            .iter()
            .map(|(key, v)| {
                let value = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(_) | Value::Bool(_) => v.to_string(),
                    _ => {
                        return Err(ApiError::invalid(
                            "body",
                            "expected string, number or boolean parameter",
                        ));
                    }
                };
                Ok((key, value))
            })
            .collect()
    }
    /// Apply query overrides after decoding the request body.
    pub fn merge(&mut self, overrides: Self) {
        self.0.extend(overrides.0);
    }
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(&key.to_ascii_lowercase()).map(String::as_str)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionParams {
    pub function: String,
    pub input: String,
    pub value: String,
    pub duration: Option<u32>,
    pub selected_name: String,
    pub selected_index: Option<i32>,
    pub mix: String,
    pub channel: String,
    pub extra: String,
    pub format: Option<String>,
}
pub fn extract_function_params(p: &CaseInsensitiveParams) -> Result<FunctionParams, ApiError> {
    let function = p
        .get("Function")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or(ApiError::MissingFunction)?;
    let duration = p
        .get("Duration")
        .map(|v| {
            let value = v
                .parse::<i64>()
                .map_err(|_| ApiError::invalid("Duration", "expected integer milliseconds"))?;
            u32::try_from(value)
                .ok()
                .filter(|d| *d <= 30_000)
                .ok_or_else(|| ApiError::range("Duration", "expected milliseconds in 0..=30000"))
        })
        .transpose()?;
    let selected_index = p
        .get("SelectedIndex")
        .map(|v| {
            v.parse()
                .map_err(|_| ApiError::invalid("SelectedIndex", "expected a signed integer"))
        })
        .transpose()?;
    let string = |key| p.get(key).unwrap_or_default().to_owned();
    Ok(FunctionParams {
        function: function.into(),
        input: string("Input"),
        value: string("Value"),
        duration,
        selected_index,
        selected_name: string("SelectedName"),
        mix: p.get("Mix").unwrap_or("0").into(),
        // The shared runtime has one channel selector. DSP presets name it Bus.
        channel: if function.eq_ignore_ascii_case("ApplyAudioDspPreset") {
            string("Bus")
        } else {
            string("Channel")
        },
        extra: string("Extra"),
        format: p.get("format").map(str::to_owned),
    })
}
pub fn parse_mix_indices(raw: &str) -> Result<Vec<u8>, ApiError> {
    raw.split(',')
        .map(|s| {
            s.trim()
                .parse::<u8>()
                .ok()
                .filter(|i| *i <= 3)
                .ok_or_else(|| ApiError::invalid("Mix", "expected indices in 0..=3"))
        })
        .collect()
}

fn finite(raw: &str, param: &'static str) -> Result<f32, ApiError> {
    raw.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| ApiError::invalid(param, "expected a finite number"))
}

pub fn parse_relative_or_abs_f32(
    raw: &str,
    current: f32,
    min: f32,
    max: f32,
    param_name: &'static str,
) -> Result<f32, ApiError> {
    let raw = raw.trim();
    let value = if let Some(delta) = raw.strip_prefix("+=") {
        current + finite(delta, param_name)?
    } else if let Some(delta) = raw.strip_prefix("-=") {
        current - finite(delta, param_name)?
    } else {
        finite(raw, param_name)?
    };
    if !value.is_finite() || !min.is_finite() || !max.is_finite() || min > max {
        return Err(ApiError::invalid(param_name, "invalid value or bounds"));
    }
    Ok(value.clamp(min, max))
}
pub fn parse_volume_fade_value(raw: &str) -> Result<(f32, u32), ApiError> {
    let (volume, duration) = raw
        .split_once(',')
        .ok_or_else(|| ApiError::invalid("Value", "expected volume,duration"))?;
    let duration = duration
        .trim()
        .parse::<u32>()
        .map_err(|_| ApiError::invalid("Value", "expected unsigned fade duration"))?;
    Ok((
        finite(volume, "Value")?.clamp(0.0, 100.0),
        duration.clamp(1, 60_000),
    ))
}
pub fn parse_hex_rgba(raw: &str) -> Result<[u8; 4], ApiError> {
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    let invalid = || ApiError::invalid("Value", "expected #RRGGBB or #RRGGBBAA");
    if !matches!(hex.len(), 6 | 8) || !hex.is_ascii() {
        return Err(invalid());
    }
    let mut rgba = [255; 4];
    for (i, channel) in rgba.iter_mut().take(hex.len() / 2).enumerate() {
        let pair = &hex[2 * i..2 * i + 2];
        if !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        *channel = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
    }
    Ok(rgba)
}

#[must_use]
pub fn substitute_dynamic_value<'a>(
    raw_value: &'a str,
    dynamic_values: &'a [String; 4],
    is_set_dynamic_value_fn: bool,
) -> &'a str {
    if !is_set_dynamic_value_fn {
        for ((short, long), value) in [
            ("Dynamic1", "DynamicValue1"),
            ("Dynamic2", "DynamicValue2"),
            ("Dynamic3", "DynamicValue3"),
            ("Dynamic4", "DynamicValue4"),
        ]
        .into_iter()
        .zip(dynamic_values)
        {
            if raw_value.eq_ignore_ascii_case(short) || raw_value.eq_ignore_ascii_case(long) {
                return value;
            }
        }
    }
    raw_value
}
