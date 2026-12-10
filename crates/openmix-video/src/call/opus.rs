//! Stereo Opus and the Call audio bridge.
#![forbid(unsafe_code)]

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use mousiki::{Application, Bandwidth, Bitrate, Channels, Decoder, Encoder, EncoderBuilderError};
use openmix_core::{CallReturnAudio, FrameRate, InputId};
use parking_lot::Mutex;
use tokio::{
    sync::watch,
    time::{self, MissedTickBehavior},
};
use webrtc::{
    media::Sample,
    track::{
        track_local::track_local_static_sample::TrackLocalStaticSample, track_remote::TrackRemote,
    },
};

use super::peer::PacketTiming;
use crate::{AudioBridgeFactory, engine::BusReader};

const RATE: u32 = 48_000;
const FRAMES: usize = 960;
const MAX_FRAMES: usize = 5760;
const TICK: Duration = Duration::from_millis(20);
const AUDIO_RATE: FrameRate = FrameRate { num: 50, den: 1 };

fn encoder() -> Result<Encoder, EncoderBuilderError> {
    let mut builder = Encoder::builder(RATE, Channels::Stereo, Application::Voip)
        .bitrate(Bitrate::Bits(64_000))
        .inband_fec(true)
        .packet_loss_perc(5);
    if cfg!(debug_assertions) {
        // Mousiki 0.2.1 has a debug assertion in hybrid Opus mode. SILK
        // wideband preserves FEC without entering the hybrid encoder.
        builder = builder.max_bandwidth(Bandwidth::Wideband);
    }
    builder.build()
}

pub(super) fn fmtp() -> &'static str {
    if cfg!(debug_assertions) {
        "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1;maxplaybackrate=16000"
    } else {
        "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1"
    }
}

pub(super) async fn receive(
    track: &TrackRemote,
    audio: &dyn AudioBridgeFactory,
    id: InputId,
    timing: &Mutex<PacketTiming>,
) {
    let Ok(mut decoder) = Decoder::new(RATE, Channels::Stereo) else {
        return;
    };
    let mut ingest = audio.attach_input_ingest(id, RATE, 2);
    let mut pcm = vec![0.0; MAX_FRAMES * 2];
    let mut next_sequence: Option<u16> = None;
    let mut frame_size = FRAMES;
    let mut retry = time::Instant::now() + Duration::from_secs(1);
    while let Ok((packet, _)) = track.read_rtp().await {
        let sequence = packet.header.sequence_number;
        let missing = next_sequence.map_or(0, |next| sequence.wrapping_sub(next));
        if missing > u16::MAX / 2 {
            continue; // Reordered or duplicate packet.
        }
        timing.lock().add(&packet.header, f64::from(RATE));
        next_sequence = Some(sequence.wrapping_add(1));
        if ingest.is_none() && time::Instant::now() >= retry {
            ingest = audio.attach_input_ingest(id, RATE, 2);
            retry = time::Instant::now() + Duration::from_secs(1);
        }
        if missing > 6 {
            let _ = decoder.reset_state();
            if let Some(ingest) = &mut ingest {
                ingest.flush();
            }
        } else {
            for _ in 0..missing {
                if let Ok(frames) = decoder.conceal_float(&mut pcm[..frame_size * 2])
                    && let Some(ingest) = &mut ingest
                {
                    ingest.push_interleaved(&pcm[..frames * 2]);
                }
            }
        }
        let frames = if cfg!(debug_assertions)
            && packet
                .payload
                .first()
                .is_some_and(|toc| (12..=15).contains(&(toc >> 3)))
        {
            // RFC 6716 Table 2 identifies hybrid packets by their TOC config.
            // Conceal one if a guest exceeds the advertised playback bandwidth.
            decoder.conceal_float(&mut pcm[..frame_size * 2])
        } else {
            decoder.decode_float(&packet.payload, &mut pcm, false)
        };
        if let Ok(frames) = frames
            && frames > 0
        {
            frame_size = frames;
            if let Some(ingest) = &mut ingest {
                ingest.push_interleaved(&pcm[..frames * 2]);
            }
        }
    }
}

pub(super) async fn send(
    track: Arc<TrackLocalStaticSample>,
    audio: Option<Arc<dyn AudioBridgeFactory>>,
    id: InputId,
    mut route: watch::Receiver<CallReturnAudio>,
) {
    let Ok(mut encoder) = encoder() else { return };
    let mut interval = time::interval(TICK);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut mode = None;
    let mut reader = BusReader::from_tap(None);
    let mut retry = time::Instant::now();
    let mut packet = [0; 1275];
    loop {
        interval.tick().await;
        let selected = *route.borrow_and_update();
        if mode != Some(selected) || (!reader.has_tap() && time::Instant::now() >= retry) {
            mode = Some(selected);
            reader = BusReader::from_tap(None); // Release the old tap before attaching its replacement.
            if let Some(audio) = &audio {
                let tap = match selected {
                    CallReturnAudio::MixMinus { bus } => audio.attach_mix_minus_tap(bus, id),
                    CallReturnAudio::Bus { bus } => audio.attach_bus_tap(bus),
                    CallReturnAudio::Muted => None,
                };
                reader = BusReader::from_tap(tap);
            }
            retry = time::Instant::now() + Duration::from_secs(1);
        }
        let reserve = reader.reserve_frames(AUDIO_RATE, 1);
        let (pcm, _) = reader.read(AUDIO_RATE, reserve);
        if let Ok(size) = encoder.encode_float(pcm, &mut packet)
            && track
                .write_sample(&Sample {
                    data: Bytes::copy_from_slice(&packet[..size]),
                    duration: TICK,
                    ..Sample::default()
                })
                .await
                .is_err()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_float_round_trip_and_concealment() {
        let mut encoder = encoder().unwrap();
        let mut decoder = Decoder::new(RATE, Channels::Stereo).unwrap();
        let mut packet = [0; 1275];
        let mut pcm = [0.0; FRAMES * 2];
        let mut round_trip = Vec::new();
        let mut original = Vec::new();
        for sample in 0..8_i16 {
            for (frame, pair) in (0..960_i16).zip(pcm.as_chunks_mut::<2>().0) {
                let phase = (f32::from(sample) * 960.0 + f32::from(frame))
                    * (std::f32::consts::TAU * 440.0 / 48_000.0);
                pair.fill(phase.sin() * 0.3);
            }
            original.extend(pcm.iter().step_by(2).copied());
            let bytes = encoder.encode_float(&pcm, &mut packet).unwrap();
            assert_eq!(
                decoder
                    .decode_float(&packet[..bytes], &mut pcm, false)
                    .unwrap(),
                FRAMES
            );
            round_trip.extend(pcm.iter().step_by(2).copied());
        }
        let correlation = (0..FRAMES)
            .map(|lag| {
                let (dot, input, output) = original
                    .iter()
                    .zip(&round_trip[lag..])
                    .fold((0.0, 0.0, 0.0), |(dot, input, output), (a, b)| {
                        (dot + a * b, input + a * a, output + b * b)
                    });
                dot / (input * output).sqrt().max(f32::EPSILON)
            })
            .fold(0.0_f32, f32::max);
        assert!(round_trip.iter().map(|sample| sample * sample).sum::<f32>() > 5.0);
        assert!(correlation > 0.1, "{correlation}");
        assert_eq!(decoder.conceal_float(&mut pcm).unwrap(), FRAMES);
    }
}
