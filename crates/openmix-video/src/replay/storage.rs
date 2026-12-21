//! A time-ordered index per lane. Video and PCM share an index entry, so
//! eviction cannot leave orphan samples. Readers hold a segment lease during I/O.
use super::codec::{Format, ReplayFrameCodec};
use openmix_core::{ReplayConfig, ReplayEvent, ReplayRuntimeStatus, ReplayStorageMode};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug)]
struct Segment(PathBuf);
impl Drop for Segment {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
#[derive(Debug, Clone)]
enum Payload {
    Ram(Arc<[u8]>),
    Disk {
        segment: Arc<Segment>,
        offset: u64,
        len: u32,
    },
}
impl Payload {
    fn read(&self) -> io::Result<Arc<[u8]>> {
        match self {
            Self::Ram(bytes) => Ok(bytes.clone()),
            Self::Disk {
                segment,
                offset,
                len,
            } => {
                let mut file = File::open(&segment.0)?;
                file.seek(SeekFrom::Start(*offset))?;
                let mut bytes = vec![0; *len as usize];
                file.read_exact(&mut bytes)?;
                Ok(bytes.into())
            }
        }
    }
}
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub ms: u64,
    pub format: Format,
    video: Payload,
    audio: Payload,
    bytes: u64,
}
impl Entry {
    pub fn decode(&self) -> io::Result<Vec<u8>> {
        self.format.decode(&self.video.read()?)
    }
    pub fn read_video<'a>(&'a self, scratch: &'a mut Vec<u8>) -> io::Result<&'a [u8]> {
        match &self.video {
            Payload::Ram(bytes) => Ok(bytes),
            Payload::Disk {
                segment,
                offset,
                len,
            } => {
                let mut file = File::open(&segment.0)?;
                file.seek(SeekFrom::Start(*offset))?;
                scratch.resize(*len as usize, 0);
                file.read_exact(scratch)?;
                Ok(scratch)
            }
        }
    }

    pub fn pcm(&self) -> io::Result<Vec<f32>> {
        Ok(self
            .audio
            .read()?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect())
    }
}
#[derive(Debug)]
struct Writer {
    file: File,
    segment: Arc<Segment>,
    start: u64,
    format: Format,
    offset: u64,
}
impl Writer {
    fn record(&mut self, kind: u8, ms: u64, bytes: &[u8]) -> io::Result<Payload> {
        let len = u32::try_from(bytes.len()).map_err(io::Error::other)?;
        self.file.write_all(&[kind])?;
        self.file.write_all(&ms.to_le_bytes())?;
        self.file.write_all(&len.to_le_bytes())?;
        self.file.write_all(bytes)?;
        let offset = self.offset + 13;
        self.offset = offset + u64::from(len);
        Ok(Payload::Disk {
            segment: self.segment.clone(),
            offset,
            len,
        })
    }
}
#[derive(Debug, Default)]
struct DiskLaneStore {
    writer: Option<Writer>,
    seq: u64,
}
fn lane_directory(config: &ReplayConfig, camera: usize) -> &Path {
    Path::new(
        config
            .storage_directory_for_camera(u8::try_from(camera + 1).expect("replay lane"))
            .trim(),
    )
}

impl DiskLaneStore {
    fn open(
        &mut self,
        camera: usize,
        ms: u64,
        format: Format,
        cfg: &ReplayConfig,
    ) -> io::Result<u64> {
        let dir = lane_directory(cfg, camera);
        if !dir.is_dir() {
            return Err(io::Error::other("invalid replay storage directory"));
        }
        if !ReplayConfig::is_safe_resolved_storage_directory(&dir.canonicalize()?) {
            return Err(io::Error::other("invalid replay storage directory"));
        }
        let free = fs2::available_space(dir)?;
        let floor = u64::from(cfg.min_free_disk_mb) << 20;
        if free <= floor {
            return Err(io::Error::other("insufficient replay disk space"));
        }
        let (file, path) = loop {
            let path = dir.join(format!("replay_cam{camera}_seg_{:06}.omxr", self.seq));
            self.seq += 1;
            match File::create_new(&path) {
                Ok(file) => break (file, path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        };
        let codec = match format.codec {
            ReplayFrameCodec::Jpeg { .. } => 1,
            #[cfg(test)]
            ReplayFrameCodec::RawRgba => 0,
        };
        let mut writer = Writer {
            file,
            segment: Arc::new(Segment(path)),
            start: ms,
            format,
            offset: 16,
        };
        let file = &mut writer.file;
        file.write_all(b"OMXR0001")?;
        file.write_all(&[u8::try_from(camera).map_err(io::Error::other)?, codec])?;
        for value in [format.width, format.height, 0] {
            file.write_all(
                &u16::try_from(value)
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
        }
        self.writer = Some(writer);
        Ok(free - floor)
    }
}
#[derive(Debug, Default)]
pub(super) struct Lane {
    index: VecDeque<Entry>,
    disk: DiskLaneStore,
}
impl Lane {
    pub fn around(&self, ms: u64) -> Option<(Entry, Option<Entry>)> {
        let i = self.index.partition_point(|e| e.ms <= ms).saturating_sub(1);
        Some((self.index.get(i)?.clone(), self.index.get(i + 1).cloned()))
    }
    pub fn quad_around(&self, ms: u64) -> Option<(Entry, Option<Entry>)> {
        self.index.front().filter(|entry| entry.ms <= ms)?;
        self.around(ms)
    }

    pub fn step(&self, ms: u64, delta: i32) -> u64 {
        let i = if delta < 0 {
            self.index.partition_point(|e| e.ms < ms)
        } else {
            self.index.partition_point(|e| e.ms <= ms).saturating_sub(1)
        };
        self.index
            .get(
                i.saturating_add_signed(delta as isize)
                    .min(self.index.len().saturating_sub(1)),
            )
            .map_or(ms, |e| e.ms)
    }
    pub fn audio(&self, start: u64, end: u64) -> Vec<Entry> {
        let first = self
            .index
            .partition_point(|e| e.ms <= start)
            .saturating_sub(1);
        self.index
            .iter()
            .skip(first)
            .take_while(|e| e.ms <= end)
            .cloned()
            .collect()
    }
    fn candidate(
        &self,
        pins: &[ReplayEvent],
        cutoff: u64,
        pressure: bool,
    ) -> Option<(usize, usize)> {
        let mut i = 0;
        while let Some(entry) = self.index.get(i) {
            let disk = matches!(entry.video, Payload::Disk { .. });
            if entry.ms >= cutoff && !pressure {
                break;
            }
            let next = if let Payload::Disk { segment, .. } = &entry.video {
                if self
                    .disk
                    .writer
                    .as_ref()
                    .is_some_and(|w| Arc::ptr_eq(&w.segment, segment))
                {
                    break;
                }
                let mut end = i + 1;
                while self.index.get(end).is_some_and(
                    |e| matches!(&e.video,Payload::Disk{segment:s,..} if Arc::ptr_eq(s,segment)),
                ) {
                    end += 1;
                }
                end
            } else {
                i + 1
            };
            let last = self.index[next - 1].ms;
            if disk && last >= cutoff {
                i = next;
                continue;
            }
            if let Some(pin) = pins
                .iter()
                .find(|p| p.mark_in_ms <= last && p.mark_out_ms >= entry.ms)
            {
                i = next.max(self.index.partition_point(|e| e.ms <= pin.mark_out_ms));
                if disk {
                    i = next;
                }
            } else {
                return Some((i, next));
            }
        }
        None
    }
}
#[derive(Debug, Default)]
pub(super) struct Store {
    pub lanes: [Lane; 4],
    pub status: ReplayRuntimeStatus,
    pub export_pin: Option<ReplayEvent>,
    ram_bytes: u64,
}
impl Store {
    pub fn insert(
        &mut self,
        camera: usize,
        ms: u64,
        format: Format,
        video: Vec<u8>,
        pcm: &[f32],
        state: &openmix_core::ReplayState,
    ) -> io::Result<()> {
        let cfg = &state.config;
        let lane = &mut self.lanes[camera];
        let audio: Vec<_> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut bytes = (video.len() + audio.len()) as u64;
        let (video, audio) = match cfg.storage_mode {
            ReplayStorageMode::Ram => {
                lane.disk.writer = None;
                self.ram_bytes += bytes;
                (Payload::Ram(video.into()), Payload::Ram(audio.into()))
            }
            ReplayStorageMode::Disk => {
                let disk = &mut lane.disk;
                if disk.writer.as_ref().is_none_or(|w| {
                    ms.saturating_sub(w.start) >= 5000
                        || w.format != format
                        || w.segment.0.parent() != Some(lane_directory(cfg, camera))
                }) {
                    self.status.storage_limit_bytes = self
                        .status
                        .storage_used_bytes
                        .saturating_add(disk.open(camera, ms, format, cfg)?);
                    bytes += 16;
                }
                let w = disk.writer.as_mut().expect("opened replay segment");
                bytes += 26;
                (w.record(1, ms, &video)?, w.record(2, ms, &audio)?)
            }
        };
        lane.index.push_back(Entry {
            ms,
            format,
            video,
            audio,
            bytes,
        });
        let previous_end = self.status.buffer_end_ms;
        self.status.storage_used_bytes += bytes;
        self.status.buffer_end_ms = self.status.buffer_end_ms.max(ms);
        let limit = if cfg.storage_mode == ReplayStorageMode::Ram {
            u64::from(cfg.max_memory_mb) << 20
        } else {
            0
        };
        let mut pins = state.events.as_slice();
        let mut extended;
        if let Some(pin) = &self.export_pin {
            extended = pins.to_vec();
            extended.push(pin.clone());
            pins = &extended;
        }
        let window = u64::from(cfg.buffer_seconds) * 1000;
        self.prune(pins, window, limit);
        // When every older frame is pinned, reject new arrivals rather than
        // silently growing the store or destroying a saved highlight.
        if limit != 0 && self.ram_bytes > limit {
            if self.lanes[camera].index.back().is_some_and(|e| e.ms == ms) {
                self.lanes[camera].index.pop_back();
                self.ram_bytes -= bytes;
                self.status.storage_used_bytes -= bytes;
            }
            self.status.buffer_end_ms = previous_end;
            self.refresh_bounds(window);
            return Err(io::Error::other(
                "replay memory budget exhausted by pinned events",
            ));
        }
        if self.lanes[camera].index.back().is_some_and(|e| e.ms == ms) {
            self.status.captured_frames[camera] += 1;
        } else {
            self.status.dropped_frames[camera] += 1;
            self.status.buffer_end_ms = previous_end;
            self.refresh_bounds(window);
        }
        Ok(())
    }
    pub fn prune(&mut self, pins: &[ReplayEvent], window: u64, limit: u64) {
        let s = &mut self.status;
        if limit != 0 {
            s.storage_limit_bytes = limit;
        }
        let cutoff = s.buffer_end_ms.saturating_sub(window);
        for lane in &mut self.lanes {
            if lane.index.back().is_some_and(|entry| entry.ms < cutoff) {
                lane.disk.writer = None;
            }
        }
        loop {
            let pressure = limit != 0 && self.ram_bytes > limit;
            let Some((camera, (start, end))) = self
                .lanes
                .iter()
                .enumerate()
                .filter_map(|(i, l)| Some((i, l.candidate(pins, cutoff, pressure)?)))
                .min_by_key(|(i, (start, _))| self.lanes[*i].index[*start].ms)
            else {
                break;
            };
            for entry in self.lanes[camera].index.drain(start..end) {
                s.storage_used_bytes -= entry.bytes;
                if matches!(entry.video, Payload::Ram(_)) {
                    self.ram_bytes -= entry.bytes;
                }
            }
        }
        self.refresh_bounds(window);
    }
    fn refresh_bounds(&mut self, window: u64) {
        let s = &mut self.status;
        let cutoff = s.buffer_end_ms.saturating_sub(window);
        s.rolling_start_ms = self
            .lanes
            .iter()
            .filter_map(|lane| {
                let first = lane.index.partition_point(|entry| entry.ms < cutoff);
                lane.index.get(first).map(|entry| entry.ms)
            })
            .min()
            .unwrap_or(s.buffer_end_ms);
        s.buffer_start_ms = self
            .lanes
            .iter()
            .filter_map(|l| l.index.front().map(|e| e.ms))
            .min()
            .unwrap_or(s.buffer_end_ms);
    }
}
