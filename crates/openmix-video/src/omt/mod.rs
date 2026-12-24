//! Built-in, clean-room Open Media Transport (OMT) for LAN video, audio, metadata and tally.
//!
//! OMT streams are plain TCP: a sender listens (default ports `6400..=6600`) and receivers
//! connect with `omt://host:port/name`. Chunks use the framing in [`wire`]. Senders are
//! advertised as `_omt._tcp.local.` over mDNS ([`discovery`]). Packed RGBA/BGRA keep straight
//! alpha end to end unless the sender sets `FLAG_PREMULTIPLIED`. A user-installed native
//! `PROTOCOL_OMT` plugin takes precedence over this transport because the registry orders
//! default plugins last.

pub mod discovery;
pub mod receiver;
pub mod sender;
#[cfg(test)]
mod tests;
pub mod wire;

pub use discovery::{Discovery, OmtUrl, Quality, UrlError};
pub use receiver::{OmtReceiver, OmtReceiverStats};
pub use sender::{OmtSender, OmtSenderConfig, OmtSenderStats};
pub use wire::Codec;

use crate::{
    AudioIngestStream, CompositorOutputFrame, DiscoveredNetworkSource, ExternalMediaPlugin,
    ExternalOutputConfig, FrameBufferPool, VideoError, VideoSink, VideoSource,
    plugins::{Geometry, Input, PluginMetadata, Source, abi, tight_pixels},
};
use openmix_core::{InputId, SourceHealth, StreamProtocol};
use std::{net::IpAddr, sync::Arc};

pub const PLUGIN_ID: &str = "openmix.omt.builtin";

fn failure(reason: impl Into<String>) -> VideoError {
    VideoError::BackendUnavailable {
        backend: "OMT",
        reason: reason.into(),
    }
}

/// The built-in OMT plugin registered by default in `VideoEngine`.
#[derive(Debug, Clone, Default)]
pub struct OmtMediaPlugin {
    discovery: Discovery,
}

impl OmtMediaPlugin {
    #[must_use]
    pub const fn with_discovery(discovery: Discovery) -> Self {
        Self { discovery }
    }

    #[must_use]
    pub const fn discovery(&self) -> &Discovery {
        &self.discovery
    }
}

impl ExternalMediaPlugin for OmtMediaPlugin {
    fn protocol(&self) -> StreamProtocol {
        StreamProtocol::Omt
    }

    fn metadata(&self) -> Option<PluginMetadata> {
        Some(PluginMetadata {
            id: PLUGIN_ID.into(),
            display_name: "Open Media Transport (built-in)".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            vendor: "OpenMix".into(),
            license: "Apache-2.0".into(),
            capabilities: abi::CAP_NETWORK_SOURCE | abi::CAP_NETWORK_SINK | abi::CAP_TALLY,
            protocol: StreamProtocol::Omt,
            builtin: true,
        })
    }

    fn discover_sources(&self) -> Vec<DiscoveredNetworkSource> {
        self.discovery.sources()
    }

    fn open_source(
        &self,
        id: InputId,
        url: &str,
        _latency_ms: u32,
        pool: Arc<FrameBufferPool>,
        ingest: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        let url = OmtUrl::parse(url).map_err(|e| failure(e.to_string()))?;
        let receiver = OmtReceiver::connect(url).map_err(|e| failure(e.to_string()))?;
        Ok(Source::boxed(
            id,
            pool,
            ingest,
            OmtInput {
                receiver,
                audio: Vec::new(),
            },
        ))
    }

    fn open_sink(&self, config: &ExternalOutputConfig) -> Result<Box<dyn VideoSink>, VideoError> {
        OmtSink::open(config, &self.discovery).map(|sink| Box::new(sink) as Box<dyn VideoSink>)
    }
}

#[derive(Debug)]
struct OmtInput {
    receiver: OmtReceiver,
    audio: Vec<f32>,
}

impl Input for OmtInput {
    fn video(&mut self, staging: &mut Vec<u8>) -> Result<Option<Geometry>, VideoError> {
        Ok(self.receiver.take_video(staging).map(|header| Geometry {
            width: header.width,
            height: header.height,
            format: header.codec.pixel_format(),
            premultiplied: header.flags & wire::FLAG_PREMULTIPLIED != 0,
        }))
    }

    fn audio(&mut self, ingest: &mut dyn AudioIngestStream) -> Result<(), VideoError> {
        self.receiver.drain_audio(&mut self.audio);
        if !self.audio.is_empty() && ingest.sample_rate() == 48_000 && ingest.channels() == 2 {
            ingest.push_interleaved(&self.audio);
        }
        Ok(())
    }

    fn tally(&mut self, program: bool, preview: bool) {
        self.receiver.set_tally(program, preview);
    }

    fn health(&self) -> Option<SourceHealth> {
        Some(self.receiver.health())
    }
}

/// Whether an output target is an `omt://bind:port/name` URL that pins the bind address.
#[must_use]
pub fn is_explicit_bind_target(target: &str) -> bool {
    target
        .trim()
        .get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case("omt://"))
}

/// Whether `plugin` may open an OMT output for `target`. A native plugin cannot honor the bind
/// address and port of an `omt://` URL, so only the built-in transport serves those targets.
#[must_use]
pub fn can_open_sink(plugin: &dyn ExternalMediaPlugin, target: &str) -> bool {
    !is_explicit_bind_target(target)
        || plugin
            .metadata()
            .is_some_and(|meta| meta.builtin && meta.id == PLUGIN_ID)
}

/// Parses an external output target: a stream name, or `omt://bind:port/name` to pin the port.
/// Surrounding whitespace is ignored so a padded `omt://127.0.0.1:0/x` still binds to loopback.
fn parse_sink_target(target: &str) -> Result<OmtSenderConfig, String> {
    let target = target.trim();
    if is_explicit_bind_target(target) {
        let url = OmtUrl::parse_bind(target).map_err(|e| e.to_string())?;
        let mut config = OmtSenderConfig::new(url.name);
        config.bind = url
            .host
            .parse::<IpAddr>()
            .map_err(|_| "OMT output binds to a local IP address".to_owned())?;
        config.port = Some(url.port);
        return Ok(config);
    }
    if target.chars().any(char::is_control) {
        return Err("invalid OMT stream name".into());
    }
    Ok(OmtSenderConfig::new(if target.is_empty() {
        "OpenMix Program"
    } else {
        target
    }))
}

/// Checks an OMT output target without binding anything, so callers can reject a malformed
/// `omt://` bind URL before touching a running output.
pub fn validate_sink_target(target: &str) -> Result<(), String> {
    parse_sink_target(target).map(drop)
}

fn sink_config(target: &str) -> Result<OmtSenderConfig, VideoError> {
    parse_sink_target(target).map_err(failure)
}

/// OMT playout of a routed output.
#[derive(Debug)]
pub struct OmtSink {
    sender: Option<OmtSender>,
    label: String,
    scratch: Vec<u8>,
}

impl OmtSink {
    pub fn open(config: &ExternalOutputConfig, discovery: &Discovery) -> Result<Self, VideoError> {
        let sender = OmtSender::bind(
            &sink_config(&config.device_or_target_name)?,
            Some(discovery),
        )?;
        let addr = sender.local_addr();
        let host = if addr.ip().is_unspecified() {
            IpAddr::V4(discovery::local_ipv4())
        } else {
            addr.ip()
        };
        let label = OmtUrl::new(host.to_string(), addr.port(), sender.name()).to_string();
        Ok(Self {
            sender: Some(sender),
            label,
            scratch: Vec::new(),
        })
    }

    #[must_use]
    pub const fn sender(&self) -> Option<&OmtSender> {
        self.sender.as_ref()
    }

    fn live(&mut self) -> Result<&mut OmtSender, VideoError> {
        self.sender
            .as_mut()
            .ok_or_else(|| failure("OMT output stopped"))
    }
}

impl VideoSink for OmtSink {
    /// The reachable `omt://` URL of this output.
    fn name(&self) -> &str {
        &self.label
    }

    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError> {
        let pts_ns = match &frame {
            CompositorOutputFrame::TightReadback { pts_ns, .. } => *pts_ns,
            CompositorOutputFrame::Pooled(f) => u64::try_from(f.pts.to_nanos()).unwrap_or_default(),
        };
        let (fps_num, fps_den) = match &frame {
            CompositorOutputFrame::TightReadback { frame_rate, .. } => {
                (frame_rate.num, frame_rate.den)
            }
            CompositorOutputFrame::Pooled(_) => (0, 1),
        };
        let mut scratch = std::mem::take(&mut self.scratch);
        let result = tight_pixels(&frame, &mut scratch).and_then(|(geometry, pixels)| {
            let codec = Codec::from_pixel_format(geometry.format)
                .ok_or_else(|| failure("OMT carries BGRA8, RGBA8, UYVY or NV12"))?;
            let header = wire::VideoHeader {
                fps_num,
                fps_den,
                pts_ns,
                ..wire::VideoHeader::tight(codec, geometry.width, geometry.height)
            };
            self.live()?.send_video(&header, pixels)
        });
        self.scratch = scratch;
        result
    }

    fn push_audio_interleaved(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        start_sample_offset: u64,
    ) -> Result<(), VideoError> {
        if samples.is_empty() {
            return Ok(());
        }
        let pts_ns = u64::try_from(
            u128::from(start_sample_offset) * 1_000_000_000 / u128::from(sample_rate.max(1)),
        )
        .unwrap_or(u64::MAX);
        self.live()?.send_audio(samples, sample_rate, 2, pts_ns)
    }

    fn finalize_and_stop(&mut self) -> Result<(), VideoError> {
        self.sender = None;
        Ok(())
    }
}
