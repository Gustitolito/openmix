use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

use openmix_core::{AudioBusId, InputId};
use parking_lot::Mutex;

use crate::{AudioBridgeFactory, AudioBusTap, AudioIngestStream};

const CAPACITY: usize = 48_000;

#[derive(Debug, Default)]
pub(crate) struct InputAudioRelay {
    lanes: Mutex<BTreeMap<InputId, Arc<Mutex<Lane>>>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum AudioTapConsumer {
    Iso,
    Replay,
}
#[derive(Debug, Default)]
struct Lane {
    queues: [Option<VecDeque<[f32; 2]>>; 2],
    phase: u64,
}
impl InputAudioRelay {
    fn lane(&self, id: InputId) -> Arc<Mutex<Lane>> {
        self.lanes.lock().entry(id).or_default().clone()
    }
    pub fn clear(&self, id: InputId) {
        self.lanes.lock().remove(&id);
    }
    pub fn register_consumer(&self, consumer: AudioTapConsumer, id: InputId) {
        self.lane(id).lock().queues[consumer as usize]
            .get_or_insert_with(|| VecDeque::with_capacity(CAPACITY));
    }
    pub fn unregister_consumer(&self, consumer: AudioTapConsumer, id: InputId) {
        if let Some(lane) = self.lanes.lock().get(&id) {
            lane.lock().queues[consumer as usize] = None;
        }
    }
    pub fn read(&self, id: InputId, samples: &mut [f32]) {
        self.read_consumer(AudioTapConsumer::Iso, id, samples);
    }
    pub fn read_consumer(
        &self,
        consumer: AudioTapConsumer,
        id: InputId,
        samples: &mut [f32],
    ) -> usize {
        let Some(lane) = self.lanes.lock().get(&id).cloned() else {
            return 0;
        };
        let mut lane = lane.lock();
        let Some(queue) = &mut lane.queues[consumer as usize] else {
            return 0;
        };
        let count = queue.len().min(samples.len() / 2);
        for (dst, pair) in samples
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(queue.drain(..count))
        {
            dst.copy_from_slice(&pair);
        }
        count
    }
    pub fn push(&self, id: InputId, samples: &[f32], rate: u32, channels: u8) {
        if channels == 0 || rate == 0 {
            return;
        }
        let lane = self.lane(id);
        let mut lane = lane.lock();
        if lane.queues.iter().all(Option::is_none) {
            return;
        }
        for frame in samples.chunks_exact(usize::from(channels)) {
            let pair = [frame[0], frame.get(1).copied().unwrap_or(frame[0])];
            lane.phase += 48000;
            while lane.phase >= u64::from(rate) {
                lane.phase -= u64::from(rate);
                for q in lane.queues.iter_mut().flatten() {
                    if q.len() == CAPACITY {
                        q.pop_front();
                    }
                    q.push_back(pair);
                }
            }
        }
    }
}
#[derive(Debug)]
pub(crate) struct IsoAudioBridge {
    pub upstream: Option<Arc<dyn AudioBridgeFactory>>,
    pub relay: Arc<InputAudioRelay>,
}

impl AudioBridgeFactory for IsoAudioBridge {
    fn attach_input_ingest(
        &self,
        id: InputId,
        sample_rate: u32,
        channels: u8,
    ) -> Option<Box<dyn AudioIngestStream>> {
        if channels == 0 || sample_rate == 0 {
            return None;
        }
        // Legacy ISO readers start draining immediately after attaching an
        // ingest, including standalone network and synthetic sources.
        self.relay.register_consumer(AudioTapConsumer::Iso, id);
        Some(Box::new(InputTap {
            id,
            channels,
            sample_rate,
            upstream: self
                .upstream
                .as_ref()
                .and_then(|b| b.attach_input_ingest(id, sample_rate, channels)),
            relay: self.relay.clone(),
        }))
    }

    fn attach_input_tap(&self, input: InputId) -> Option<Box<dyn AudioBusTap>> {
        self.upstream.as_ref()?.attach_input_tap(input)
    }
    fn attach_bus_tap(&self, bus: AudioBusId) -> Option<Box<dyn AudioBusTap>> {
        self.upstream.as_ref()?.attach_bus_tap(bus)
    }

    fn attach_mix_minus_tap(&self, bus: AudioBusId, id: InputId) -> Option<Box<dyn AudioBusTap>> {
        self.upstream.as_ref()?.attach_mix_minus_tap(bus, id)
    }
}

#[derive(Debug)]
struct InputTap {
    id: InputId,
    channels: u8,
    sample_rate: u32,
    relay: Arc<InputAudioRelay>,
    upstream: Option<Box<dyn AudioIngestStream>>,
}

impl AudioIngestStream for InputTap {
    fn push_interleaved(&mut self, samples: &[f32]) -> usize {
        let channels = usize::from(self.channels);
        let accepted = self
            .upstream
            .as_mut()
            .map_or(samples.len() / channels, |input| {
                input.push_interleaved(samples)
            });
        self.relay.push(
            self.id,
            &samples[..accepted * channels],
            self.sample_rate,
            self.channels,
        );
        accepted
    }

    fn available_frames(&self) -> usize {
        self.upstream
            .as_ref()
            .map_or(0, |input| input.available_frames())
    }

    fn capacity_frames(&self) -> usize {
        self.upstream
            .as_ref()
            .map_or(CAPACITY, |input| input.capacity_frames())
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> u8 {
        self.channels
    }
    fn input_id(&self) -> InputId {
        self.id
    }

    fn flush(&mut self) {
        let lane = self.relay.lane(self.id);
        let mut lane = lane.lock();
        lane.phase = 0;
        for queue in lane.queues.iter_mut().flatten() {
            queue.clear();
        }
        drop(lane);
        if let Some(upstream) = &mut self.upstream {
            upstream.flush();
        }
    }
}
