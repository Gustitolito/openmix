pub mod xpath;

#[must_use]
pub const fn format_xml_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

#[must_use]
pub fn format_xml_float(value: f32) -> String {
    if !value.is_finite() {
        return "0".into();
    }
    let rounded = format!("{value:.4}");
    let trimmed = rounded.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        "0".into()
    } else {
        trimmed.into()
    }
}
mod snapshot;
pub use snapshot::render_snapshot;
