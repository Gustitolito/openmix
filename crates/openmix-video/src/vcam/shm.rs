//! Wire v1: aligned little-endian atomic 64-bit words. Header and two slots.
//! A sequence selects the published slot. Atomic payload access also protects a
//! slow reader overtaken twice by the writer (discarded on sequence mismatch).
#![forbid(unsafe_code)]
use super::convert::CameraFormat;
#[cfg(windows)]
use crate::shm_win::Mapping;
#[cfg(not(windows))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{
    Ordering::{AcqRel, Acquire, Relaxed, Release},
    fence,
};
pub const OPENMIX_VCAM_MAGIC: [u8; 8] = *b"OMXVCAM1";
pub const VERSION: u64 = 1;
const MAGIC: usize = 0;
const VER: usize = 1;
const SEQ: usize = 2;
const PID: usize = 3;
const HEARTBEAT: usize = 4;
// A newly opened writer must not advertise its predecessor's last frame.
const PUBLISHED: usize = 5;
const HEADER: usize = 8;
const SLOT: usize = 4 + 3840 * 2160 * 4 / 8;
pub(crate) const WORDS: usize = HEADER + 2 * SLOT;
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
#[cfg(not(windows))]
#[derive(Debug)]
struct Mapping(std::sync::Arc<[AtomicU64]>);
#[cfg(not(windows))]
impl Mapping {
    fn open(name: &str) -> Result<Self, String> {
        use std::{
            collections::HashMap,
            sync::{Arc, OnceLock, Weak},
        };
        static MAPS: OnceLock<parking_lot::Mutex<HashMap<String, Weak<[AtomicU64]>>>> =
            OnceLock::new();
        if name.contains('\0') {
            return Err("invalid mapping name".into());
        }
        let mut maps = MAPS.get_or_init(Default::default).lock();
        maps.retain(|_, v| v.strong_count() != 0);
        if let Some(m) = maps.get(name).and_then(Weak::upgrade) {
            return Ok(Self(m));
        }
        let mem: Arc<[AtomicU64]> = (0..WORDS).map(|_| AtomicU64::new(0)).collect();
        maps.insert(name.into(), Arc::downgrade(&mem));
        Ok(Self(mem))
    }
    fn words(&self) -> &[AtomicU64] {
        &self.0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraFrameInfo {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub pixel_format: CameraFormat,
}
#[derive(Debug)]
pub struct VirtualCameraShmWriter(Mapping);
#[derive(Debug)]
pub struct VirtualCameraShmReader(Mapping);
impl VirtualCameraShmWriter {
    pub fn new() -> Result<Self, String> {
        Self::named("")
    }
    pub fn named(name: &str) -> Result<Self, String> {
        let map = Mapping::open(name)?;
        let m = map.words();
        let pid = m[PID].load(Acquire);
        if pid != 0
            && (pid == u64::from(std::process::id())
                || now().saturating_sub(m[HEARTBEAT].load(Acquire)) < 3000)
        {
            return Err("virtual camera busy".into());
        }
        m[HEARTBEAT].store(now(), Release);
        m[PID]
            .compare_exchange(pid, u64::from(std::process::id()), AcqRel, Acquire)
            .map_err(|_| "virtual camera busy")?;
        m[PUBLISHED].store(0, Release);
        m[VER].store(VERSION, Relaxed);
        m[MAGIC].store(u64::from_le_bytes(OPENMIX_VCAM_MAGIC), Release);
        Ok(Self(map))
    }
    pub fn write(&mut self, info: CameraFrameInfo, data: &[u8]) -> Result<u64, String> {
        if info.pixel_format.size(info.width, info.height) != Some(data.len())
            || info.fps_num == 0
            || info.fps_den == 0
        {
            return Err("invalid camera frame".into());
        }
        let m = self.0.words();
        if m[PID].load(Acquire) != u64::from(std::process::id()) {
            return Err("camera ownership lost".into());
        }
        let seq = m[SEQ].load(Acquire).wrapping_add(1);
        let slot = &m[HEADER + (usize::from(seq & 1 != 0)) * SLOT..];
        fence(Release);
        slot[0].store(pair(info.width, info.height), Relaxed);
        slot[1].store(pair(info.fps_num, info.fps_den), Relaxed);
        slot[2].store(info.pixel_format as u64, Relaxed);
        let (words, tail) = data.as_chunks::<8>();
        for (word, bytes) in slot[4..].iter().zip(words) {
            word.store(u64::from_le_bytes(*bytes), Relaxed);
        }
        if !tail.is_empty() {
            let mut bytes = [0; 8];
            bytes[..tail.len()].copy_from_slice(tail);
            slot[4 + words.len()].store(u64::from_le_bytes(bytes), Relaxed);
        }
        m[HEARTBEAT].store(now(), Release);
        m[SEQ].store(seq, Release);
        m[PUBLISHED].store(seq, Release);
        #[cfg(windows)]
        self.0.signal();
        Ok(seq)
    }
}
fn pair(a: u32, b: u32) -> u64 {
    u64::from(a) | (u64::from(b) << 32)
}
impl Drop for VirtualCameraShmWriter {
    fn drop(&mut self) {
        let _ =
            self.0.words()[PID].compare_exchange(u64::from(std::process::id()), 0, AcqRel, Acquire);
        #[cfg(windows)]
        self.0.signal();
    }
}
impl VirtualCameraShmReader {
    pub fn new() -> Result<Self, String> {
        Self::named("")
    }
    pub fn named(name: &str) -> Result<Self, String> {
        Mapping::open(name).map(Self)
    }
    pub fn read_latest(&self, dst: &mut Vec<u8>) -> Option<(u64, CameraFrameInfo)> {
        let m = self.0.words();
        let seq = m[SEQ].load(Acquire);
        if seq == 0
            || m[PUBLISHED].load(Acquire) != seq
            || m[MAGIC].load(Acquire) != u64::from_le_bytes(OPENMIX_VCAM_MAGIC)
            || m[VER].load(Relaxed) != VERSION
            || m[PID].load(Acquire) == 0
            || now().saturating_sub(m[HEARTBEAT].load(Acquire)) > 2000
        {
            return None;
        }
        let slot = &m[HEADER + (usize::from(seq & 1 != 0)) * SLOT..];
        let split = |i: usize| {
            let v = slot[i].load(Relaxed);
            (
                u32::try_from(v & 0xffff_ffff).unwrap(),
                u32::try_from(v >> 32).unwrap(),
            )
        };
        let (width, height) = split(0);
        let (fps_num, fps_den) = split(1);
        let pixel_format = match slot[2].load(Relaxed) {
            1 => CameraFormat::Bgra8,
            2 => CameraFormat::Nv12,
            3 => CameraFormat::Yuy2,
            4 => CameraFormat::Rgb24,
            _ => return None,
        };
        dst.resize(pixel_format.size(width, height)?, 0);
        let (words, tail) = dst.as_chunks_mut::<8>();
        for (word, bytes) in slot[4..].iter().zip(words.iter_mut()) {
            *bytes = word.load(Relaxed).to_le_bytes();
        }
        if !tail.is_empty() {
            tail.copy_from_slice(&slot[4 + words.len()].load(Relaxed).to_le_bytes()[..tail.len()]);
        }
        fence(Acquire);
        (seq == m[SEQ].load(Acquire)).then_some((
            seq,
            CameraFrameInfo {
                width,
                height,
                fps_num,
                fps_den,
                pixel_format,
            },
        ))
    }
}
#[test]
fn roundtrip() {
    let name = uuid::Uuid::new_v4().to_string();
    let mut w = VirtualCameraShmWriter::named(&name).unwrap();
    let r = VirtualCameraShmReader::named(&name).unwrap();
    let info = CameraFrameInfo {
        width: 2,
        height: 2,
        fps_num: 30,
        fps_den: 1,
        pixel_format: CameraFormat::Nv12,
    };
    let mut data = vec![];
    for i in 1..4 {
        assert_eq!(w.write(info, &[i; 6]).unwrap(), u64::from(i));
        assert_eq!(r.read_latest(&mut data), Some((u64::from(i), info)));
        assert_eq!(data, [i; 6]);
    }
    drop(w);
    assert!(r.read_latest(&mut data).is_none());
    let mut next = VirtualCameraShmWriter::named(&name).unwrap();
    assert!(r.read_latest(&mut data).is_none());
    assert_eq!(next.write(info, &[7; 6]).unwrap(), 4);
}
