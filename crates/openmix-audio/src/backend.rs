use std::fmt;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::control::{engine_parts, invalid};
use crate::{
    AudioClock, AudioController, AudioEngineConfig, AudioError, AudioGraph, AudioMeterSnapshot,
    MeterReader,
};

#[cfg(feature = "cpal-backend")]
#[path = "cpal_backend.rs"]
pub mod cpal_backend;
#[cfg(feature = "cpal-backend")]
pub use cpal_backend::CpalBackend;
#[cfg(all(feature = "wasapi-backend", target_os = "windows"))]
#[path = "wasapi_backend.rs"]
pub mod wasapi_backend;
#[cfg(all(feature = "wasapi-backend", target_os = "windows"))]
pub use wasapi_backend::{WasapiBackend, WasapiLoopbackSource, WasapiMode, WasapiTapOutput};

/// Host drivers own the graph while running and return it after stopping.
pub trait AudioBackend: Send {
    fn name(&self) -> &'static str;
    fn sample_rate(&self) -> u32;
    fn block_size(&self) -> usize;
    fn start(&mut self, graph: AudioGraph) -> Result<(), AudioError>;
    fn stop(&mut self) -> Result<AudioGraph, AudioError>;
}

/// Driver boundary for downstream ASIO integrations.
#[cfg(feature = "asio")]
pub trait AsioBackend: AudioBackend {}

pub struct AudioEngine {
    backend: Box<dyn AudioBackend>,
    graph: Option<AudioGraph>,
    controller: AudioController,
    clock: AudioClock,
    running: bool,
}

impl fmt::Debug for AudioEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioEngine")
            .field("backend", &self.backend.name())
            .field("running", &self.running)
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl AudioEngine {
    pub fn new(
        config: AudioEngineConfig,
        backend: Box<dyn AudioBackend>,
    ) -> Result<Self, AudioError> {
        if backend.sample_rate() != config.sample_rate || backend.block_size() != config.block_size
        {
            return Err(invalid("backend", "backend and graph formats differ"));
        }
        let (controller, graph, clock) = engine_parts(config)?;
        Ok(Self {
            backend,
            graph: Some(graph),
            controller,
            clock,
            running: false,
        })
    }
    pub fn new_null(
        config: AudioEngineConfig,
        mode: NullClockMode,
    ) -> Result<(AudioController, NullAudioDriver, AudioClock), AudioError> {
        let (controller, graph, clock) = engine_parts(config)?;
        let mut driver = NullAudioDriver::new(config, mode);
        driver.start(graph)?;
        Ok((controller, driver, clock))
    }
    pub fn start(&mut self) -> Result<(), AudioError> {
        let graph = self.graph.take().ok_or(AudioError::InvalidBackendState(
            "graph is already owned by the backend",
        ))?;
        if let Err(error) = self.backend.start(graph) {
            self.graph = self.backend.stop().ok();
            return Err(error);
        }
        self.running = true;
        Ok(())
    }
    pub fn stop(&mut self) -> Result<(), AudioError> {
        if !self.running {
            return Err(AudioError::InvalidBackendState("engine is stopped"));
        }
        self.graph = Some(self.backend.stop()?);
        self.running = false;
        self.controller.reclaim_retired();
        Ok(())
    }
    pub fn controller(&mut self) -> &mut AudioController {
        &mut self.controller
    }
    #[must_use]
    pub fn clock(&self) -> AudioClock {
        self.clock.clone()
    }
    #[must_use]
    pub fn meter_snapshot(&self) -> AudioMeterSnapshot {
        self.controller.meter_snapshot()
    }
    #[must_use]
    pub fn meter_reader(&self) -> MeterReader {
        self.controller.meter_reader()
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        if self.running {
            let _ = self.stop();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NullClockMode {
    ManualStep,
    WallClock,
}

#[derive(Debug)]
pub struct NullAudioDriver {
    config: AudioEngineConfig,
    mode: NullClockMode,
    graph: Option<AudioGraph>,
    thread: Option<JoinHandle<AudioGraph>>,
    stop: Arc<AtomicBool>,
}

impl NullAudioDriver {
    #[must_use]
    pub fn new(config: AudioEngineConfig, mode: NullClockMode) -> Self {
        Self {
            config,
            mode,
            graph: None,
            thread: None,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
    #[must_use]
    pub const fn block_size(&self) -> usize {
        self.config.block_size
    }
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn manual(&mut self, n: usize) -> Result<&mut AudioGraph, AudioError> {
        if n != self.block_size() {
            return Err(invalid(
                "buffer_length",
                "expected one configured block per channel",
            ));
        }
        if self.mode != NullClockMode::ManualStep {
            return Err(invalid("clock_mode", "render_block requires ManualStep"));
        }
        self.graph
            .as_mut()
            .ok_or(AudioError::InvalidBackendState("driver is stopped"))
    }
    pub fn render_block(
        &mut self,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> Result<AudioMeterSnapshot, AudioError> {
        if out_l.len() != out_r.len() {
            return Err(invalid("buffer_length", "channel lengths differ"));
        }
        let graph = self.manual(out_l.len())?;
        graph.process_block(out_l, out_r);
        Ok(graph.last_snapshot())
    }
    pub fn render_block_with_headphones(
        &mut self,
        l: &mut [f32],
        r: &mut [f32],
        hl: &mut [f32],
        hr: &mut [f32],
    ) -> Result<AudioMeterSnapshot, AudioError> {
        if [r.len(), hl.len(), hr.len()]
            .into_iter()
            .any(|n| n != l.len())
        {
            return Err(invalid("buffer_length", "channel lengths differ"));
        }
        let graph = self.manual(l.len())?;
        graph.process_block_with_headphones(l, r, hl, hr);
        Ok(graph.last_snapshot())
    }
}

impl AudioBackend for NullAudioDriver {
    fn name(&self) -> &'static str {
        "Null"
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate()
    }
    fn block_size(&self) -> usize {
        self.block_size()
    }
    fn start(&mut self, graph: AudioGraph) -> Result<(), AudioError> {
        if self.graph.is_some() || self.thread.is_some() {
            return Err(AudioError::InvalidBackendState(
                "Null driver already started",
            ));
        }
        self.graph = Some(graph);
        if self.mode == NullClockMode::WallClock {
            self.stop.store(false, Ordering::Release);
            let stop = self.stop.clone();
            // Hand off only after the thread starts successfully so a failed OS
            // thread creation leaves the graph available to stop/recover.
            let (tx, rx) = std::sync::mpsc::sync_channel::<AudioGraph>(1);
            let thread = thread::Builder::new()
                .name("openmix-audio-null".into())
                .spawn(move || {
                    let mut graph = rx.recv().expect("graph handoff");
                    let mut left = vec![0.0; graph.block_size()];
                    let mut right = vec![0.0; graph.block_size()];
                    let rate = graph.sample_rate();
                    let n = graph.block_size();
                    let start = Instant::now();
                    let mut samples = 0;
                    while !stop.load(Ordering::Acquire) {
                        let before = Instant::now();
                        graph.process_block(&mut left, &mut right);
                        graph.record_process_time(
                            u32::try_from(before.elapsed().as_micros()).unwrap_or(u32::MAX),
                        );
                        samples += n as u64;
                        let deadline = start
                            + Duration::from_secs(samples / u64::from(rate))
                            + Duration::from_nanos(
                                samples % u64::from(rate) * 1_000_000_000 / u64::from(rate),
                            );
                        thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
                    }
                    graph
                })
                .map_err(|e| AudioError::BackendUnavailable(e.to_string()))?;
            if let Some(graph) = self.graph.take()
                && let Err(e) = tx.send(graph)
            {
                self.graph = Some(e.0);
                return Err(AudioError::InvalidBackendState(
                    "Null driver handoff failed",
                ));
            }
            self.thread = Some(thread);
        }
        Ok(())
    }
    fn stop(&mut self) -> Result<AudioGraph, AudioError> {
        if let Some(thread) = self.thread.take() {
            self.stop.store(true, Ordering::Release);
            thread.thread().unpark();
            return thread
                .join()
                .map_err(|_| AudioError::InvalidBackendState("Null driver thread terminated"));
        }
        self.graph
            .take()
            .ok_or(AudioError::InvalidBackendState("Null driver is stopped"))
    }
}

impl Drop for NullAudioDriver {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.stop();
        }
    }
}

/// Preallocated output ring adapting arbitrary host frame counts to fixed DSP blocks.
#[derive(Debug)]
pub struct BlockAdapter {
    graph: AudioGraph,
    left: Box<[f32]>,
    right: Box<[f32]>,
    pos: usize,
}

impl BlockAdapter {
    #[must_use]
    pub fn new(graph: AudioGraph) -> Self {
        let n = graph.block_size();
        Self {
            graph,
            left: vec![0.0; n].into_boxed_slice(),
            right: vec![0.0; n].into_boxed_slice(),
            pos: n,
        }
    }
    #[must_use]
    pub fn into_graph(self) -> AudioGraph {
        self.graph
    }
    #[cfg(any(feature = "cpal-backend", all(windows, feature = "wasapi-backend")))]
    pub(crate) fn update_latency(&mut self, frames: usize) {
        self.graph
            .set_host_latency(frames.saturating_add(self.left.len() - self.pos));
    }

    #[cfg(any(feature = "cpal-backend", all(windows, feature = "wasapi-backend")))]
    pub(crate) fn output_xrun(&mut self) {
        self.graph.output_xrun();
    }

    /// Converts only at the interleaved host boundary. Extra channels are silent.
    pub fn render_interleaved<T: Copy>(
        &mut self,
        out: &mut [T],
        channels: usize,
        convert: impl Fn(f32) -> T,
    ) {
        if channels == 0 {
            return;
        }
        let mut chunks = out.chunks_exact_mut(channels);
        for frame in &mut chunks {
            if self.pos == self.left.len() {
                self.graph.process_block(&mut self.left, &mut self.right);
                self.pos = 0;
            }
            let (l, r) = (self.left[self.pos], self.right[self.pos]);
            if channels == 1 {
                frame[0] = convert(f32::midpoint(l, r));
            } else {
                frame[0] = convert(l);
                frame[1] = convert(r);
                frame[2..].fill(convert(0.0));
            }
            self.pos += 1;
        }
        chunks.into_remainder().fill(convert(0.0));
    }
}
