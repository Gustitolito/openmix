//! A single H.264 encoder per active return route and quality preset.
#![forbid(unsafe_code)]

use std::{
    collections::{HashMap, HashSet},
    io,
    process::{Command as StdCommand, Stdio},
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

use crate::{CompositorOutputFrame, FfmpegCliBackend, HwAccelProbe, PixelFormat};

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

const RETURN_ENCODERS: &[&str] = &[
    "libx264",
    "h264_nvenc",
    "h264_videotoolbox",
    "h264_mf",
    "h264_qsv",
    "h264_amf",
    "h264_vaapi",
    "libopenh264",
];
// Some encoders emit their own AUD. Normalize to one delimiter per access unit.
const RETURN_BITSTREAM_FILTER: &str =
    "h264_mp4toannexb,filter_units=remove_types=9,h264_metadata=aud=insert";

fn select_encoder(mut verified: impl FnMut(&str) -> bool) -> Option<&'static str> {
    RETURN_ENCODERS.iter().copied().find(|name| verified(name))
}

fn return_encoding_args(cmd: &mut StdCommand, encoder: &str, bitrate: u32) {
    cmd.args(["-c:v", encoder, "-threads:v", "1", "-bf", "0", "-g", "30"]);
    if encoder != "h264_vaapi" {
        let format = crate::hardware::encoder_pixel_format(encoder).unwrap_or("yuv420p");
        cmd.args(["-pix_fmt", format]);
    }
    match encoder {
        "libx264" => {
            cmd.args([
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-profile:v",
                "baseline",
                "-level:v",
                "3.1",
                "-sc_threshold",
                "0",
            ]);
        }
        "h264_nvenc" => {
            cmd.args([
                "-preset",
                "p1",
                "-tune",
                "ull",
                "-profile:v",
                "baseline",
                "-zerolatency",
                "1",
                "-delay",
                "0",
            ]);
        }
        "h264_videotoolbox" => {
            cmd.args([
                "-realtime",
                "true",
                "-profile:v",
                "baseline",
                "-level:v",
                "3.1",
            ]);
        }
        "h264_mf" => {
            cmd.args(["-scenario", "video_conference", "-profile:v", "66"]);
        }
        "h264_qsv" => {
            cmd.args(["-async_depth", "1", "-profile:v", "66"]);
        }
        "h264_amf" => {
            cmd.args([
                "-usage",
                "ultralowlatency",
                "-profile:v",
                "constrained_baseline",
            ]);
        }
        "h264_vaapi" => {
            cmd.args(["-profile:v", "constrained_baseline"]);
        }
        _ => {}
    }
    cmd.args([
        "-b:v",
        &format!("{bitrate}k"),
        "-bsf:v",
        RETURN_BITSTREAM_FILTER,
        "-flush_packets",
        "1",
        "-f",
        "h264",
        "pipe:1",
    ]);
}

fn probe_return_encoder(
    ffmpeg: FfmpegCliBackend,
    preset: CallVideoPreset,
    stop: &CancellationToken,
) -> Option<&'static str> {
    let probe = HwAccelProbe::new(ffmpeg);
    select_encoder(|encoder| {
        if stop.is_cancelled() {
            return false;
        }
        let mut cmd = probe.ffmpeg_encoder_probe(encoder, preset.width(), preset.height());
        cmd.args(["-frames:v", "3"]);
        return_encoding_args(&mut cmd, encoder, preset.bitrate_kbps());
        crate::ffmpeg::capture(
            &mut cmd,
            Duration::from_millis(1500),
            &AtomicBool::new(false),
        )
        .is_some_and(|bytes| {
            let mut units = AccessUnits::default();
            let mut pictures = 0;
            let mut idr_with_headers = false;
            units.push(&bytes, |unit| {
                let contains = |kind| h264::nals(unit).any(|nal| nal[0] & 0x1f == kind);
                pictures += usize::from(contains(1) || contains(5));
                idr_with_headers |= h264::is_idr(unit) && contains(7) && contains(8);
            });
            pictures == 2 && idr_with_headers
        })
    })
}

fn return_command(
    ffmpeg: &FfmpegCliBackend,
    preset: CallVideoPreset,
    (w, h, format): (u32, u32, PixelFormat),
    encoder: &str,
) -> StdCommand {
    let (width, height) = (preset.width(), preset.height());
    let mut cmd = ffmpeg.ffmpeg();
    cmd.args(["-hide_banner", "-loglevel", "error", "-filter_threads", "1"]);
    let vaapi = encoder == "h264_vaapi";
    if vaapi {
        cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
    }
    let upload = if vaapi { ",format=nv12,hwupload" } else { "" };
    cmd.args([
        "-f", "rawvideo", "-pixel_format", format.ffmpeg_name(),
        "-video_size", &format!("{w}x{h}"), "-framerate", "30", "-i", "pipe:0", "-an",
        "-vf", &format!("scale={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1{upload}"),
    ]);
    return_encoding_args(&mut cmd, encoder, preset.bitrate_kbps());
    cmd
}

async fn encode(
    ffmpeg: FfmpegCliBackend,
    preset: CallVideoPreset,
    mut frames: watch::Receiver<Option<CompositorOutputFrame>>,
    output: broadcast::Sender<Arc<Encoded>>,
    request_idr: Arc<AtomicBool>,
    stop: CancellationToken,
) {
    let mut selected = None;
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
        let encoder = if let Some(encoder) = selected {
            encoder
        } else {
            let backend = ffmpeg.clone();
            let cancel = stop.clone();
            let probe =
                tokio::task::spawn_blocking(move || probe_return_encoder(backend, preset, &cancel));
            let result = tokio::select! {
                () = stop.cancelled() => return,
                result = probe => result,
            };
            let Ok(Some(encoder)) = result else {
                return;
            };
            selected = Some(encoder);
            encoder
        };
        let mut command: Command = return_command(&ffmpeg, preset, geometry, encoder).into();
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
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
            // The encoder CLI has no per-frame keyframe command on a raw pipe. Restarting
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

    #[test]
    fn selects_first_verified_return_encoder() {
        assert_eq!(select_encoder(|_| true), Some("libx264"));
        assert_eq!(
            select_encoder(|name| matches!(name, "h264_videotoolbox" | "h264_mf" | "libopenh264")),
            Some("h264_videotoolbox")
        );
        for &encoder in RETURN_ENCODERS {
            assert_eq!(select_encoder(|name| name == encoder), Some(encoder));
        }
        assert_eq!(select_encoder(|_| false), None);
    }

    #[test]
    fn return_encoder_arguments_keep_annex_b_and_encoder_specific_options() {
        let backend = FfmpegCliBackend::new(crate::FfmpegPaths::default());
        for (encoder, expected) in [
            ("libx264", ["-preset", "ultrafast"]),
            ("h264_nvenc", ["-tune", "ull"]),
            ("h264_videotoolbox", ["-realtime", "true"]),
            ("h264_mf", ["-profile:v", "66"]),
            ("libopenh264", ["-pix_fmt", "yuv420p"]),
            ("h264_qsv", ["-async_depth", "1"]),
            ("h264_amf", ["-profile:v", "constrained_baseline"]),
            ("h264_vaapi", ["-vaapi_device", "/dev/dri/renderD128"]),
        ] {
            let command = return_command(
                &backend,
                CallVideoPreset::Low360p30,
                (1920, 1080, PixelFormat::Nv12),
                encoder,
            );
            let args: Vec<_> = command.get_args().collect();
            let has = |pair: [&str; 2]| args.windows(2).any(|arg| arg == pair);
            assert!(has(expected), "{encoder}: {args:?}");
            assert!(has(["-c:v", encoder]));
            assert!(has(["-bsf:v", RETURN_BITSTREAM_FILTER]));
            assert!(has(["-f", "h264"]));
            assert!(has(["-bf", "0"]));
            assert!(has(["-g", "30"]));
            assert_eq!(has(["-preset", "ultrafast"]), encoder == "libx264");
            assert_eq!(has(["-tune", "zerolatency"]), encoder == "libx264");
        }
    }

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
