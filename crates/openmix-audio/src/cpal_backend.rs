//! Native shared-mode output through CPAL, including WASAPI on Windows.
#![forbid(unsafe_code)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use rtrb::{Consumer, Producer, RingBuffer};

use super::{AudioBackend, BlockAdapter};
use crate::{AudioEngineConfig, AudioError, AudioGraph};

#[derive(Debug)]
pub struct CpalBackend {
    config: AudioEngineConfig,
    running: Option<JoinHandle<AudioGraph>>,
    graph: Option<AudioGraph>,
    stop: Arc<AtomicBool>,
    startup: Option<mpsc::Receiver<bool>>,
}

impl CpalBackend {
    #[must_use]
    pub fn new(config: AudioEngineConfig) -> Self {
        Self {
            config,
            running: None,
            graph: None,
            stop: Arc::new(AtomicBool::new(false)),
            startup: None,
        }
    }

    /// Wait for the first attempt to open and play the default output stream.
    pub fn wait_for_device(&mut self, timeout: Duration) -> bool {
        self.startup
            .take()
            .is_some_and(|ready| ready.recv_timeout(timeout) == Ok(true))
    }
}

impl AudioBackend for CpalBackend {
    fn name(&self) -> &'static str {
        "CPAL"
    }
    fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn block_size(&self) -> usize {
        self.config.block_size
    }
    fn start(&mut self, graph: AudioGraph) -> Result<(), AudioError> {
        if self.running.is_some() {
            return Err(AudioError::InvalidBackendState("CPAL already started"));
        }
        self.graph = Some(graph);
        self.stop.store(false, Ordering::Release);
        let stop = self.stop.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("openmix-audio-device".into())
            .spawn(move || device_loop(rx.recv().expect("graph handoff"), &stop, startup_tx))
            .map_err(|e| AudioError::BackendUnavailable(e.to_string()))?;
        if let Some(graph) = self.graph.take()
            && let Err(e) = tx.send(graph)
        {
            self.graph = Some(e.0);
            return Err(AudioError::InvalidBackendState("CPAL graph handoff failed"));
        }
        self.running = Some(thread);
        self.startup = Some(startup_rx);
        Ok(())
    }
    fn stop(&mut self) -> Result<AudioGraph, AudioError> {
        self.startup = None;
        if let Some(handle) = self.running.take() {
            self.stop.store(true, Ordering::Release);
            handle.thread().unpark();
            return handle
                .join()
                .map_err(|_| AudioError::InvalidBackendState("device thread terminated"));
        }
        self.graph
            .take()
            .ok_or(AudioError::InvalidBackendState("CPAL is stopped"))
    }
}

impl Drop for CpalBackend {
    fn drop(&mut self) {
        if self.running.is_some() {
            let _ = self.stop();
        }
    }
}

struct Callback {
    adapter: Option<BlockAdapter>,
    return_to: Producer<BlockAdapter>,
}

impl Callback {
    fn render<T: Copy + FromSample<f32>>(
        &mut self,
        out: &mut [T],
        channels: usize,
        latency: usize,
    ) {
        if let Some(adapter) = &mut self.adapter {
            adapter.update_latency(latency);
            adapter.render_interleaved(out, channels, T::from_sample_);
        }
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        // Sole producer and sole handoff. The receiver stays alive until the
        // device thread recovers the adapter after dropping the stream.
        if let Some(adapter) = self.adapter.take() {
            let _ = self.return_to.push(adapter);
        }
    }
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut callback: Callback,
    failed: Arc<AtomicBool>,
) -> Result<Stream, cpal::BuildStreamError> {
    let channels = usize::from(config.channels);
    let rate = f64::from(config.sample_rate.0);
    device.build_output_stream(
        config,
        move |out: &mut [T], info| {
            let time = info.timestamp();
            let latency = time
                .playback
                .duration_since(&time.callback)
                .map_or(0, |d| (d.as_secs_f64() * rate) as usize);
            callback.render(out, channels, latency);
        },
        move |_| failed.store(true, Ordering::Release),
        None,
    )
}

fn open_device(rate: u32) -> Option<(cpal::Device, StreamConfig, SampleFormat)> {
    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let config = device
        .supported_output_configs()
        .ok()?
        .filter(|c| {
            c.min_sample_rate().0 <= rate
                && c.max_sample_rate().0 >= rate
                && matches!(
                    c.sample_format(),
                    SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16 | SampleFormat::I32
                )
        })
        .min_by_key(|c| {
            (
                c.channels().abs_diff(2),
                c.sample_format() != SampleFormat::F32,
            )
        })?;
    let format = config.sample_format();
    Some((
        device,
        config.with_sample_rate(cpal::SampleRate(rate)).config(),
        format,
    ))
}

fn recover(rx: &mut Consumer<BlockAdapter>) -> BlockAdapter {
    loop {
        if let Ok(adapter) = rx.pop() {
            return adapter;
        }
        thread::park_timeout(Duration::from_millis(1));
    }
}

fn device_loop(
    graph: AudioGraph,
    stop: &AtomicBool,
    startup: mpsc::SyncSender<bool>,
) -> AudioGraph {
    let rate = graph.sample_rate();
    let block = graph.block_size();
    let interval = Duration::from_secs_f64(block as f64 / f64::from(rate));
    let mut sink = vec![0.0; block * 2];
    let mut adapter = BlockAdapter::new(graph);
    let mut backoff = Duration::from_millis(250);
    let mut startup = Some(startup);
    while !stop.load(Ordering::Acquire) {
        if let Some((device, config, format)) = open_device(rate) {
            let (tx, mut rx) = RingBuffer::new(1);
            let callback = Callback {
                adapter: Some(adapter),
                return_to: tx,
            };
            let failed = Arc::new(AtomicBool::new(false));
            let result = match format {
                SampleFormat::F32 => stream::<f32>(&device, &config, callback, failed.clone()),
                SampleFormat::I16 => stream::<i16>(&device, &config, callback, failed.clone()),
                SampleFormat::U16 => stream::<u16>(&device, &config, callback, failed.clone()),
                SampleFormat::I32 => stream::<i32>(&device, &config, callback, failed.clone()),
                _ => unreachable!("filtered sample formats"),
            };
            if let Ok(stream) = result {
                if stream.play().is_ok() {
                    if let Some(ready) = startup.take() {
                        let _ = ready.send(true);
                    }
                    backoff = Duration::from_millis(250);
                    while !stop.load(Ordering::Acquire) && !failed.load(Ordering::Acquire) {
                        thread::park_timeout(Duration::from_millis(5));
                    }
                }
                drop(stream);
            }
            adapter = recover(&mut rx);
            if failed.load(Ordering::Acquire) {
                adapter.output_xrun();
            }
        }
        if let Some(ready) = startup.take() {
            let _ = ready.send(false);
        }
        adapter.update_latency(0);
        let mut next = Instant::now();
        let reopen = next + backoff;
        while !stop.load(Ordering::Acquire) && next < reopen {
            adapter.render_interleaved(&mut sink, 2, |x| x);
            next += interval;
            thread::park_timeout(next.saturating_duration_since(Instant::now()));
        }
        backoff = (backoff * 2).min(Duration::from_secs(2));
    }
    adapter.into_graph()
}
