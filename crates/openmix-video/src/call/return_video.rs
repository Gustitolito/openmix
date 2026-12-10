//! A single H.264 encoder per active return route and quality preset.
#![forbid(unsafe_code)]

use std::{
    collections::{HashMap, HashSet},
    io,
    process::Stdio,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use openmix_core::{CallVideoPreset, OutputRoutingSource};
use parking_lot::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, ChildStdout, Command},
    sync::{Notify, broadcast, watch},
    time::{self, Instant},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use webrtc::{
    media::Sample, track::track_local::track_local_static_sample::TrackLocalStaticSample,
};

use crate::{CompositorOutputFrame, FfmpegCliBackend, PixelFormat};

use super::h264::{self, AccessUnits};

pub(super) type ReturnKey = (OutputRoutingSource, CallVideoPreset);
const FRAME_TIME: Duration = Duration::from_nanos(33_333_334);
const IDR_THROTTLE: Duration = Duration::from_millis(250);

#[derive(Debug)]
struct Encoded {
    bytes: Arc<[u8]>,
    idr: bool,
}

#[derive(Debug)]
pub(super) struct CallReturnEncoder {
    input: watch::Sender<Option<CompositorOutputFrame>>,
    output: broadcast::Sender<Arc<Encoded>>,
    request_idr: Arc<AtomicBool>,
    stop: CancellationToken,
}

impl Drop for CallReturnEncoder {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[derive(Debug, Default)]
pub(crate) struct CallReturnEncoders {
    groups: Mutex<HashMap<ReturnKey, Weak<CallReturnEncoder>>>,
}

impl CallReturnEncoders {
    fn subscribe(
        &self,
        key: ReturnKey,
        ffmpeg: &FfmpegCliBackend,
        tasks: &TaskTracker,
    ) -> Arc<CallReturnEncoder> {
        let mut groups = self.groups.lock();
        if let Some(encoder) = groups.get(&key).and_then(Weak::upgrade) {
            return encoder;
        }
        let (input, frames) = watch::channel(None);
        let (output, _) = broadcast::channel(6);
        let encoder = Arc::new(CallReturnEncoder {
            input,
            output: output.clone(),
            request_idr: Arc::default(),
            stop: CancellationToken::new(),
        });
        tasks.spawn(encode(
            ffmpeg.clone(),
            key.1,
            frames,
            output,
            encoder.request_idr.clone(),
            encoder.stop.clone(),
        ));
        groups.insert(key, Arc::downgrade(&encoder));
        encoder
    }

    pub(crate) fn routes(&self) -> HashSet<OutputRoutingSource> {
        let mut groups = self.groups.lock();
        groups.retain(|_, group| group.strong_count() > 0);
        groups.keys().map(|(route, _)| *route).collect()
    }

    pub(crate) fn push(&self, route: OutputRoutingSource, frame: &CompositorOutputFrame) {
        for (&(source, _), group) in self.groups.lock().iter() {
            if source == route
                && let Some(group) = group.upgrade()
            {
                group.input.send_replace(Some(frame.clone()));
            }
        }
    }
}

pub(super) async fn send(
    track: Arc<TrackLocalStaticSample>,
    mut route: watch::Receiver<ReturnKey>,
    encoders: Arc<CallReturnEncoders>,
    ffmpeg: FfmpegCliBackend,
    tasks: TaskTracker,
    request_idr: Arc<Notify>,
) {
    loop {
        let selected = *route.borrow_and_update();
        let encoder = encoders.subscribe(selected, &ffmpeg, &tasks);
        let mut output = encoder.output.subscribe();
        encoder.request_idr.store(true, Ordering::Relaxed);
        let mut wait_for_idr = true;
        loop {
            tokio::select! {
                changed = route.changed() => {
                    if changed.is_err() { return; }
                    break;
                }
                packet = output.recv() => match packet {
                    Ok(packet) if !wait_for_idr || packet.idr => {
                        wait_for_idr = false;
                        if track.write_sample(&Sample {
                            data: Bytes::from_owner(packet.bytes.clone()),
                            duration: FRAME_TIME,
                            ..Sample::default()
                        }).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                    Err(broadcast::error::RecvError::Lagged(_)) => wait_for_idr = true,
                    Ok(_) => {}
                },
                () = request_idr.notified() => {
                    encoder.request_idr.store(true, Ordering::Relaxed);
                }
            }
        }
    }
}

async fn encode(
    ffmpeg: FfmpegCliBackend,
    preset: CallVideoPreset,
    mut frames: watch::Receiver<Option<CompositorOutputFrame>>,
    output: broadcast::Sender<Arc<Encoded>>,
    request_idr: Arc<AtomicBool>,
    stop: CancellationToken,
) {
    loop {
        let first = frames.borrow_and_update().clone();
        let Some(first) = first else {
            tokio::select! {
                () = stop.cancelled() => return,
                result = frames.changed() => if result.is_err() { return; },
            }
            continue;
        };
        let geometry = first.geometry();
        request_idr.store(false, Ordering::Relaxed);
        let (width, height) = (preset.width(), preset.height());
        let mut command: Command = ffmpeg.ffmpeg().into();
        let child = command
            .args(["-hide_banner", "-loglevel", "error", "-filter_threads", "1", "-f", "rawvideo",
                "-pixel_format", geometry.2.ffmpeg_name(), "-video_size", &format!("{}x{}", geometry.0, geometry.1),
                "-framerate", "30", "-i", "pipe:0", "-an",
                "-vf", &format!("scale={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1"),
                "-pix_fmt", "yuv420p", "-c:v", "libx264", "-threads", "1",
                "-preset", "ultrafast", "-tune", "zerolatency", "-profile:v", "baseline", "-level:v", "3.1",
                "-bf", "0", "-g", "30", "-sc_threshold", "0", "-x264-params", "aud=1:repeat-headers=1",
                "-b:v", &format!("{}k", preset.bitrate_kbps()), "-flush_packets", "1",
                "-f", "h264", "pipe:1"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .kill_on_drop(true).spawn();
        if let Ok(mut child) = child {
            let (Some(input), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
                return;
            };
            tokio::select! {
                () = stop.cancelled() => {}
                _ = feed(input, first, &mut frames, geometry, &request_idr) => {}
                _ = read_units(stdout, &output) => {}
            }
            let _ = child.kill().await;
        } else {
            tokio::select! {
                () = stop.cancelled() => return,
                () = time::sleep(Duration::from_secs(1)) => {}
            }
        }
        if stop.is_cancelled() {
            return;
        }
        // Avoid restarting an encoder in a tight loop if it rejects its input.
        tokio::select! {
            () = stop.cancelled() => return,
            () = time::sleep(Duration::from_millis(33)) => {}
        }
    }
}

async fn feed(
    mut input: ChildStdin,
    mut frame: CompositorOutputFrame,
    frames: &mut watch::Receiver<Option<CompositorOutputFrame>>,
    geometry: (u32, u32, PixelFormat),
    request_idr: &AtomicBool,
) -> io::Result<()> {
    let started = Instant::now();
    let mut cadence = time::interval_at(started + FRAME_TIME, FRAME_TIME);
    cadence.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut pixels = Vec::new();
    loop {
        if frame.geometry() != geometry
            || (started.elapsed() >= IDR_THROTTLE && request_idr.load(Ordering::Relaxed))
        {
            // libx264's CLI has no per-frame keyframe command on a raw pipe. Restarting
            // the shared encoder produces a fresh SPS/PPS and IDR for every subscriber.
            return Ok(());
        }
        pixels.clear();
        if frame.write_tight(&mut pixels).is_ok() {
            input.write_all(&pixels).await?;
        }
        // Retain the latest production frame when the studio clock runs below 30 fps.
        cadence.tick().await;
        let Some(next) = frames.borrow_and_update().clone() else {
            return Ok(());
        };
        frame = next;
    }
}

async fn read_units(
    stdout: ChildStdout,
    output: &broadcast::Sender<Arc<Encoded>>,
) -> io::Result<()> {
    let mut stdout = stdout;
    let mut chunk = vec![0; 32 * 1024];
    let mut units = AccessUnits::default();
    loop {
        let count = stdout.read(&mut chunk).await?;
        if count == 0 {
            return Ok(());
        }
        units.push(&chunk[..count], |unit| {
            let idr = h264::is_idr(unit);
            let _ = output.send(Arc::new(Encoded {
                bytes: Arc::from(unit),
                idr,
            }));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn guests_share_only_matching_route_and_preset() {
        let encoders = CallReturnEncoders::default();
        let backend = FfmpegCliBackend::new(crate::FfmpegPaths::default());
        let tasks = TaskTracker::new();
        let route = OutputRoutingSource::Program;
        let low = (route, CallVideoPreset::Low360p30);
        let high = (route, CallVideoPreset::High720p30);
        let first = encoders.subscribe(low, &backend, &tasks);
        let second = encoders.subscribe(low, &backend, &tasks);
        let third = encoders.subscribe(high, &backend, &tasks);
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &third));
        assert_eq!(encoders.routes(), HashSet::from([route]));
        drop((first, second, third));
        tasks.close();
        time::timeout(Duration::from_secs(1), tasks.wait())
            .await
            .unwrap();
        assert!(encoders.routes().is_empty());
    }
}
