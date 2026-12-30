mod macros;
#[cfg(feature = "midi-backend")]
pub mod midi_native;
mod mock;
pub mod model;
pub mod osc_udp;
mod runtime;
use crate::ApiError;
#[cfg(feature = "midi-backend")]
pub use midi_native::NativeMidiBackend;
pub use mock::{MockMidiBackend, MockOscBackend};
pub use model::*;
pub use osc_udp::{
    MAX_OSC_BUNDLE_DEPTH, MAX_OSC_PACKET_BYTES, OscArg, OscMessage, UdpOscBackend,
    decode_osc_packet, encode_osc_bundle, encode_osc_message,
};
pub use runtime::ShortcutEngine;
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

const TRANSITIONS: &[&str] = &[
    "Cut",
    "CutDirect",
    "ActiveInput",
    "FadeToBlack",
    "QuickPlay",
    "Fade",
    "Zoom",
    "Wipe",
    "Slide",
    "Fly",
    "CrossZoom",
    "FlyRotate",
    "Cube",
    "CubeZoom",
    "VerticalWipe",
    "VerticalSlide",
    "Merge",
    "WipeReverse",
    "SlideReverse",
    "Stinger1",
    "Stinger2",
    "Stinger3",
    "Stinger4",
    "Stinger5",
    "Stinger6",
    "Stinger7",
    "Stinger8",
    "Transition1",
    "Transition2",
    "Transition3",
    "Transition4",
    "SetFader",
    "ReverseTransition",
    "CancelTransition",
];

pub fn validate_shortcut_rule(rule: &ShortcutRule) -> Result<(), ApiError> {
    if matches!(
        rule.trigger,
        TriggerSource::InputEvent {
            kind: InputTriggerKind::OnTransitionIn | InputTriggerKind::OnTransitionOut,
            ..
        }
    ) && rule.action.mix == MixId::Main
        && TRANSITIONS
            .iter()
            .any(|name| name.eq_ignore_ascii_case(rule.action.function.trim()))
    {
        return Err(ApiError::invalid(
            "function",
            "transition triggers cannot initiate a main-mix transition",
        ));
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct TriggerRateLimiter {
    executions: HashMap<Uuid, VecDeque<Instant>>,
}
impl TriggerRateLimiter {
    /// Check an automated input event using a monotonic clock.
    pub fn check_and_record(&mut self, rule_id: Uuid, now: Instant) -> bool {
        let times = self.executions.entry(rule_id).or_default();
        while times
            .front()
            .is_some_and(|time| now.checked_duration_since(*time) >= Some(Duration::from_secs(10)))
        {
            times.pop_front();
        }
        if times.len() >= 5 {
            tracing::warn!(%rule_id,"suppressing repeated input trigger");
            return false;
        }
        times.push_back(now);
        true
    }
    pub fn remove_rule(&mut self, rule_id: Uuid) {
        self.executions.remove(&rule_id);
    }
}

#[derive(Debug, Default)]
pub struct ControlRateLimiter {
    buckets: HashMap<String, (f64, Instant)>,
}
impl ControlRateLimiter {
    const RATE_PER_SEC: f64 = 120.0;
    const BURST: f64 = 64.0;

    /// Dedicated token-bucket limiter for continuous MIDI/OSC controls
    /// (`120 msgs/sec`, burst `64` per source key).
    pub fn check_and_record(&mut self, key: &str, now: Instant) -> bool {
        let entry = self
            .buckets
            .entry(key.to_owned())
            .or_insert((Self::BURST, now));
        let elapsed = now
            .checked_duration_since(entry.1)
            .map_or(0.0, |d| d.as_secs_f64());
        entry.0 = elapsed
            .mul_add(Self::RATE_PER_SEC, entry.0)
            .min(Self::BURST);
        entry.1 = now;
        if entry.0 < 1.0 {
            return false;
        }
        entry.0 -= 1.0;
        true
    }
}

/// Returns a raw normalized lever position for `SetFader`. The caller applies the current mix inversion.
#[must_use]
pub fn scale_normalized_control_value(function: &str, norm_0_1: f32) -> Option<f32> {
    if !norm_0_1.is_finite() {
        return None;
    }
    let n = norm_0_1.clamp(0.0, 1.0);
    match function.to_ascii_lowercase().as_str() {
        "setvolume"
        | "setmastervolume"
        | "setbusavolume"
        | "setbusbvolume"
        | "setbuscvolume"
        | "setbusdvolume"
        | "setbusevolume"
        | "setbusfvolume"
        | "setbusgvolume"
        | "setheadphonesvolume" => Some(n * 100.0),
        "setbalance" => Some(n.mul_add(2.0, -1.0)),
        "setpanx" | "setpany" => Some(n.mul_add(8.0, -4.0)),
        "setzoom" => Some(n * 10.0),
        "setfader" => Some(n),
        _ => None,
    }
}
