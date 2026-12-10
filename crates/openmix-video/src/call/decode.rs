//! Bounded, cancellable guest H.264 decoding.
#![forbid(unsafe_code)]

use std::{
    io,
    process::Stdio,
    sync::{Arc, Weak, atomic::Ordering},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
};
use tokio_util::sync::CancellationToken;
use webrtc::{
    peer_connection::RTCPeerConnection,
    rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication,
    track::track_remote::TrackRemote,
};

use crate::{
    AlphaMode, Colorimetry, FfmpegCliBackend, FrameBufferPool, FrameInfo, PixelFormat, Rational,
    RationalTimestamp,
};
use openmix_core::InputId;
use parking_lot::Mutex;

use super::{
    h264::{self, Depacketizer},
    peer::PacketTiming,
    source::GuestVideo,
};

const MAX_PIXELS: u32 = 3840 * 2160;
const AUD: &[u8] = &[0, 0, 0, 1, 9, 0xf0];

#[derive(Debug)]
pub(super) struct GuestDecoder {
    pub(super) id: InputId,
    pub(super) ffmpeg: FfmpegCliBackend,
    pub(super) pool: Arc<FrameBufferPool>,
    pub(super) video: Arc<GuestVideo>,
    pub(super) timing: Arc<Mutex<PacketTiming>>,
    pub(super) connection: Weak<RTCPeerConnection>,
}

impl GuestDecoder {
    pub(super) async fn receive(self, track: Arc<TrackRemote>, stop: CancellationToken) {
        let mut depacketizer = Depacketizer::default();
        let mut parameter_sets = [Vec::new(), Vec::new()];
        let mut sequence = 0;
        loop {
            let first = tokio::select! {
                () = stop.cancelled() => return,
                unit = self.bootstrap(&track, &mut depacketizer, &mut parameter_sets) => {
                    let Some(unit) = unit else { return };
                    unit
                }
            };
            let mut command: Command = self.ffmpeg.ffmpeg().into();
            // PAM is raw RGBA with a small per-frame header, so camera resolutions can change live.
            let Ok(mut child) = command
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-threads",
                    "1",
                    "-flags",
                    "low_delay",
                    "-fflags",
                    "nobuffer",
                    "-probesize",
                    "32",
                    "-analyzeduration",
                    "1",
                    "-max_pixels",
                    "8294400",
                    "-f",
                    "h264",
                    "-i",
                    "pipe:0",
                    "-an",
                    "-threads",
                    "1",
                    "-fps_mode",
                    "passthrough",
                    "-noautoscale",
                    "-pix_fmt",
                    "rgba",
                    "-c:v",
                    "pam",
                    "-flush_packets",
                    "1",
                    "-f",
                    "image2pipe",
                    "pipe:1",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
            else {
                return;
            };
            let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
                return;
            };
            tokio::select! {
                () = stop.cancelled() => {}
                _ = self.feed(input, &first, &track, &mut depacketizer) => {}
                _ = self.read_frames(output, &mut sequence) => {}
            }
            let _ = child.kill().await;
            self.video.frame.store(None);
            if stop.is_cancelled() {
                return;
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }

    async fn read_frames(&self, output: ChildStdout, sequence: &mut u64) -> io::Result<()> {
        let mut input = BufReader::new(output);
        let mut pixels = Vec::new();
        loop {
            let (width, height) = pam_header(&mut input).await?;
            let row_size = width as usize * 4;
            pixels.resize(row_size * height as usize, 0);
            input.read_exact(&mut pixels).await?;
            if self.video.muted.load(Ordering::Relaxed) {
                continue;
            }
            let mut planes = self
                .pool
                .acquire(width, height, PixelFormat::Rgba8)
                .map_err(io::Error::other)?;
            let stride = planes.plane_layout(0).unwrap().stride_bytes;
            for (dst, src) in planes
                .plane_bytes_mut(0)
                .unwrap()
                .chunks_exact_mut(stride)
                .zip(pixels.chunks_exact(row_size))
            {
                dst[..row_size].copy_from_slice(src);
            }
            let frame = FrameInfo {
                sequence: *sequence,
                source_id: Some(self.id),
                pts: RationalTimestamp::from_micros(
                    i64::try_from(*sequence)
                        .unwrap_or(i64::MAX)
                        .saturating_mul(1_000_000)
                        / 30,
                ),
                duration: Rational::new(1, 30).unwrap(),
                width,
                height,
                format: PixelFormat::Rgba8,
                colorimetry: Colorimetry::SRGB_FULL,
                alpha: AlphaMode::Opaque,
            }
            .with_planes(planes);
            self.video.frame.store(Some(Arc::new(frame)));
            *sequence += 1;
        }
    }

    async fn bootstrap(
        &self,
        track: &TrackRemote,
        depacketizer: &mut Depacketizer,
        parameter_sets: &mut [Vec<u8>; 2],
    ) -> Option<Vec<u8>> {
        let mut pli = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_secs(1),
        );
        pli.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let (packet, _) = tokio::select! {
                packet = track.read_rtp() => packet.ok()?,
                _ = pli.tick() => {
                    self.request_keyframe(track).await;
                    continue;
                }
            };
            self.timing.lock().add(&packet.header, 90_000.0);
            let Some(unit) = depacketizer.push(&packet) else {
                continue;
            };
            for nal in h264::nals(&unit) {
                if let kind @ (7 | 8) = nal[0] & 0x1f
                    && nal.len() <= 65_535
                {
                    let set = &mut parameter_sets[usize::from(kind - 7)];
                    set.clear();
                    set.extend_from_slice(h264::START);
                    set.extend_from_slice(nal);
                }
            }
            if h264::is_idr(&unit) && parameter_sets.iter().all(|set| !set.is_empty()) {
                return Some([AUD, &parameter_sets[0], &parameter_sets[1], &unit].concat());
            }
        }
    }

    async fn feed(
        &self,
        mut input: ChildStdin,
        first: &[u8],
        track: &TrackRemote,
        depacketizer: &mut Depacketizer,
    ) -> io::Result<()> {
        // The unbuffered H.264 demuxer may consume the first IDR while probing.
        input.write_all(first).await?;
        input.write_all(first).await?;
        let mut request_at = tokio::time::Instant::now();
        while let Ok((packet, _)) = track.read_rtp().await {
            self.timing.lock().add(&packet.header, 90_000.0);
            if let Some(unit) = depacketizer.push(&packet) {
                input.write_all(&unit).await?;
            } else if packet.header.marker && tokio::time::Instant::now() >= request_at {
                self.request_keyframe(track).await;
                request_at = tokio::time::Instant::now() + Duration::from_secs(1);
            }
        }
        Ok(())
    }

    async fn request_keyframe(&self, track: &TrackRemote) {
        if let Some(pc) = self.connection.upgrade() {
            let _ = pc
                .write_rtcp(&[Box::new(PictureLossIndication {
                    sender_ssrc: 0,
                    media_ssrc: track.ssrc(),
                })])
                .await;
        }
    }
}

async fn pam_header(input: &mut BufReader<ChildStdout>) -> io::Result<(u32, u32)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid FFmpeg PAM header");
    let mut line = String::new();
    if input.read_line(&mut line).await? == 0 || line.trim_end() != "P7" {
        return Err(invalid());
    }
    let (mut width, mut height, mut depth) = (0u32, 0u32, 0u32);
    for _ in 0..12 {
        line.clear();
        if input.read_line(&mut line).await? == 0 || line.len() > 128 {
            return Err(invalid());
        }
        if line.trim_end() == "ENDHDR" {
            return if width > 0
                && height > 0
                && depth == 4
                && width.saturating_mul(height) <= MAX_PIXELS
            {
                Ok((width, height))
            } else {
                Err(invalid())
            };
        }
        if let Some((key, value)) = line.trim_end().split_once(' ') {
            match key {
                "WIDTH" => width = value.parse().map_err(|_| invalid())?,
                "HEIGHT" => height = value.parse().map_err(|_| invalid())?,
                "DEPTH" => depth = value.parse().map_err(|_| invalid())?,
                _ => {}
            }
        }
    }
    Err(invalid())
}
