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

#[derive(Debug, Default)]
struct Lane {
    stereo: VecDeque<[f32; 2]>,
}

impl InputAudioRelay {
    fn lane(&self, id: InputId) -> Arc<Mutex<Lane>> {
        self.lanes.lock().entry(id).or_default().clone()
    }

    pub fn clear(&self, id: InputId) {
        self.lanes.lock().remove(&id);
    }

    pub fn read(&self, id: InputId, samples: &mut [f32]) {
        let lane = self.lanes.lock().get(&id).cloned();
        if let Some(lane) = lane {
            let mut lane = lane.lock();
            for pair in samples.as_chunks_mut::<2>().0 {
                let Some(sample) = lane.stereo.pop_front() else {
                    break;
                };
                *pair = sample;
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
        Some(Box::new(InputTap {
            id,
            channels,
            sample_rate,
            upstream: self
                .upstream
                .as_ref()
                .and_then(|b| b.attach_input_ingest(id, sample_rate, channels)),
            lane: self.relay.lane(id),
            phase: 0,
        }))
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
    lane: Arc<Mutex<Lane>>,
    upstream: Option<Box<dyn AudioIngestStream>>,
    phase: u64,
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
        let mut lane = self.lane.lock();
        for frame in samples.chunks_exact(channels).take(accepted) {
            let pair = [frame[0], frame.get(1).copied().unwrap_or(frame[0])];
            self.phase += 48_000;
            while self.phase >= u64::from(self.sample_rate) {
                self.phase -= u64::from(self.sample_rate);
                if lane.stereo.len() == CAPACITY {
                    lane.stereo.pop_front();
                }
                lane.stereo.push_back(pair);
            }
        }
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
        self.lane.lock().stereo.clear();
        self.phase = 0;
        if let Some(upstream) = &mut self.upstream {
            upstream.flush();
        }
    }
}
