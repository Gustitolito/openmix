//! Recording-synchronous `WebVTT` and `SubRip` sidecar writer.
#![forbid(unsafe_code)]
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarFormat {
    WebVtt,
    SubRip,
}

impl TryFrom<openmix_core::CaptionSidecarFormat> for SidecarFormat {
    type Error = ();

    fn try_from(value: openmix_core::CaptionSidecarFormat) -> Result<Self, Self::Error> {
        match value {
            openmix_core::CaptionSidecarFormat::WebVtt => Ok(Self::WebVtt),
            openmix_core::CaptionSidecarFormat::SubRip => Ok(Self::SubRip),
            openmix_core::CaptionSidecarFormat::None => Err(()),
        }
    }
}

#[derive(Debug)]
pub struct SidecarWriter {
    file: File,
    format: SidecarFormat,
    next_index: u64,
    last_start_ms: u64,
}

fn timestamp(ms: u64, vtt: bool) -> String {
    let hours = ms / 3_600_000;
    let minutes = (ms / 60_000) % 60;
    let seconds = (ms / 1_000) % 60;
    let millis = ms % 1_000;
    format!(
        "{hours:02}:{minutes:02}:{seconds:02}{}{:03}",
        if vtt { '.' } else { ',' },
        millis
    )
}

impl SidecarWriter {
    /// Opens a new sibling sidecar. `recording_path` is reserved by recording
    /// before this call, so create-new preserves its no-clobber discipline.
    pub fn create(recording_path: &Path, format: SidecarFormat) -> io::Result<(Self, PathBuf)> {
        let path = recording_path.with_extension(match format {
            SidecarFormat::WebVtt => "vtt",
            SidecarFormat::SubRip => "srt",
        });
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        if format == SidecarFormat::WebVtt {
            file.write_all(b"WEBVTT\n\n")?;
            file.flush()?;
        }
        Ok((
            Self {
                file,
                format,
                next_index: 1,
                last_start_ms: 0,
            },
            path,
        ))
    }
    /// Appends and flushes one finalized cue. End time is clamped to guarantee
    /// a legal non-empty interval even when clocks have low resolution.
    pub fn write_cue(&mut self, elapsed_ms: u64, end_ms: u64, text: &str) -> io::Result<()> {
        let start = elapsed_ms.max(self.last_start_ms);
        let end = end_ms.max(start.saturating_add(1));
        let clean: String = text
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .collect();
        let clean = clean
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if clean.is_empty() {
            return Ok(());
        }
        self.last_start_ms = start;
        match self.format {
            SidecarFormat::WebVtt => writeln!(
                self.file,
                "{} --> {}\n{}\n",
                timestamp(start, true),
                timestamp(end, true),
                clean
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            )?,
            SidecarFormat::SubRip => {
                writeln!(
                    self.file,
                    "{}\n{} --> {}\n{}\n",
                    self.next_index,
                    timestamp(start, false),
                    timestamp(end, false),
                    clean
                )?;
                self.next_index += 1;
            }
        }
        self.file.flush()
    }
}

/// One live caption cue whose end timestamp is finalized when the next cue
/// arrives, captions are cleared/disabled, `clear_after_ms` elapses, or the
/// recording segment splits/stops.
#[derive(Debug, Clone)]
struct PendingCue {
    format: SidecarFormat,
    start_ms: u64,
    max_end_ms: u64,
    text: String,
}

/// Writers stay open across enable/disable changes. A split starts a fresh
/// pair of siblings with timestamps relative to the new recording segment.
#[derive(Default)]
pub(crate) struct RecordingSidecars {
    recording: PathBuf,
    origin_ms: u64,
    last_elapsed_ms: u64,
    writers: [Option<SidecarWriter>; 2],
    failed: [bool; 2],
    pending: Option<PendingCue>,
}
impl RecordingSidecars {
    fn sync_path(&mut self, path: &Path, elapsed_ms: u64) -> u64 {
        if self.recording != path {
            let had_prev = !self.recording.as_os_str().is_empty();
            if had_prev {
                let prev_end = elapsed_ms
                    .saturating_sub(self.origin_ms)
                    .max(self.last_elapsed_ms);
                self.flush_pending(prev_end);
            }
            let origin_ms = if had_prev { elapsed_ms } else { 0 };
            *self = Self {
                recording: path.to_owned(),
                origin_ms,
                ..Self::default()
            };
        }
        let seg_elapsed = elapsed_ms.saturating_sub(self.origin_ms);
        self.last_elapsed_ms = seg_elapsed;
        seg_elapsed
    }

    fn writer_for(&mut self, format: SidecarFormat) -> Option<&mut SidecarWriter> {
        let index = usize::from(format == SidecarFormat::SubRip);
        if self.failed[index] || self.recording.as_os_str().is_empty() {
            return None;
        }
        let slot = &mut self.writers[index];
        if slot.is_none() {
            match SidecarWriter::create(&self.recording, format) {
                Ok((writer, _)) => *slot = Some(writer),
                Err(error) => {
                    self.failed[index] = true;
                    tracing::warn!(%error, "Caption sidecar could not be created");
                    return None;
                }
            }
        }
        slot.as_mut()
    }

    fn flush_pending(&mut self, end_ms: u64) {
        let Some(cue) = self.pending.take() else {
            return;
        };
        let end = end_ms
            .min(cue.max_end_ms)
            .max(cue.start_ms.saturating_add(1));
        let index = usize::from(cue.format == SidecarFormat::SubRip);
        if let Some(writer) = self.writer_for(cue.format)
            && let Err(error) = writer.write_cue(cue.start_ms, end, &cue.text)
        {
            self.failed[index] = true;
            self.writers[index] = None;
            tracing::warn!(%error, "Caption sidecar write failed");
        }
    }

    /// Updates segment clock/writer state and closes any open cue when captions
    /// are cleared, disabled, switched format, or past `clear_after_ms`.
    pub(crate) fn on_tick(
        &mut self,
        path: &Path,
        elapsed_ms: u64,
        format: openmix_core::CaptionSidecarFormat,
        active: bool,
    ) -> u64 {
        let seg_elapsed = self.sync_path(path, elapsed_ms);
        let target_format = SidecarFormat::try_from(format).ok();
        if let Some(fmt) = target_format {
            let _ = self.writer_for(fmt);
        }
        let should_flush = self.pending.as_ref().is_some_and(|cue| {
            !active || target_format != Some(cue.format) || seg_elapsed >= cue.max_end_ms
        });
        if should_flush {
            self.flush_pending(seg_elapsed);
        }
        seg_elapsed
    }

    /// Queues a newly published caption cue, closing any preceding open cue at
    /// `start_ms` so sibling cues never overlap or outlive the recording.
    pub(crate) fn push_cue(
        &mut self,
        path: &Path,
        elapsed_ms: u64,
        format: openmix_core::CaptionSidecarFormat,
        start_ms: u64,
        max_end_ms: u64,
        text: String,
    ) {
        let _ = self.sync_path(path, elapsed_ms);
        let Ok(fmt) = SidecarFormat::try_from(format) else {
            self.flush_pending(self.last_elapsed_ms);
            return;
        };
        if self.writer_for(fmt).is_none() {
            return;
        }
        self.flush_pending(start_ms);
        self.pending = Some(PendingCue {
            format: fmt,
            start_ms,
            max_end_ms: max_end_ms.max(start_ms.saturating_add(1)),
            text,
        });
    }

    /// Flushes any still-open cue clamped to the recording's final elapsed time.
    pub(crate) fn finish(&mut self) {
        let end = self.last_elapsed_ms;
        self.flush_pending(end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cue_blocks_escape_only_vtt() {
        let dir = tempfile::tempdir().unwrap();
        for (format, expected) in [
            (SidecarFormat::SubRip, "Q&A <live>"),
            (SidecarFormat::WebVtt, "Q&amp;A &lt;live&gt;"),
        ] {
            let (mut writer, path) =
                SidecarWriter::create(&dir.path().join("show.mov"), format).unwrap();
            writer
                .write_cue(0, 10, "\nQ&A <live>\r\n\n  \nnext\n")
                .unwrap();
            writer.write_cue(10, 20, "\n \n").unwrap();
            assert!(
                std::fs::read_to_string(path)
                    .unwrap()
                    .ends_with(&format!("\n{expected}\nnext\n\n"))
            );
        }
    }
    #[test]
    fn recording_split_restarts_clock_and_preserves_previous_file() {
        use openmix_core::CaptionSidecarFormat::WebVtt;
        let dir = tempfile::tempdir().unwrap();
        let mut sidecars = RecordingSidecars::default();
        let first = dir.path().join("first.mkv");
        let next = dir.path().join("second.mkv");
        let elapsed = sidecars.on_tick(&first, 2250, WebVtt, true);
        sidecars.push_cue(&first, 2250, WebVtt, elapsed, 2600, "first".into());
        assert_eq!(sidecars.on_tick(&next, 3000, WebVtt, true), 0);
        let elapsed = sidecars.on_tick(&next, 3250, WebVtt, true);
        sidecars.push_cue(&next, 3250, WebVtt, elapsed, 600, "second".into());
        sidecars.finish();
        assert!(
            std::fs::read_to_string(first.with_extension("vtt"))
                .unwrap()
                .contains("00:00:02.250 --> 00:00:02.600")
        );
        assert!(
            std::fs::read_to_string(next.with_extension("vtt"))
                .unwrap()
                .contains("00:00:00.250 --> 00:00:00.251")
        );
    }

    #[test]
    fn clear_and_stop_clamp_pending_vtt_cue_end_timestamp() {
        use openmix_core::CaptionSidecarFormat::WebVtt;
        let dir = tempfile::tempdir().unwrap();
        let rec = dir.path().join("show.mkv");
        let mut sidecars = RecordingSidecars::default();
        let t1 = sidecars.on_tick(&rec, 33_050, WebVtt, true);
        sidecars.push_cue(&rec, 33_050, WebVtt, t1, t1 + 6_000, "PRIMEIRA".into());
        // Second cue closes first cue at 34.833 instead of overlapping until 39.050.
        let t2 = sidecars.on_tick(&rec, 34_833, WebVtt, true);
        sidecars.push_cue(&rec, 34_833, WebVtt, t2, t2 + 6_000, "SEGUNDA".into());
        // Operator clears captions at 37.000; end must clamp to 37.000 (< 40.833).
        sidecars.on_tick(&rec, 37_000, WebVtt, false);
        // Third cue active when recording stops at 39.254; finish() must clamp to 39.254.
        let t3 = sidecars.on_tick(&rec, 38_000, WebVtt, true);
        sidecars.push_cue(&rec, 38_000, WebVtt, t3, t3 + 6_000, "TERCEIRA".into());
        sidecars.on_tick(&rec, 39_254, WebVtt, true);
        sidecars.finish();
        let text = std::fs::read_to_string(rec.with_extension("vtt")).unwrap();
        assert!(
            text.contains("00:00:33.050 --> 00:00:34.833\nPRIMEIRA"),
            "{text}"
        );
        assert!(
            text.contains("00:00:34.833 --> 00:00:37.000\nSEGUNDA"),
            "{text}"
        );
        assert!(
            text.contains("00:00:38.000 --> 00:00:39.254\nTERCEIRA"),
            "{text}"
        );
    }

    #[test]
    fn vtt_header_and_clock_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let rec = dir.path().join("show.mkv");
        let (mut w, p) = SidecarWriter::create(&rec, SidecarFormat::WebVtt).unwrap();
        w.write_cue(1_234, 2_345, "Olá").unwrap();
        let got = std::fs::read_to_string(p).unwrap();
        assert!(got.contains("WEBVTT\n\n00:00:01.234 --> 00:00:02.345\nOlá"));
    }

    #[test]
    fn srt_numbers_cues_and_keeps_time_monotonic() {
        let dir = tempfile::tempdir().unwrap();
        let rec = dir.path().join("show.mov");
        let (mut writer, path) = SidecarWriter::create(&rec, SidecarFormat::SubRip).unwrap();
        writer.write_cue(2_000, 2_001, "first").unwrap();
        // A clock adjustment must not generate an invalid backwards cue.
        writer.write_cue(1_000, 1_000, "second").unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("1\n00:00:02,000 --> 00:00:02,001\nfirst"));
        assert!(text.contains("2\n00:00:02,000 --> 00:00:02,001\nsecond"));
    }

    #[test]
    fn create_new_never_clobbers_an_existing_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let rec = dir.path().join("show.mkv");
        let (_writer, path) = SidecarWriter::create(&rec, SidecarFormat::WebVtt).unwrap();
        std::fs::write(&path, "operator content").unwrap();
        assert!(SidecarWriter::create(&rec, SidecarFormat::WebVtt).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "operator content");
    }
}
