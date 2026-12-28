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

/// Writers stay open across enable/disable changes. A split starts a fresh
/// pair of siblings with timestamps relative to the new recording segment.
#[derive(Default)]
pub(crate) struct RecordingSidecars {
    recording: PathBuf,
    origin_ms: u64,
    writers: [Option<SidecarWriter>; 2],
    failed: [bool; 2],
}
impl RecordingSidecars {
    pub(crate) fn select(
        &mut self,
        path: &Path,
        elapsed_ms: u64,
        format: openmix_core::CaptionSidecarFormat,
    ) -> Option<(&mut SidecarWriter, u64)> {
        if self.recording != path {
            let origin_ms = if self.recording.as_os_str().is_empty() {
                0
            } else {
                elapsed_ms
            };
            *self = Self {
                recording: path.to_owned(),
                origin_ms,
                ..Self::default()
            };
        }
        let format = SidecarFormat::try_from(format).ok()?;
        let index = usize::from(format == SidecarFormat::SubRip);
        if self.failed[index] {
            return None;
        }
        let slot = &mut self.writers[index];
        if slot.is_none() {
            match SidecarWriter::create(path, format) {
                Ok((writer, _)) => *slot = Some(writer),
                Err(error) => {
                    self.failed[index] = true;
                    tracing::warn!(%error, "Caption sidecar could not be created");
                    return None;
                }
            }
        }
        Some((slot.as_mut()?, elapsed_ms.saturating_sub(self.origin_ms)))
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
        let (writer, elapsed) = sidecars.select(&first, 2250, WebVtt).unwrap();
        writer.write_cue(elapsed, 2600, "first").unwrap();
        assert_eq!(sidecars.select(&next, 3000, WebVtt).unwrap().1, 0);
        let (writer, elapsed) = sidecars.select(&next, 3250, WebVtt).unwrap();
        writer.write_cue(elapsed, 600, "second").unwrap();
        assert!(
            std::fs::read_to_string(first.with_extension("vtt"))
                .unwrap()
                .contains("00:00:02.250")
        );
        assert!(
            std::fs::read_to_string(next.with_extension("vtt"))
                .unwrap()
                .contains("00:00:00.250")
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
