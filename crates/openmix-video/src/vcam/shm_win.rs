#![warn(clippy::undocumented_unsafe_blocks)]
use crate::vcam::shm::WORDS;
use std::sync::atomic::AtomicU64;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Memory::{
                CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
                PAGE_READWRITE, UnmapViewOfFile,
            },
            Threading::{CreateEventW, SetEvent},
        },
    },
    core::{HSTRING, Result},
};
#[derive(Debug)]
struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: This wrapper uniquely owns the successfully created handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
#[derive(Debug)]
pub(crate) struct Mapping {
    _file: Owned,
    event: Owned,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}
// SAFETY: Views and kernel handles are process-wide and the mapped data is accessed atomically.
unsafe impl Send for Mapping {}
impl Mapping {
    pub(crate) fn open(name: &str) -> std::result::Result<Self, String> {
        Self::create(name).map_err(|e| e.to_string())
    }
    fn create(name: &str) -> Result<Self> {
        let size = WORDS * 8;
        let video = HSTRING::from(format!(r"Local\OpenMixVirtualCam_Video_v1{name}"));
        let signal = HSTRING::from(format!(r"Local\OpenMixVirtualCam_Event_v1{name}"));
        // SAFETY: Named paging-file mapping with fixed length, default security and live UTF-16 names.
        unsafe {
            let file = Owned(CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                u32::try_from(size).unwrap(),
                &video,
            )?);
            let event = Owned(CreateEventW(None, false, false, &signal)?);
            let view = MapViewOfFile(file.0, FILE_MAP_ALL_ACCESS, 0, 0, size);
            if view.Value.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            Ok(Self {
                _file: file,
                event,
                view,
            })
        }
    }
    pub(crate) fn words(&self) -> &[AtomicU64] {
        // SAFETY: Page-aligned, initialized mapping covers WORDS and remains mapped for this borrow.
        unsafe { std::slice::from_raw_parts(self.view.Value.cast(), WORDS) }
    }
    pub(crate) fn signal(&self) {
        // SAFETY: The event remains owned until drop.
        unsafe {
            let _ = SetEvent(self.event.0);
        }
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: Last borrow has ended and this view is unmapped exactly once.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
        }
    }
}
