use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use arc_swap::ArcSwap;
use openmix_audio::{
    AudioBackend, AudioBusConsumer, AudioClock, AudioCommand, AudioEngine, AudioEngineConfig,
    AudioError, AudioInputProducer, NullAudioDriver, NullClockMode,
};
use openmix_core::{AudioBusId, AudioControlDelta, AudioMeterFrame, InputId};
use openmix_video::{AudioBridgeFactory, AudioBusTap, AudioIngestStream, ReferenceClock};
use parking_lot::Mutex;

#[derive(Debug)]
struct Session {
    engine: Mutex<AudioEngine>,
    clock: AudioClock,
}

impl Session {
    fn start(rate: u32, force_null: bool) -> Result<Self, AudioError> {
        let config = AudioEngineConfig {
            sample_rate: rate,
            ..AudioEngineConfig::default()
        };
        let mut engine = AudioEngine::new(config, backend(config, force_null))?;
        engine.start()?;
        Ok(Self {
            clock: engine.clock(),
            engine: Mutex::new(engine),
        })
    }
}

fn backend(config: AudioEngineConfig, force_null: bool) -> Box<dyn AudioBackend> {
    #[cfg(windows)]
    if !force_null {
        return Box::new(WindowsOutput {
            config,
            active: None,
        });
    }
    let _ = force_null;
    Box::new(NullAudioDriver::new(config, NullClockMode::WallClock))
}

#[cfg(windows)]
#[derive(Debug)]
struct WindowsOutput {
    config: AudioEngineConfig,
    active: Option<WindowsDriver>,
}

#[cfg(windows)]
#[derive(Debug)]
enum WindowsDriver {
    Device(openmix_audio::WasapiBackend),
    Null(NullAudioDriver),
}

#[cfg(windows)]
impl AudioBackend for WindowsOutput {
    fn name(&self) -> &'static str {
        "Windows audio"
    }
    fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn block_size(&self) -> usize {
        self.config.block_size
    }

    fn start(&mut self, graph: openmix_audio::AudioGraph) -> Result<(), AudioError> {
        let mut device = openmix_audio::WasapiBackend::new(self.config);
        let started = device.start(graph);
        if started.is_ok() {
            let deadline = Instant::now() + Duration::from_millis(200);
            while !device.is_using_device() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if device.is_using_device() {
                self.active = Some(WindowsDriver::Device(device));
                return Ok(());
            }
        }
        let graph = device.stop()?;
        let mut driver = NullAudioDriver::new(self.config, NullClockMode::WallClock);
        driver.start(graph)?;
        tracing::info!("No usable WASAPI output, using the null audio clock");
        self.active = Some(WindowsDriver::Null(driver));
        Ok(())
    }

    fn stop(&mut self) -> Result<openmix_audio::AudioGraph, AudioError> {
        match self.active.take() {
            Some(WindowsDriver::Device(mut driver)) => driver.stop(),
            Some(WindowsDriver::Null(mut driver)) => driver.stop(),
            None => Err(AudioError::InvalidBackendState("Windows audio is stopped")),
        }
    }
}

#[derive(Debug)]
pub(crate) struct AudioBridge {
    session: ArcSwap<Session>,
    force_null: bool,
}

impl AudioBridge {
    pub(crate) fn start(rate: u32, force_null: bool) -> Result<Self, AudioError> {
        Ok(Self {
            session: ArcSwap::from_pointee(Session::start(rate, force_null)?),
            force_null,
        })
    }

    pub(crate) fn apply(&self, deltas: &[AudioControlDelta]) -> Result<(), AudioError> {
        if deltas.is_empty() {
            return Ok(());
        }
        if let Some(rate) = deltas.iter().find_map(|delta| match delta {
            AudioControlDelta::FullSync(sync) => Some(sync.sample_rate_hz),
            _ => None,
        }) && rate != self.sample_rate()
        {
            self.session
                .store(Arc::new(Session::start(rate, self.force_null)?));
        }
        let session = self.session.load();
        let mut engine = session.engine.lock();
        let controller = engine.controller();
        let mut failure = None;
        for delta in deltas {
            let deadline = Instant::now() + Duration::from_millis(25);
            loop {
                match controller.apply_core_delta(delta.clone()) {
                    Ok(()) => break,
                    Err(AudioError::CommandQueueFull) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => {
                        failure.get_or_insert(error);
                        break;
                    }
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    pub(crate) fn dispatch(&self, command: AudioCommand) -> Result<(), AudioError> {
        self.session
            .load()
            .engine
            .lock()
            .controller()
            .dispatch(command)
    }

    pub(crate) fn meters(&self) -> AudioMeterFrame {
        let session = self.session.load();
        let mut engine = session.engine.lock();
        engine.controller().reclaim_retired();
        engine.controller().export_core_meter_frame()
    }
}

impl ReferenceClock for AudioBridge {
    fn sample_rate(&self) -> u32 {
        self.session.load().clock.sample_rate()
    }
    fn samples_processed(&self) -> u64 {
        self.session.load().clock.samples_processed()
    }
    fn now_pts_us(&self) -> i64 {
        self.session.load().clock.now_pts_us()
    }
    fn output_latency_samples(&self) -> u32 {
        self.session.load().clock.output_latency_samples()
    }
}

impl AudioBridgeFactory for AudioBridge {
    fn attach_input_ingest(
        &self,
        id: InputId,
        rate: u32,
        channels: u8,
    ) -> Option<Box<dyn AudioIngestStream>> {
        let session = self.session.load();
        let producer = session
            .engine
            .lock()
            .controller()
            .attach_input_stream(id, rate, channels);
        match producer {
            Ok(producer) => Some(Box::new(Ingest(producer))),
            Err(error) => {
                tracing::warn!(%id, %error, "Audio ingest unavailable");
                None
            }
        }
    }

    fn attach_bus_tap(&self, bus: AudioBusId) -> Option<Box<dyn AudioBusTap>> {
        let session = self.session.load_full();
        let tap = session.engine.lock().controller().attach_bus_sink(bus);
        match tap {
            Ok((id, consumer)) => Some(Box::new(BusTap {
                consumer,
                detach: Some((id, Arc::downgrade(&session))),
            })),
            Err(error) => {
                tracing::warn!(?bus, %error, "Audio tap unavailable");
                None
            }
        }
    }

    fn attach_mix_minus_tap(
        &self,
        bus: AudioBusId,
        exclude_input: InputId,
    ) -> Option<Box<dyn AudioBusTap>> {
        let tap = self
            .session
            .load()
            .engine
            .lock()
            .controller()
            .attach_mix_minus_tap(bus, exclude_input);
        match tap {
            Ok(consumer) => Some(Box::new(BusTap {
                consumer,
                detach: None,
            })),
            Err(error) => {
                tracing::warn!(?bus, %exclude_input, %error, "Mix-minus audio tap unavailable");
                None
            }
        }
    }
}

#[derive(Debug)]
struct Ingest(AudioInputProducer);

impl AudioIngestStream for Ingest {
    fn push_interleaved(&mut self, samples: &[f32]) -> usize {
        self.0.push_interleaved(samples)
    }
    fn available_frames(&self) -> usize {
        self.0.available_frames()
    }
    fn capacity_frames(&self) -> usize {
        self.0.capacity_frames()
    }
    fn sample_rate(&self) -> u32 {
        self.0.sample_rate()
    }
    fn channels(&self) -> u8 {
        self.0.channels()
    }
    fn input_id(&self) -> InputId {
        self.0.input_id()
    }
}

#[derive(Debug)]
struct BusTap {
    consumer: AudioBusConsumer,
    detach: Option<(u16, Weak<Session>)>,
}

impl Drop for BusTap {
    fn drop(&mut self) {
        if let Some((id, session)) = &self.detach
            && let Some(session) = session.upgrade()
            && let Err(error) = session
                .engine
                .lock()
                .controller()
                .detach_bus_sink(self.consumer.bus(), *id)
        {
            tracing::warn!(%error, "Could not detach audio bus tap");
        }
    }
}

impl AudioBusTap for BusTap {
    fn pop_stereo_interleaved(&mut self, samples: &mut [f32]) -> usize {
        self.consumer.pop_stereo_interleaved(samples)
    }
    fn available_frames(&self) -> usize {
        self.consumer.available_frames()
    }
    fn bus(&self) -> AudioBusId {
        self.consumer.bus()
    }
    fn sample_rate(&self) -> u32 {
        self.consumer.sample_rate()
    }
    fn samples_read(&self) -> u64 {
        self.consumer.samples_read()
    }
    fn dropped_frames(&self) -> u64 {
        self.consumer.dropped_frames()
    }
}
