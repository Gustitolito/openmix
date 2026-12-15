use openmix_core::{CoreCommand, MAX_PTZ_PRESETS};
use openmix_video::{PtzFocusCommand, VideoCommand};

use super::{ApiDispatcher, Resolve};
use crate::{ApiError, VirtualCameraConfig, http::browser};

pub(super) async fn virtual_camera(
    dispatcher: &ApiDispatcher,
    context: &Resolve<'_>,
) -> Result<(), ApiError> {
    let sink = dispatcher.sink();
    let active = match context.name {
        "StartVirtualCamera" => true,
        "StopVirtualCamera" => false,
        _ => !sink.virtual_camera_status().active,
    };
    sink.configure_virtual_camera(VirtualCameraConfig {
        active: Some(active),
        ..Default::default()
    })
    .await
}

pub(super) fn browser(
    dispatcher: &ApiDispatcher,
    context: &Resolve<'_>,
) -> Result<Vec<CoreCommand>, ApiError> {
    let id = context.id()?;
    let config = browser::config(context.snapshot, id)?;
    if context.name == "BrowserReload" {
        dispatcher
            .sink()
            .dispatch_ecosystem_action(VideoCommand::BrowserReload { id })?;
        return Ok(Vec::new());
    }
    let mut config = config.clone();
    config.url = context.value.into();
    browser::validate(&config)?;
    Ok(vec![CoreCommand::UpdateWebBrowserConfig { id, config }])
}

pub(super) fn ptz(dispatcher: &ApiDispatcher, context: &Resolve<'_>) -> Result<(), ApiError> {
    let record = context.record()?;
    let id = record.id;
    let config = record
        .ptz
        .as_ref()
        .filter(|config| config.enabled)
        .ok_or_else(|| ApiError::invalid("Input", "PTZ is disabled"))?;
    let speed = || {
        let value = if context.value.is_empty() {
            config.default_speed
        } else {
            context.number()?
        };
        if (0.0..=1.0).contains(&value) {
            Ok(value)
        } else {
            Err(ApiError::invalid("Value", "expected speed in 0..=1"))
        }
    };
    let command = match context.name {
        "PTZHome" => VideoCommand::PtzHome { id },
        "PTZStop" | "PTZZoomStop" => VideoCommand::PtzStop { id },
        "PTZFocusAuto" | "PTZFocusNear" | "PTZFocusFar" => VideoCommand::PtzFocus {
            id,
            mode: match context.name {
                "PTZFocusNear" => PtzFocusCommand::Near(speed()?),
                "PTZFocusFar" => PtzFocusCommand::Far(speed()?),
                _ => PtzFocusCommand::Auto,
            },
        },
        "PTZRecallPreset" | "PTZSavePreset" => {
            let (number, name) = context
                .value
                .split_once(',')
                .map_or((context.value, None), |(slot, name)| {
                    (slot, Some(name.trim().to_owned()))
                });
            let slot = number
                .trim()
                .parse()
                .ok()
                .filter(|slot| (1..=MAX_PTZ_PRESETS).contains(slot))
                .ok_or_else(|| ApiError::invalid("Value", "expected a preset slot in 1..=16"))?;
            if context.name == "PTZSavePreset" {
                VideoCommand::PtzSavePreset { id, slot, name }
            } else {
                VideoCommand::PtzRecallPreset { id, slot }
            }
        }
        name => {
            let speed = speed()?;
            let [pan, tilt, zoom] = match name {
                "PTZMoveUp" => [0., 1., 0.],
                "PTZMoveDown" => [0., -1., 0.],
                "PTZMoveLeft" => [-1., 0., 0.],
                "PTZMoveRight" => [1., 0., 0.],
                "PTZMoveUpLeft" => [-1., 1., 0.],
                "PTZMoveUpRight" => [1., 1., 0.],
                "PTZMoveDownLeft" => [-1., -1., 0.],
                "PTZMoveDownRight" => [1., -1., 0.],
                "PTZZoomIn" => [0., 0., 1.],
                "PTZZoomOut" => [0., 0., -1.],
                _ => unreachable!("PTZ shortcut catalog"),
            }
            .map(|axis| axis * speed);
            VideoCommand::PtzMove {
                id,
                pan,
                tilt,
                zoom,
            }
        }
    };
    dispatcher.sink().dispatch_ecosystem_action(command)
}
