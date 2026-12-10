//! Configuration and runtime telemetry for remote Call inputs.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{AudioBusId, CoreError, OutputRoutingSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallVideoPreset {
    Low360p30,
    Standard540p30,
    #[default]
    High720p30,
}

impl CallVideoPreset {
    #[must_use]
    pub const fn width(self) -> u32 {
        match self {
            Self::Low360p30 => 640,
            Self::Standard540p30 => 960,
            Self::High720p30 => 1280,
        }
    }

    #[must_use]
    pub const fn height(self) -> u32 {
        match self {
            Self::Low360p30 => 360,
            Self::Standard540p30 => 540,
            Self::High720p30 => 720,
        }
    }

    #[must_use]
    pub const fn fps(self) -> u32 {
        30
    }

    #[must_use]
    pub const fn bitrate_kbps(self) -> u32 {
        match self {
            Self::Low360p30 => 600,
            Self::Standard540p30 => 1100,
            Self::High720p30 => 1800,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CallReturnAudio {
    MixMinus { bus: AudioBusId },
    Bus { bus: AudioBusId },
    Muted,
}

impl Default for CallReturnAudio {
    fn default() -> Self {
        Self::MixMinus {
            bus: AudioBusId::Master,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSourceConfig {
    pub server_url: String,
    /// Empty uses the active studio room.
    pub room_id: String,
    /// Empty requests a slot on activation.
    pub slot_id: String,
    pub label: String,
    pub return_video: OutputRoutingSource,
    pub return_audio: CallReturnAudio,
    pub return_video_preset: CallVideoPreset,
    pub relay_only: bool,
}

impl CallSourceConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        let authority = self
            .server_url
            .strip_prefix("https://")
            .or_else(|| self.server_url.strip_prefix("http://"))
            .and_then(|url| url.split(['/', '\\', '?', '#']).next());
        if authority.is_none_or(str::is_empty)
            || self.server_url.chars().any(char::is_whitespace)
            || !url::Url::parse(&self.server_url).is_ok_and(|url| url.has_host())
        {
            return Err(CoreError::InvalidParameter {
                field: "server_url",
                detail: "expected an HTTP or HTTPS URL with a host".into(),
            });
        }
        if self.label.chars().count() > 64 {
            return Err(CoreError::InvalidParameter {
                field: "label",
                detail: "expected at most 64 characters".into(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallConnectionState {
    #[default]
    Idle,
    ConnectingSignaling,
    WaitingForGuest,
    Negotiating,
    Connected,
    Reconnecting {
        attempt: u32,
    },
    Error(String),
}

#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CallRuntimeStatus {
    pub state: CallConnectionState,
    pub room_id: Option<String>,
    pub slot_id: Option<String>,
    /// Guest invite link. Redacted in `Debug` and excluded from presets.
    pub join_url: Option<String>,
    pub guest_display_name: Option<String>,
    pub guest_audio_muted: bool,
    pub guest_video_muted: bool,
    pub rtt_ms: Option<f32>,
    pub jitter_ms: Option<f32>,
    pub packet_loss_pct: Option<f32>,
    pub rx_bitrate_kbps: Option<u32>,
    pub tx_bitrate_kbps: Option<u32>,
}

impl fmt::Debug for CallRuntimeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallRuntimeStatus")
            .field("state", &self.state)
            .field("room_id", &self.room_id)
            .field("slot_id", &self.slot_id)
            .field("join_url", &self.join_url.as_ref().map(|_| "<REDACTED>"))
            .field("guest_display_name", &self.guest_display_name)
            .field("guest_audio_muted", &self.guest_audio_muted)
            .field("guest_video_muted", &self.guest_video_muted)
            .field("rtt_ms", &self.rtt_ms)
            .field("jitter_ms", &self.jitter_ms)
            .field("packet_loss_pct", &self.packet_loss_pct)
            .field("rx_bitrate_kbps", &self.rx_bitrate_kbps)
            .field("tx_bitrate_kbps", &self.tx_bitrate_kbps)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CoreCommand, InputCategory, InputId, InputKind, InputSourceConfig, PresetFormat,
        ProductionSettings, StudioEngine, deserialize_preset, serialize_preset,
    };

    const INVITE: &str = "https://call.example.com/join?token=private-guest-token";

    fn config() -> CallSourceConfig {
        CallSourceConfig {
            server_url: "https://call.example.com".into(),
            room_id: "studio".into(),
            slot_id: "guest-1".into(),
            label: "Guest 1".into(),
            return_video: OutputRoutingSource::Program,
            return_audio: CallReturnAudio::default(),
            return_video_preset: CallVideoPreset::default(),
            relay_only: false,
        }
    }

    fn add(engine: &mut StudioEngine, source: InputSourceConfig) -> InputId {
        let id = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: "Input".into(),
                short_title: None,
                category: InputCategory::default(),
                source,
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        id
    }

    fn connected_status() -> CallRuntimeStatus {
        CallRuntimeStatus {
            state: CallConnectionState::Connected,
            room_id: Some("actual-room".into()),
            slot_id: Some("actual-slot".into()),
            join_url: Some(INVITE.into()),
            guest_display_name: Some("Remote guest".into()),
            guest_video_muted: true,
            rtt_ms: Some(25.0),
            ..CallRuntimeStatus::default()
        }
    }

    #[test]
    fn call_input_lifecycle() {
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let id = add(&mut engine, InputSourceConfig::Call(config()));
        let record = engine.state().input_by_id(id).unwrap();
        assert_eq!(record.kind(), InputKind::Call);
        assert!(!record.kind().is_time_based());
        assert!(record.audio.has_audio);
        assert!(!record.audio.auto_mix);
        assert_eq!(engine.state().calls[&id].state, CallConnectionState::Idle);

        engine
            .apply(CoreCommand::ReportCallStatus {
                id,
                status: connected_status(),
            })
            .unwrap();
        let copy = InputId::new();
        engine
            .apply(CoreCommand::DuplicateInput {
                source: id,
                new_id: Some(copy),
                title: None,
            })
            .unwrap();
        assert_eq!(engine.state().calls[&copy], CallRuntimeStatus::default());
        engine.apply(CoreCommand::RemoveInput { id }).unwrap();
        assert!(!engine.state().calls.contains_key(&id));
        assert_eq!(
            engine
                .apply(CoreCommand::ReportCallStatus {
                    id,
                    status: connected_status()
                })
                .unwrap_err(),
            CoreError::InputNotFound(id),
        );

        engine.apply(CoreCommand::ResetStudio).unwrap();
        assert!(engine.state().calls.is_empty());
    }

    #[test]
    fn call_configuration_validates_url_and_unicode_label() {
        for address in [
            "",
            "ftp://example.com",
            "http://",
            "https:///join",
            "https://:1234",
            "https://user@/join",
            "https://?join",
            "http://a b",
            "https://[::1",
        ] {
            let mut config = config();
            config.server_url = address.into();
            assert!(
                matches!(
                    config.validate(),
                    Err(CoreError::InvalidParameter {
                        field: "server_url",
                        ..
                    })
                ),
                "{address:?}"
            );
        }
        let mut config = config();
        config.server_url = "http://[::1]:3000".into();
        config.label = "猫".repeat(64);
        config.validate().unwrap();
        config.label.push('猫');
        assert!(matches!(
            config.validate(),
            Err(CoreError::InvalidParameter { field: "label", .. })
        ));
    }

    #[test]
    fn call_commands_edit_only_call_inputs() {
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let id = add(&mut engine, InputSourceConfig::Call(config()));
        let blank = add(&mut engine, InputSourceConfig::Blank);
        let audio = CallReturnAudio::Bus {
            bus: AudioBusId::BusB,
        };
        let preset = CallVideoPreset::Standard540p30;
        let commands = |id| {
            [
                CoreCommand::SetCallReturnVideo {
                    id,
                    source: OutputRoutingSource::Input(blank),
                },
                CoreCommand::SetCallReturnAudio { id, audio },
                CoreCommand::SetCallVideoPreset { id, preset },
                CoreCommand::SetCallRelayOnly {
                    id,
                    relay_only: true,
                },
            ]
        };
        let before = engine.snapshot();
        for command in commands(blank)
            .into_iter()
            .chain([CoreCommand::ReportCallStatus {
                id: blank,
                status: connected_status(),
            }])
        {
            assert!(matches!(
                engine.apply(command),
                Err(CoreError::InvalidOperation(_))
            ));
            assert_eq!(engine.state(), &before);
        }
        engine.apply(CoreCommand::MarkPresetSaved).unwrap();
        for command in commands(id) {
            engine.apply(command).unwrap();
        }
        assert!(engine.state().preset_dirty);
        assert_eq!(
            engine.state().input_by_id(id).unwrap().source,
            InputSourceConfig::Call(CallSourceConfig {
                return_video: OutputRoutingSource::Input(blank),
                return_audio: audio,
                return_video_preset: preset,
                relay_only: true,
                ..config()
            }),
        );
        engine
            .apply(CoreCommand::RemoveInput { id: blank })
            .unwrap();
        assert!(matches!(&engine.state().input_by_id(id).unwrap().source,
            InputSourceConfig::Call(config) if config.return_video == OutputRoutingSource::Program));
    }

    #[test]
    fn call_status_is_ephemeral_and_debug_redacts_invite() {
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let source = InputSourceConfig::Call(config());
        let id = add(&mut engine, source.clone());
        engine.apply(CoreCommand::MarkPresetSaved).unwrap();
        let status = connected_status();
        let command = CoreCommand::ReportCallStatus {
            id,
            status: status.clone(),
        };
        let debug = format!("{command:?}");
        assert!(debug.contains("join_url: Some(\"<REDACTED>\")"));
        assert!(!debug.contains(INVITE));
        assert!(format!("{:?}", CallRuntimeStatus::default()).contains("join_url: None"));
        let revision = engine.revision();
        engine.apply(command.clone()).unwrap();
        assert_eq!(engine.state().calls[&id], status);
        assert_eq!(engine.revision(), revision + 1);
        engine.apply(command).unwrap();
        assert_eq!(engine.revision(), revision + 1);
        assert!(!engine.state().preset_dirty);

        let preset = engine.export_preset("Calls", "");
        for format in [PresetFormat::Json, PresetFormat::Toml] {
            engine
                .apply(CoreCommand::ReportCallStatus {
                    id,
                    status: status.clone(),
                })
                .unwrap();
            let omx = serialize_preset(&preset, format).unwrap();
            for transient in [
                "join_url",
                "actual-room",
                "actual-slot",
                "Remote guest",
                INVITE,
            ] {
                assert!(!omx.contains(transient), "{format:?} leaked {transient}");
            }
            let loaded = deserialize_preset(&omx, format).unwrap();
            engine
                .apply(CoreCommand::LoadPreset {
                    preset: Box::new(loaded),
                })
                .unwrap();
            assert!(engine.state().calls.is_empty());
            assert_eq!(engine.state().input_by_id(id).unwrap().source, source);
        }
    }
}
