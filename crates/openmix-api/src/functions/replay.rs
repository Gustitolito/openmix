use std::time::Duration;

use openmix_core::{
    CoreCommand as C, MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, ReplayEventId, ReplayState,
};

use super::{Resolve, integer};
use crate::{
    ApiError,
    replay_params::{bank_index, camera_index, channel_value},
};

pub(super) fn command(ctx: &Resolve<'_>) -> Result<C, ApiError> {
    let state = &ctx.snapshot.replay;
    let channel = state.selected_channel;
    let bank = state.selected_bank;
    let value = ctx.value.trim();
    let to_air = ctx.name.ends_with("ToOutput");
    Ok(match ctx.name {
        "ReplayStartRecording" | "ReplayStopRecording" | "ReplayToggleRecording" => {
            C::SetReplayRecording {
                active: match ctx.name {
                    "ReplayStartRecording" => true,
                    "ReplayStopRecording" => false,
                    _ => !state.recording,
                },
            }
        }
        "ReplayMarkIn" => C::ReplayMarkIn { at_ms: None },
        "ReplayMarkOut" => C::ReplayMarkOut {
            at_ms: None,
            name: None,
            bank: None,
            camera: None,
            speed: None,
        },
        "ReplayMarkInOut" => C::ReplayMarkLastSeconds {
            seconds: if value.is_empty() {
                state.config.default_clip_seconds
            } else {
                integer(value)?
            },
            name: None,
            bank: None,
            camera: None,
            speed: None,
        },
        "ReplayMarkCancel" => C::ReplayMarkCancel,
        "ReplayPlay" => C::ReplayChannelPlay { channel },
        "ReplayPause" => C::ReplayChannelPause { channel },
        "ReplayPlayPause" => C::ReplayChannelTogglePlayPause { channel },
        "ReplayStop" => C::ReplayChannelStop {
            channel,
            return_to_live: false,
        },
        "ReplayPlayLastEvent" | "ReplayPlayLastEventToOutput" => C::ReplayPlayLastEvent {
            channel,
            camera: None,
            speed: None,
            to_air,
        },
        "ReplayPlayEventByIndex" | "ReplayPlayEventByIndexToOutput" => C::ReplayPlayEvent {
            channel,
            event_id: event_at_index(state, value)?,
            camera: None,
            speed: None,
            to_air,
        },
        "ReplayPlayAllEvents" | "ReplayPlayAllEventsToOutput" => C::ReplayPlayBank {
            channel,
            bank,
            to_air,
        },
        "ReplaySetQuadView" | "ReplayToggleQuadView" => return quad_command(ctx),
        "ReplaySetSpeed" => C::ReplayChannelSetSpeed {
            channel,
            speed: ctx.number()?,
        },
        "ReplayChangeSpeed" => C::ReplayChannelSetSpeed {
            channel,
            speed: (state.channels[channel.index()].speed + ctx.number()?)
                .clamp(MIN_REPLAY_SPEED, MAX_REPLAY_SPEED),
        },
        "ReplaySelectCamera" => C::ReplayChannelSelectCamera {
            channel,
            camera: camera_index(integer(value)?)?,
        },
        "ReplayJumpFrames" => C::ReplayChannelStepFrames {
            channel,
            delta_frames: integer(value)?,
        },
        "ReplayJumpSeconds" => C::ReplayChannelJumpRelative {
            channel,
            delta_ms: seconds_to_ms(value)?,
        },
        "ReplayLive" => C::ReplayChannelGoLive { channel },
        "ReplaySelectBank" => C::SelectReplayBank {
            bank: bank_index(integer(value)?)?,
        },
        "ReplaySelectChannel" => C::SelectReplayChannel {
            channel: channel_value(value)?,
        },
        "ReplayTransitionToAir" => C::ReplayTransitionToAir { channel },
        "ReplayReturnToLive" => C::ReplayReturnToLive { channel },
        _ => return Err(ApiError::UnknownFunction(ctx.name.into())),
    })
}

fn quad_command(ctx: &Resolve<'_>) -> Result<C, ApiError> {
    let state = &ctx.snapshot.replay;
    let channel = if ctx.params.channel.trim().is_empty() {
        state.selected_channel
    } else {
        channel_value(ctx.params.channel.trim())?
    };
    let enabled = if ctx.name == "ReplayToggleQuadView" {
        !state.channels[channel.index()].quad_view
    } else {
        match ctx.value.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "on" => true,
            "false" | "0" | "off" => false,
            _ => return Err(ApiError::invalid("Value", "expected a boolean")),
        }
    };
    Ok(C::ReplaySetQuadView { channel, enabled })
}

fn event_at_index(state: &ReplayState, value: &str) -> Result<ReplayEventId, ApiError> {
    integer::<usize>(value)?
        .checked_sub(1)
        .and_then(|index| {
            state
                .events
                .iter()
                .filter(|event| event.bank == state.selected_bank)
                .nth(index)
        })
        .map(|event| event.id)
        .ok_or_else(|| {
            ApiError::range(
                "Value",
                "no replay event at this index in the selected bank",
            )
        })
}

fn seconds_to_ms(value: &str) -> Result<i64, ApiError> {
    let seconds = value
        .parse::<f64>()
        .map_err(|_| ApiError::invalid("Value", "expected signed seconds"))?;
    let milliseconds = Duration::try_from_secs_f64(seconds.abs())
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or_else(|| ApiError::range("Value", "seconds exceed the supported range"))?;
    Ok(if seconds.is_sign_negative() {
        -milliseconds
    } else {
        milliseconds
    })
}
