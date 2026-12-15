use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum HwDecoderKind {
    #[default]
    Auto,
    D3d11va, // Windows Direct3D 11 Video Acceleration (NVIDIA, AMD, Intel)
    Nvdec,   // NVIDIA NVDEC / CUVID (Windows & Linux)
    Qsv,     // Intel Quick Sync Video / oneVPL (Windows & Linux)
    Vaapi,   // Linux Video Acceleration API (AMD, Intel)
    VideoToolbox,
    Software, // Multithreaded FFmpeg CPU decoder (always available when FFmpeg present)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EncoderPreference {
    /// Automatically picks highest-priority verified hardware encoder, falling back to Software.
    #[default]
    AutoHw,
    Nvenc, // h264_nvenc / hevc_nvenc / av1_nvenc
    Qsv,   // h264_qsv / hevc_qsv / av1_qsv
    Amf,   // h264_amf / hevc_amf / av1_amf (Windows AMD)
    Vaapi, // h264_vaapi / hevc_vaapi / av1_vaapi (Linux AMD/Intel)
    VideoToolbox,
    Software, // CPU encoders and platform fallbacks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
    Av1,
    ProRes422, // Recording only (MOV / MKV)
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HwCapabilities {
    pub available_decoders: Vec<HwDecoderKind>,
    pub available_encoders: Vec<(EncoderPreference, VideoCodec)>,
}

use std::{
    io::Write as _,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use crate::{FfmpegCliBackend, VideoError, VideoEvent};

const DECODER_SAMPLE_ENCODERS: &[&str] = &[
    "libx264",
    "libopenh264",
    "h264_mf",
    "h264_videotoolbox",
    "h264_nvenc",
    "h264_qsv",
    "h264_amf",
    "h264_vaapi",
];

const VERIFICATION_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone)]
pub struct HwAccelProbe {
    backend: FfmpegCliBackend,
}

impl HwAccelProbe {
    #[must_use]
    pub const fn new(backend: FfmpegCliBackend) -> Self {
        Self { backend }
    }

    #[must_use]
    pub fn decoder_candidates(requested: HwDecoderKind) -> Vec<HwDecoderKind> {
        let automatic = if cfg!(windows) {
            HwDecoderKind::D3d11va
        } else {
            HwDecoderKind::Vaapi
        };
        let ladder: &[HwDecoderKind] = if cfg!(any(windows, target_os = "linux")) {
            &[automatic, HwDecoderKind::Nvdec, HwDecoderKind::Qsv]
        } else if cfg!(target_os = "macos") {
            &[HwDecoderKind::VideoToolbox]
        } else {
            &[]
        };
        candidates(
            requested,
            HwDecoderKind::Auto,
            HwDecoderKind::Software,
            ladder,
        )
    }

    #[must_use]
    pub fn encoder_candidates(
        requested: EncoderPreference,
        codec: VideoCodec,
    ) -> Vec<EncoderPreference> {
        if codec == VideoCodec::ProRes422 {
            return if cfg!(target_os = "macos") && requested != EncoderPreference::Software {
                vec![EncoderPreference::VideoToolbox, EncoderPreference::Software]
            } else {
                vec![EncoderPreference::Software]
            };
        }
        let ladder: &[EncoderPreference] = if cfg!(windows) {
            &[
                EncoderPreference::Nvenc,
                EncoderPreference::Qsv,
                EncoderPreference::Amf,
            ]
        } else if cfg!(target_os = "linux") {
            &[
                EncoderPreference::Nvenc,
                EncoderPreference::Vaapi,
                EncoderPreference::Qsv,
            ]
        } else if cfg!(target_os = "macos") {
            &[EncoderPreference::VideoToolbox]
        } else {
            &[]
        };
        candidates(
            requested,
            EncoderPreference::AutoHw,
            EncoderPreference::Software,
            ladder,
        )
    }

    #[must_use]
    pub fn probe(&self) -> HwCapabilities {
        self.probe_cancellable(&AtomicBool::new(false))
    }

    pub(crate) fn probe_cancellable(&self, cancel: &AtomicBool) -> HwCapabilities {
        let sample = std::sync::OnceLock::new();
        std::thread::scope(|scope| {
            let sample = &sample;
            let decoders = Self::decoder_candidates(HwDecoderKind::Auto)
                .into_iter()
                .map(|kind| {
                    (
                        kind,
                        scope.spawn(move || {
                            sample
                                .get_or_init(|| self.decoder_sample(cancel))
                                .as_ref()
                                .is_some_and(|file| self.verify_decoder(kind, file.path(), cancel))
                        }),
                    )
                })
                .collect::<Vec<_>>();
            let encoders = [
                VideoCodec::H264,
                VideoCodec::Hevc,
                VideoCodec::Av1,
                VideoCodec::ProRes422,
            ]
            .into_iter()
            .flat_map(|codec| {
                Self::encoder_candidates(EncoderPreference::AutoHw, codec)
                    .into_iter()
                    .map(move |kind| (kind, codec))
            })
            .map(|(kind, codec)| {
                (
                    (kind, codec),
                    scope.spawn(move || self.verify_encoder(kind, codec, cancel).is_some()),
                )
            })
            .collect::<Vec<_>>();
            HwCapabilities {
                available_decoders: decoders
                    .into_iter()
                    .filter_map(|(kind, job)| job.join().unwrap_or(false).then_some(kind))
                    .collect(),
                available_encoders: encoders
                    .into_iter()
                    .filter_map(|(choice, job)| job.join().unwrap_or(false).then_some(choice))
                    .collect(),
            }
        })
    }

    pub fn open_decoder<T>(
        requested: HwDecoderKind,
        context: &str,
        initialize: impl FnMut(HwDecoderKind) -> Result<T, VideoError>,
        emit: impl FnMut(VideoEvent),
    ) -> Result<(HwDecoderKind, T), VideoError> {
        cascade(
            Self::decoder_candidates(requested),
            context,
            initialize,
            emit,
        )
    }

    pub fn open_encoder<T>(
        requested: EncoderPreference,
        codec: VideoCodec,
        context: &str,
        initialize: impl FnMut(EncoderPreference) -> Result<T, VideoError>,
        emit: impl FnMut(VideoEvent),
    ) -> Result<(EncoderPreference, T), VideoError> {
        cascade(
            Self::encoder_candidates(requested, codec),
            context,
            initialize,
            emit,
        )
    }

    pub(crate) fn verify_encoder(
        &self,
        kind: EncoderPreference,
        codec: VideoCodec,
        cancel: &AtomicBool,
    ) -> Option<&'static str> {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        // Share one uncached probe per encoder while allowing unrelated codecs
        // to initialize in parallel.
        let verification = self
            .backend
            .verified_encoders
            .lock()
            .entry((kind, codec))
            .or_default()
            .clone();
        let mut verified = loop {
            if let Some(verified) = verification.try_lock_for(Duration::from_millis(10)) {
                break verified;
            }
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
        };
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(name) = *verified {
            return Some(name);
        }
        let name = encoder_names(kind, codec).iter().copied().find(|name| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let mut cmd = self.ffmpeg_encoder_probe(name, 256, 256);
            cmd.args(["-frames:v", "1", "-threads", "2", "-c:v", name]);
            if let Some(format) = encoder_pixel_format(name) {
                cmd.args(["-pix_fmt", format]);
            }
            if kind == EncoderPreference::VideoToolbox {
                if codec == VideoCodec::ProRes422 {
                    cmd.args(["-profile:v", "standard"]);
                } else {
                    cmd.args(["-bf", "0", "-allow_sw", "1", "-b:v", "4000k"]);
                    if codec == VideoCodec::H264 {
                        cmd.args(["-profile:v", "high"]);
                    }
                }
            }
            if *name == "libsvtav1" {
                cmd.args(["-preset", "12", "-svtav1-params", "lp=2"]);
            }
            crate::ffmpeg::capture(cmd.args(["-f", "null", "-"]), VERIFICATION_TIMEOUT, cancel)
                .is_some()
        })?;
        *verified = Some(name);
        Some(name)
    }

    fn decoder_sample(&self, cancel: &AtomicBool) -> Option<tempfile::NamedTempFile> {
        let bytes = DECODER_SAMPLE_ENCODERS.iter().find_map(|encoder| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let mut cmd = self.ffmpeg_encoder_probe(encoder, 256, 256);
            cmd.args(["-frames:v", "1", "-c:v", encoder, "-threads:v", "1"]);
            if let Some(format) = encoder_pixel_format(encoder) {
                cmd.args(["-pix_fmt", format]);
            }
            crate::ffmpeg::capture(
                cmd.args(["-f", "h264", "pipe:1"]),
                VERIFICATION_TIMEOUT,
                cancel,
            )
            .filter(|data| !data.is_empty())
        })?;
        let mut file = tempfile::NamedTempFile::new().ok()?;
        file.write_all(&bytes).ok()?;
        Some(file)
    }

    pub(crate) fn ffmpeg_encoder_probe(&self, encoder: &str, width: u32, height: u32) -> Command {
        let mut cmd = self.backend.ffmpeg();
        cmd.args(["-hide_banner", "-loglevel", "error", "-filter_threads", "1"]);
        let vaapi = encoder.ends_with("_vaapi");
        if vaapi {
            cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
        }
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            &format!("color=black:s={width}x{height}:r=30"),
        ]);
        if vaapi {
            cmd.args(["-vf", "format=nv12,hwupload"]);
        }
        cmd
    }

    fn verify_decoder(
        &self,
        kind: HwDecoderKind,
        sample: &std::path::Path,
        cancel: &AtomicBool,
    ) -> bool {
        let Ok(input) = std::fs::File::open(sample) else {
            return false;
        };
        let mut decode = self.backend.ffmpeg();
        decode.stdin(Stdio::from(input));
        if let Some(name) = decoder_name(kind) {
            decode.args(["-hwaccel", name]);
        }
        crate::ffmpeg::capture(
            decode.args([
                "-v",
                "error",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-frames:v",
                "1",
                "-f",
                "null",
                "-",
            ]),
            VERIFICATION_TIMEOUT,
            cancel,
        )
        .is_some()
    }
}

pub(crate) const fn decoder_name(kind: HwDecoderKind) -> Option<&'static str> {
    match kind {
        HwDecoderKind::D3d11va => Some("d3d11va"),
        HwDecoderKind::Nvdec => Some("cuda"),
        HwDecoderKind::Qsv => Some("qsv"),
        HwDecoderKind::Vaapi => Some("vaapi"),
        HwDecoderKind::VideoToolbox => Some("videotoolbox"),
        HwDecoderKind::Auto | HwDecoderKind::Software => None,
    }
}

pub(crate) fn encoder_pixel_format(encoder: &str) -> Option<&'static str> {
    match encoder {
        "h264_videotoolbox" | "hevc_videotoolbox" | "h264_mf" | "hevc_mf" | "h264_qsv" => {
            Some("nv12")
        }
        "prores_videotoolbox" => Some("p210le"),
        "libopenh264" => Some("yuv420p"),
        _ => None,
    }
}

fn candidates<T: Copy + PartialEq>(
    requested: T,
    automatic: T,
    software: T,
    ladder: &[T],
) -> Vec<T> {
    if requested == software {
        return vec![software];
    }
    let mut list = Vec::new();
    if requested != automatic {
        list.push(requested);
    }
    list.extend_from_slice(ladder);
    if requested != automatic {
        list.dedup_by(|later, earlier| *later == *earlier);
    }
    let mut seen = false;
    list.retain(|candidate| *candidate != requested || !std::mem::replace(&mut seen, true));
    list.push(software);
    list
}

fn cascade<K: Copy + std::fmt::Debug, T>(
    candidates: Vec<K>,
    context: &str,
    mut initialize: impl FnMut(K) -> Result<T, VideoError>,
    mut emit: impl FnMut(VideoEvent),
) -> Result<(K, T), VideoError> {
    let mut attempts = candidates.into_iter().peekable();
    while let Some(kind) = attempts.next() {
        match initialize(kind) {
            Ok(value) => return Ok((kind, value)),
            Err(error) => {
                if let Some(next) = attempts.peek() {
                    emit(VideoEvent::HwAccelFallback {
                        context: context.into(),
                        requested: format!("{kind:?}"),
                        selected: format!("{next:?}"),
                        reason: "media session initialization failed".into(),
                    });
                } else {
                    return Err(error);
                }
            }
        }
    }
    Err(VideoError::EncoderInitFailed {
        reason: "no supported codec backend".into(),
    })
}

pub(crate) fn encoder_names(kind: EncoderPreference, codec: VideoCodec) -> &'static [&'static str] {
    use EncoderPreference::{Amf, AutoHw, Nvenc, Qsv, Software, Vaapi, VideoToolbox};
    use VideoCodec::{Av1, H264, Hevc, ProRes422};
    match (kind, codec) {
        (Nvenc, H264) => &["h264_nvenc"],
        (Nvenc, Hevc) => &["hevc_nvenc"],
        (Nvenc, Av1) => &["av1_nvenc"],
        (Qsv, H264) => &["h264_qsv"],
        (Qsv, Hevc) => &["hevc_qsv"],
        (Qsv, Av1) => &["av1_qsv"],
        (Amf, H264) => &["h264_amf"],
        (Amf, Hevc) => &["hevc_amf"],
        (Amf, Av1) => &["av1_amf"],
        (Vaapi, H264) => &["h264_vaapi"],
        (Vaapi, Hevc) => &["hevc_vaapi"],
        (Vaapi, Av1) => &["av1_vaapi"],
        (VideoToolbox, H264) => &["h264_videotoolbox"],
        (VideoToolbox, Hevc) => &["hevc_videotoolbox"],
        (VideoToolbox, ProRes422) => &["prores_videotoolbox"],
        (Software, H264) => &["libx264", "h264_mf", "libopenh264"],
        (Software, Hevc) => &["libx265", "hevc_mf", "libkvazaar"],
        (Software, Av1) => &["libsvtav1", "libaom-av1"],
        (Software, ProRes422) => &["prores_ks"],
        (AutoHw, _) | (_, ProRes422) | (VideoToolbox, Av1) => &[],
    }
}

#[test]
fn videotoolbox_maps_codecs_and_falls_back() {
    use EncoderPreference::{AutoHw, Software, VideoToolbox};
    use VideoCodec::{Av1, H264, Hevc, ProRes422};
    assert_eq!(
        decoder_name(HwDecoderKind::VideoToolbox),
        Some("videotoolbox")
    );
    assert_eq!(encoder_names(VideoToolbox, H264), ["h264_videotoolbox"]);
    assert_eq!(encoder_names(VideoToolbox, Hevc), ["hevc_videotoolbox"]);
    assert_eq!(
        encoder_names(VideoToolbox, ProRes422),
        ["prores_videotoolbox"]
    );
    assert_eq!(encoder_names(VideoToolbox, Av1), &[] as &[&str]);
    let prores = HwAccelProbe::encoder_candidates(AutoHw, ProRes422);
    if cfg!(target_os = "macos") {
        assert_eq!(prores, [VideoToolbox, Software]);
        assert_eq!(
            HwAccelProbe::encoder_candidates(AutoHw, H264),
            [VideoToolbox, Software]
        );
        assert_eq!(
            HwAccelProbe::encoder_candidates(AutoHw, Av1),
            [VideoToolbox, Software]
        );
        assert_eq!(
            HwAccelProbe::decoder_candidates(HwDecoderKind::Auto),
            [HwDecoderKind::VideoToolbox, HwDecoderKind::Software]
        );
    } else {
        assert_eq!(prores, [Software]);
    }
}
