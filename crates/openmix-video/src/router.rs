use crate::{CompositorOutputFrame, RationalTimestamp, VideoError};
/// Trait implemented by all encoded or raw video/audio output destinations.
pub trait VideoSink: Send + std::fmt::Debug {
    fn name(&self) -> &str;
    /// Non-blocking enqueue of a composited or raw video frame; returns `Err` or increments local
    /// drop counter on bounded queue saturation without ever blocking the caller.
    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError>;
    /// Non-blocking enqueue of stereo interleaved `f32` PCM frames (`[L0, R0, ...]`) at `sample_rate`
    /// with exact cumulative `start_sample_offset`.
    fn push_audio_interleaved(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        start_sample_offset: u64,
    ) -> Result<(), VideoError>;
    /// Flushes trailers/fragments and joins internal I/O threads cleanly within `<= 1_000 ms`.
    fn finalize_and_stop(&mut self) -> Result<(), VideoError>;
}

#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub is_video: bool,
    pub is_keyframe: bool,
    pub pts: RationalTimestamp,
    pub dts: RationalTimestamp,
    pub data: std::sync::Arc<[u8]>,
}

use crate::{AudioEncoderCodec, StreamOutputProfile, VideoEncodeSettings};
use openmix_core::{AudioBusId, OutputRoutingSource};
use parking_lot::Mutex;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EncoderGroupKey {
    pub video_source: OutputRoutingSource,
    pub video: VideoEncodeSettings,
    pub audio_bus: AudioBusId,
    pub audio_codec: AudioEncoderCodec,
    pub audio_bitrate_kbps: u32,
}

impl From<&StreamOutputProfile> for EncoderGroupKey {
    fn from(profile: &StreamOutputProfile) -> Self {
        Self {
            video_source: profile.video_source,
            video: profile.video.clone(),
            audio_bus: profile.audio_bus,
            audio_codec: profile.audio_codec,
            audio_bitrate_kbps: profile.audio_bitrate_kbps,
        }
    }
}

#[derive(Debug)]
struct PacketState {
    packets: VecDeque<Arc<EncodedPacket>>,
    waiting_keyframe: bool,
    dropped_video: u64,
}

#[derive(Debug)]
pub struct PacketQueue {
    state: Mutex<PacketState>,
    capacity: usize,
    live: bool,
}

impl PacketQueue {
    #[must_use]
    pub fn new(capacity: usize, live: bool) -> Self {
        assert!(capacity > 0);
        Self {
            state: Mutex::new(PacketState {
                packets: VecDeque::with_capacity(capacity),
                waiting_keyframe: live,
                dropped_video: 0,
            }),
            capacity,
            live,
        }
    }

    pub fn push(&self, packet: Arc<EncodedPacket>) {
        let mut state = self.state.lock();
        let congested =
            self.live && state.packets.len().saturating_mul(100) > self.capacity.saturating_mul(85);
        if congested || state.packets.len() >= self.capacity {
            if !self.live {
                state.dropped_video += u64::from(packet.is_video);
                return;
            }
            state.dropped_video += state
                .packets
                .iter()
                .filter(|packet| packet.is_video)
                .count() as u64;
            state.packets.clear();
            state.waiting_keyframe = true;
        }
        if state.waiting_keyframe {
            if !packet.is_keyframe {
                state.dropped_video += u64::from(packet.is_video);
                return;
            }
            state.waiting_keyframe = false;
        }
        state.packets.push_back(packet);
    }

    pub fn pop(&self) -> Option<Arc<EncodedPacket>> {
        self.state.lock().packets.pop_front()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state.lock().packets.is_empty()
    }

    pub fn reset(&self) {
        let mut state = self.state.lock();
        state.packets.clear();
        state.waiting_keyframe = self.live;
    }

    #[must_use]
    pub fn dropped_video(&self) -> u64 {
        self.state.lock().dropped_video
    }
}

#[derive(Debug, Default)]
pub struct OutputRouter {
    groups: HashMap<EncoderGroupKey, HashMap<u64, Arc<PacketQueue>>>,
}

impl OutputRouter {
    pub fn attach(&mut self, group: EncoderGroupKey, sink: u64, queue: Arc<PacketQueue>) {
        self.groups.entry(group).or_default().insert(sink, queue);
    }

    pub fn detach(&mut self, group: &EncoderGroupKey, sink: u64) {
        if let Some(sinks) = self.groups.get_mut(group) {
            sinks.remove(&sink);
            if sinks.is_empty() {
                self.groups.remove(group);
            }
        }
    }

    #[must_use]
    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    pub fn fan_out(&self, group: &EncoderGroupKey, packet: &Arc<EncodedPacket>) {
        if let Some(sinks) = self.groups.get(group) {
            for queue in sinks.values() {
                queue.push(packet.clone());
            }
        }
    }

    /// Invoke the encoder once and distribute the resulting immutable packets.
    pub fn encode_and_route(
        &self,
        group: &EncoderGroupKey,
        frame: CompositorOutputFrame,
        encode: impl FnOnce(CompositorOutputFrame) -> Result<Vec<Arc<EncodedPacket>>, VideoError>,
    ) -> Result<(), VideoError> {
        if self.groups.contains_key(group) {
            for packet in encode(frame)? {
                self.fan_out(group, &packet);
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct NullMemorySink {
    frames: VecDeque<CompositorOutputFrame>,
    capacity: usize,
}

impl NullMemorySink {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            frames: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    pub fn pop(&mut self) -> Option<CompositorOutputFrame> {
        self.frames.pop_front()
    }
}

impl VideoSink for NullMemorySink {
    fn name(&self) -> &'static str {
        "memory"
    }

    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError> {
        if self.frames.len() == self.capacity {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
        Ok(())
    }

    fn push_audio_interleaved(&mut self, _: &[f32], _: u32, _: u64) -> Result<(), VideoError> {
        Ok(())
    }

    fn finalize_and_stop(&mut self) -> Result<(), VideoError> {
        Ok(())
    }
}
