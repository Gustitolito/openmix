use crate::{EncoderPreference, PixelFormat, VideoCodec};
use openmix_core::{AudioBusId, FrameRate, InputId, OutputRoutingSource};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// Runtime credentials for the native Call signaling client.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct CallServerConfig {
    pub server_url: String,
    pub host_api_key: String,
}

impl std::fmt::Debug for CallServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let origin = url::Url::parse(&self.server_url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .map(|url| url.origin().ascii_serialization());
        f.debug_struct("CallServerConfig")
            .field("server_url", &origin.as_deref().unwrap_or("<REDACTED>"))
            .field("host_api_key", &"<REDACTED>")
            .finish()
    }
}

/// Runtime configuration and device commands accepted by `VideoEngine::dispatch`
/// (referenced directly by `openmix_ui::UiBackend::dispatch_video` in `SPEC-06`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum VideoCommand {
    BrowserPreview {
        id: InputId,
        visible: bool,
    },
    BrowserReload {
        id: InputId,
    },
    BrowserNavigate {
        id: InputId,
        url: String,
    },
    BrowserSetCustomCss {
        id: InputId,
        css: String,
    },
    BrowserMouse {
        id: InputId,
        event: openmix_core::BrowserMouseEvent,
    },
    BrowserKey {
        id: InputId,
        event: openmix_core::BrowserKeyEvent,
    },
    PtzMove {
        id: openmix_core::InputId,
        pan: f32,
        tilt: f32,
        zoom: f32,
    },
    PtzStop {
        id: openmix_core::InputId,
    },
    PtzFocus {
        id: openmix_core::InputId,
        mode: crate::PtzFocusCommand,
    },
    PtzHome {
        id: openmix_core::InputId,
    },
    PtzRecallPreset {
        id: openmix_core::InputId,
        slot: u8,
    },
    PtzSavePreset {
        id: openmix_core::InputId,
        slot: u8,
        name: Option<String>,
    },
    DiscoverPtzCameras,
    RescanPlugins,
    ExportReplayClip {
        event_id: openmix_core::ReplayEventId,
        camera: u8,
        speed: f32,
        output_path: PathBuf,
    },
    /// Re-enumerates hardware capture devices, audio-capable video cards, external plugins,
    /// and hardware codec capabilities on a background thread without blocking callers.
    RefreshDevices,
    /// Atomically updates the complete output sink configuration (streaming profiles 1..=3,
    /// program/dual recording, ISO Recorder settings, and external/virtual-camera target).
    UpdateOutputConfig {
        config: OutputSinkConfig,
    },
    /// Updates a single streaming channel profile (`channel` in `1..=3`).
    UpdateStreamProfile {
        channel: u8,
        profile: StreamOutputProfile,
    },
    /// Updates program recording configuration.
    UpdateRecordingConfig {
        config: RecordingConfig,
    },
    /// Updates ISO Recorder encoding/container/directory settings.
    UpdateIsoRecorderConfig {
        config: IsoRecorderConfig,
    },
    /// Updates external / virtual-camera sink configuration.
    UpdateExternalOutputConfig {
        config: ExternalOutputConfig,
    },
    /// Requests an immediate IDR keyframe on an active stream (`Some(1..=3)`) or all active streams (`None`).
    ForceKeyframe {
        channel: Option<u8>,
    },
    #[serde(skip)]
    UpdateCallServerConfig {
        config: CallServerConfig,
    },
    RotateCallInvite {
        id: InputId,
    },
    KickCallGuest {
        id: InputId,
    },
    SendCallCue {
        id: InputId,
        text: String,
    },
}

/// Complete persisted/runtime configuration bundle for all `openmix-video` output sinks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSinkConfig {
    pub streams: [StreamOutputProfile; 3],
    pub recording: RecordingConfig,
    pub dual_recording: Option<RecordingConfig>,
    pub iso_recorder: IsoRecorderConfig,
    pub external: ExternalOutputConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RateControlMode {
    /// Strict Constant Bitrate (`VBV maxrate == bitrate`, `bufsize = 2 * bitrate`, NAL filler enabled).
    #[default]
    Cbr,
    /// Constrained Variable Bitrate (`bitrate` target, `max_bitrate_kbps` cap).
    Vbr { max_bitrate_kbps: u32 },
    /// Constant Quality / CRF for high-efficiency local recording (`14..=35`, default `18`).
    Crf { crf: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum H264Profile {
    Baseline,
    Main,
    #[default]
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AudioEncoderCodec {
    #[default]
    AacLc,
    Opus,
    PcmS16Le, // Supported in MKV / MOV
    PcmS24Le, // Supported in MKV / MOV
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VideoEncodeSettings {
    pub encoder: EncoderPreference, // default AutoHw
    pub codec: VideoCodec,          // default H264
    pub h264_profile: H264Profile,  // default High
    /// Target output width (`None` => inherit `ProductionSettings::width`).
    pub width: Option<u32>,
    /// Target output height (`None` => inherit `ProductionSettings::height`).
    pub height: Option<u32>,
    /// Target output frame rate (`None` => inherit `ProductionSettings::frame_rate`).
    pub fps: Option<FrameRate>,
    pub bitrate_kbps: u32, // default 6_000 for stream, 25_000 for record (valid 200..=250_000)
    pub rate_control: RateControlMode,
    /// Keyframe interval in seconds (default `2` seconds for streaming/fMP4; valid `1..=10`).
    pub keyframe_interval_secs: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StreamEgressProtocol {
    #[default]
    Rtmp, // rtmp:// (FLV mux; Enhanced RTMP fourcc enabled automatically for Hevc/Av1)
    Rtmps,         // rtmps:// (TLS 1.2/1.3 over TCP)
    SrtCaller,     // srt://host:port?mode=caller (MPEG-TS mux)
    SrtListener,   // srt://0.0.0.0:port?mode=listener (MPEG-TS mux)
    SrtRendezvous, // srt://host:port?mode=rendezvous (MPEG-TS mux)
}

/// Streaming profile for one of the 3 simultaneous stream channels (`1..=3`).
/// SECURITY INVARIANT: Implements manual secret-redacting `std::fmt::Debug` so `stream_key`,
/// `srt_passphrase`, and URL query credentials (`passphrase=...`, `token=...`, `key=...`) are
/// ALWAYS formatted as `"<REDACTED>"` and never leak into logs or error messages (`AC-VID-14`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamOutputProfile {
    /// 1-based channel number (`1`, `2`, or `3`), matching `SPEC-01` §1.1 & §2.3.
    pub channel: u8,
    pub enabled: bool,
    pub label: String,
    pub video_source: OutputRoutingSource, // default OutputRoutingSource::Program
    pub protocol: StreamEgressProtocol,
    /// Server ingest base URL (e.g. `"rtmps://a.rtmp.youtube.com/live2"` or `"srt://ingest.example:9000"`).
    pub url: String,
    /// Stream key (for RTMP/RTMPS) or SRT `streamid` (redacted in `Debug` & logs!).
    pub stream_key: String,
    pub srt_latency_ms: u32,            // default 120 ms (valid 20..=8_000)
    pub srt_passphrase: Option<String>, // Optional AES-128/256 passphrase (10..=79 chars; redacted in `Debug`!)
    pub video: VideoEncodeSettings,
    pub audio_bus: AudioBusId, // default AudioBusId::Master; any Master or BusA..BusG
    pub audio_codec: AudioEncoderCodec, // default AacLc
    pub audio_bitrate_kbps: u32, // default 160 (valid 64..=320)
}

impl std::fmt::Debug for StreamOutputProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hide = |text: String| {
            self.srt_passphrase
                .iter()
                .chain(std::iter::once(&self.stream_key))
                .filter(|secret| !secret.is_empty())
                .fold(text, |text, secret| text.replace(secret, "<REDACTED>"))
        };
        f.debug_struct("StreamOutputProfile")
            .field("channel", &self.channel)
            .field("enabled", &self.enabled)
            .field("label", &hide(self.label.clone()))
            .field("video_source", &self.video_source)
            .field("protocol", &self.protocol)
            .field("url", &hide(redact_media_url(&self.url)))
            .field(
                "stream_key",
                &if self.stream_key.is_empty() {
                    ""
                } else {
                    "<REDACTED>"
                },
            )
            .field("srt_latency_ms", &self.srt_latency_ms)
            .field(
                "srt_passphrase",
                &self.srt_passphrase.as_ref().map(|_| "<REDACTED>"),
            )
            .field("video", &self.video)
            .field("audio_bus", &self.audio_bus)
            .field("audio_codec", &self.audio_codec)
            .field("audio_bitrate_kbps", &self.audio_bitrate_kbps)
            .finish()
    }
}

use openmix_core::StreamStatus;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StreamStats {
    pub channel: u8, // 1..=3
    pub status: StreamStatus,
    pub active_encoder: Option<EncoderPreference>,
    pub uptime_ms: u64,
    pub bytes_sent: u64,
    pub frames_encoded: u64,
    pub frames_dropped_encode: u64,
    pub frames_dropped_network: u64,
    pub measured_bitrate_kbps: u32,
    pub target_bitrate_kbps: u32,
    pub rtt_ms: Option<f32>,
    pub reconnect_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RecordingContainer {
    /// Matroska (`.mkv`): Crash-safe cluster streaming; supports multi-track AAC/Opus/PCM + H.264/HEVC/AV1/ProRes.
    #[default]
    Mkv,
    /// Fragmented ISO BMFF (`.mp4`): Written with `empty_moov + default_base_moof + frag_keyframe`
    /// every GOP (`1..2 s`) so power loss or OS crash loses at most the final in-flight GOP!
    FragmentedMp4,
    /// ``QuickTime`` (`.mov`): NLE post-production container (``ProRes`` 422 / H.264 / PCM) with periodic fragment flush.
    Mov,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RecordingConfig {
    pub directory: PathBuf,
    /// Filename stem pattern supporting `{date}`, `{time}`, `{preset}`, `{mix}`, `{seq}` tokens.
    /// Default: `"OpenMix_{date}_{time}_{seq}"` (sanitized against path traversal `..` / `\` / `/`).
    pub filename_template: String,
    pub container: RecordingContainer,     // default Mkv
    pub video_source: OutputRoutingSource, // default OutputRoutingSource::Program
    pub video: VideoEncodeSettings,        // default AutoHw H264 25_000 kbps
    /// Primary audio track (`Track 1`) bus selection (`Master` or `BusA`..`BusG`).
    pub primary_audio_bus: AudioBusId, // default AudioBusId::Master
    /// Optional additional isolated audio tracks muxed into the same MKV/MOV/fMP4 file
    /// (e.g. `[BusA, BusB]` for clean dialogue + clean SFX stems in NLE post-production!).
    pub additional_audio_buses: Vec<AudioBusId>,
    pub audio_codec: AudioEncoderCodec, // default AacLc (or PcmS24Le for Mov/ProRes)
    pub audio_bitrate_kbps: u32,        // default 256
    /// Optional seamless segment split interval in minutes (`None` = continuous single file).
    pub split_every_minutes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IsoRecorderConfig {
    pub directory: PathBuf,
    pub container: RecordingContainer, // default Mkv (crash-safe)
    /// When true and the source input is an already-compressed H.264/HEVC network or camera stream
    /// (under `ffmpeg-ffi` or packet-tee ingest), remuxes compressed packets directly to disk at
    /// ~0% CPU/GPU cost! Falls back automatically to `video` encode settings for raw/synthetic inputs.
    pub prefer_stream_copy: bool,
    pub video: VideoEncodeSettings,
    pub include_input_audio: bool, // Records raw pre-fader input audio alongside optional Master reference track
    pub include_master_audio_track: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_buses: Vec<AudioBusId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub per_input_audio_buses: BTreeMap<String, Vec<AudioBusId>>,
}

impl IsoRecorderConfig {
    #[must_use]
    pub fn buses_for_input(&self, id: InputId) -> &[AudioBusId] {
        openmix_core::iso_audio_buses_for_input(
            id,
            &self.audio_buses,
            &self.per_input_audio_buses,
            self.include_master_audio_track,
        )
    }

    /// Applies the studio-owned routing to a device-local recording profile.
    pub(crate) fn with_studio_routing(&self, state: &openmix_core::IsoRecorderState) -> Self {
        let mut config = self.clone();
        config.audio_buses.clone_from(&state.audio_buses);
        config
            .per_input_audio_buses
            .clone_from(&state.per_input_audio_buses);
        config
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ExternalOutputBackendKind {
    /// OS Virtual Webcam + Virtual Mic bridge (`DirectShow`/`MediaFoundation` shared-memory camera on Windows;
    /// `/dev/videoN` `v4l2loopback` device writer on Linux) for video conferencing.
    #[default]
    VirtualCamera,
    /// Hardware SDI / HDMI playout card (e.g. Blackmagic `DeckLink` / AJA) via `ExternalMediaPlugin`.
    HardwareSdiPlugin,
    /// Network output via registered `ExternalMediaPlugin` (e.g. optional user-loaded NDI or WebRTC WHIP sender).
    NetworkPlugin(openmix_core::StreamProtocol),
    /// Deterministic in-memory ring sink for headless CI verification.
    NullMemorySink,
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExternalOutputConfig {
    pub backend: ExternalOutputBackendKind,
    pub device_or_target_name: String, // e.g. "OpenMix Virtual Camera" or "/dev/video10"
    pub video_source: OutputRoutingSource,
    pub audio_bus: AudioBusId,
    pub pixel_format: PixelFormat, // default Nv12 or Uyvy
}

impl std::fmt::Debug for ExternalOutputConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalOutputConfig")
            .field("backend", &self.backend)
            .field(
                "device_or_target_name",
                &redact_media_url(&self.device_or_target_name),
            )
            .field("video_source", &self.video_source)
            .field("audio_bus", &self.audio_bus)
            .field("pixel_format", &self.pixel_format)
            .finish()
    }
}

impl Default for VideoEncodeSettings {
    fn default() -> Self {
        Self {
            encoder: EncoderPreference::AutoHw,
            codec: VideoCodec::H264,
            h264_profile: H264Profile::High,
            width: None,
            height: None,
            fps: None,
            bitrate_kbps: 6_000,
            rate_control: RateControlMode::Cbr,
            keyframe_interval_secs: 2,
        }
    }
}

impl Default for StreamOutputProfile {
    fn default() -> Self {
        Self {
            channel: 1,
            enabled: false,
            label: String::new(),
            video_source: OutputRoutingSource::Program,
            protocol: StreamEgressProtocol::Rtmp,
            url: String::new(),
            stream_key: String::new(),
            srt_latency_ms: 120,
            srt_passphrase: None,
            video: VideoEncodeSettings::default(),
            audio_bus: AudioBusId::Master,
            audio_codec: AudioEncoderCodec::AacLc,
            audio_bitrate_kbps: 160,
        }
    }
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            directory: ".".into(),
            filename_template: "OpenMix_{date}_{time}_{seq}".into(),
            container: RecordingContainer::Mkv,
            video_source: OutputRoutingSource::Program,
            video: VideoEncodeSettings {
                bitrate_kbps: 25_000,
                rate_control: RateControlMode::Crf { crf: 18 },
                ..VideoEncodeSettings::default()
            },
            primary_audio_bus: AudioBusId::Master,
            additional_audio_buses: Vec::new(),
            audio_codec: AudioEncoderCodec::AacLc,
            audio_bitrate_kbps: 256,
            split_every_minutes: None,
        }
    }
}

impl Default for IsoRecorderConfig {
    fn default() -> Self {
        Self {
            directory: ".".into(),
            container: RecordingContainer::Mkv,
            prefer_stream_copy: true,
            video: RecordingConfig::default().video,
            include_input_audio: false,
            include_master_audio_track: false,
            audio_buses: Vec::new(),
            per_input_audio_buses: BTreeMap::new(),
        }
    }
}

impl Default for ExternalOutputConfig {
    fn default() -> Self {
        Self {
            backend: ExternalOutputBackendKind::VirtualCamera,
            device_or_target_name: "OpenMix Virtual Camera".into(),
            video_source: OutputRoutingSource::Program,
            audio_bus: AudioBusId::Master,
            pixel_format: PixelFormat::Nv12,
        }
    }
}

impl Default for OutputSinkConfig {
    fn default() -> Self {
        Self {
            streams: [1, 2, 3].map(|channel| StreamOutputProfile {
                channel,
                ..StreamOutputProfile::default()
            }),
            recording: RecordingConfig::default(),
            dual_recording: None,
            iso_recorder: IsoRecorderConfig::default(),
            external: ExternalOutputConfig::default(),
        }
    }
}

use crate::redact_media_url;

#[cfg(test)]
#[test]
fn call_server_debug_redacts_credentials() {
    let config = CallServerConfig {
        server_url: "https://studio-user:studio-pass@example.invalid/private?token=hidden#secret"
            .into(),
        host_api_key: "test-only-api-key".into(),
    };
    let shown = format!("{config:?}");
    assert!(shown.contains("https://example.invalid"));
    assert!(shown.contains("<REDACTED>"));
    for value in [
        "studio-user",
        "studio-pass",
        "private",
        "hidden",
        "secret",
        &config.host_api_key,
    ] {
        assert!(!shown.contains(value));
    }
    assert!(serde_json::to_string(&VideoCommand::UpdateCallServerConfig { config }).is_err());
}
