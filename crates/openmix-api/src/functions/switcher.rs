use super::{Resolve, integer, resolve_input, suffix_number};
use crate::ApiError;
use openmix_core::{CoreCommand as C, MixId, OverlayChannel, TransitionKind, TransitionSlotIndex};

fn effect(name: &str) -> Option<TransitionKind> {
    TransitionKind::ALL
        .into_iter()
        .find(|kind| format!("{kind:?}").eq_ignore_ascii_case(name))
}

pub(super) fn commands(r: &Resolve<'_>) -> Result<Vec<C>, ApiError> {
    let mix = r.mix;
    let name = r.name;
    let duration = r.params.duration.filter(|d| *d > 0);
    if let Some(suffix) = name
        .strip_prefix("OverlayInput")
        .or_else(|| name.strip_prefix("PreviewOverlayInput"))
    {
        if suffix == "AllOff" {
            return Ok(vec![C::OverlayAllOff {
                immediate: r.value.eq_ignore_ascii_case("immediate"),
            }]);
        }
        let channel =
            OverlayChannel::from_number(suffix.as_bytes()[0] - b'0').expect("catalog channel");
        let input = || resolve_input(r.snapshot, MixId::Main, &r.params.input);
        return Ok(vec![match &suffix[1..] {
            "" if name.starts_with("Preview") => C::OverlayPreview {
                channel,
                input: input()?,
            },
            "" => C::OverlayToggle {
                channel,
                input: input()?,
            },
            "In" => C::OverlayIn {
                channel,
                input: input()?,
            },
            "Out" => C::OverlayOut { channel },
            "Off" => C::OverlayOff { channel },
            "Last" => C::OverlayLast { channel },
            "Zoom" => C::OverlayZoom { channel },
            _ => unreachable!(),
        }]);
    }
    if name.starts_with("SetTransition") {
        let slot = TransitionSlotIndex::from_number(suffix_number(name)).expect("catalog slot");
        let mut config = r.snapshot.transitions.slots[slot.index()];
        if name.starts_with("SetTransitionEffect") {
            config.effect = effect(r.value.trim())
                .ok_or_else(|| ApiError::invalid("Value", "unknown transition effect"))?;
        } else {
            config.duration_ms = integer(r.value)?;
        }
        return Ok(vec![C::ConfigureTransitionSlot { config }]);
    }
    let bus = r.snapshot.mix(mix);
    Ok(vec![match name {
        "Cut" => {
            if let Some(input) = r.optional_input()? {
                return Ok(vec![C::SetPreview { mix, input }, C::Cut { mix }]);
            }
            C::Cut { mix }
        }
        "CutDirect" => C::CutDirect {
            mix,
            input: r.id()?,
        },
        "QuickPlay" => C::QuickPlay {
            mix,
            input: r.id()?,
        },
        "SetFader" => C::SetTBar {
            mix,
            position: bus
                .tbar
                .raw_to_logical(r.number()?.clamp(0.0, 255.0) / 255.0),
        },
        "ReverseTransition" => C::ReverseTransition { mix },
        "CancelTransition" => C::CancelTransition { mix },
        "FadeToBlack" if duration.is_some() => C::SetFadeToBlack {
            active: !bus.fade_to_black.active,
            duration_ms: duration,
        },
        "FadeToBlack" => C::ToggleFadeToBlack,
        name if name.starts_with("Transition") => C::TriggerTransitionSlot {
            mix,
            transition_slot: TransitionSlotIndex::from_number(suffix_number(name))
                .expect("catalog slot"),
            target_input: r.optional_input()?,
        },
        _ => C::StartTransition {
            mix,
            kind: effect(name).expect("catalog transition"),
            duration_ms: duration.or_else(|| (!name.starts_with("Stinger")).then_some(500)),
            target_input: r.optional_input()?,
        },
    }])
}
