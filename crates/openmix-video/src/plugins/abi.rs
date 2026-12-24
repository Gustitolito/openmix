//! C99 ABI v1. See docs/plugin-sdk/openmix_plugin_v1.h.
#![forbid(unsafe_code)]
use std::ffi::{c_char, c_void};
pub const OPENMIX_PLUGIN_ABI_VERSION: u32 = 1;
pub const CAP_NETWORK_SOURCE: u32 = 1;
pub const CAP_NETWORK_SINK: u32 = 2;
pub const CAP_HARDWARE_SDI_SOURCE: u32 = 4;
pub const CAP_HARDWARE_SDI_SINK: u32 = 8;
pub const CAP_TALLY: u32 = 16;
pub const PROTOCOL_NDI: u32 = 1;
pub const PROTOCOL_WEBRTC: u32 = 2;
pub const PROTOCOL_SDI: u32 = 3;
pub const PROTOCOL_OMT: u32 = 4;
pub const PROTOCOL_CUSTOM: u32 = 100;
pub const PIXEL_RGBA8: u32 = 1;
pub const PIXEL_BGRA8: u32 = 2;
pub const PIXEL_NV12: u32 = 3;
pub const PIXEL_YUV420P: u32 = 4;
pub const PIXEL_UYVY: u32 = 5;
pub const PIXEL_YUY2: u32 = 6;
pub const PIXEL_P010LE: u32 = 7;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenMixPluginInfo {
    pub id: *const c_char,
    pub display_name: *const c_char,
    pub version: *const c_char,
    pub vendor: *const c_char,
    pub license: *const c_char,
    pub capabilities: u32,
    pub protocol: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenMixVideoFrameC {
    pub data: *const u8,
    pub len: usize,
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32,
    pub pts_ns: u64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenMixAudioFrameC {
    pub samples: *const f32,
    pub sample_count: usize,
    pub sample_rate: u32,
    pub channels: u32,
    pub start_sample_offset: u64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenMixSinkConfigC {
    pub target: *const c_char,
    pub pixel_format: u32,
}
pub type DiscoveryCallback = unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void);
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenMixPluginVTable {
    pub abi_version: u32,
    pub struct_size: u32,
    pub get_info: Option<unsafe extern "C" fn() -> OpenMixPluginInfo>,
    pub init: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub shutdown: Option<unsafe extern "C" fn(*mut c_void)>,
    pub discover_sources:
        Option<unsafe extern "C" fn(*mut c_void, DiscoveryCallback, *mut c_void) -> i32>,
    pub open_source: Option<unsafe extern "C" fn(*mut c_void, *const c_char, u32) -> *mut c_void>,
    pub poll_source_video:
        Option<unsafe extern "C" fn(*mut c_void, *mut OpenMixVideoFrameC) -> i32>,
    pub poll_source_audio:
        Option<unsafe extern "C" fn(*mut c_void, *mut OpenMixAudioFrameC) -> i32>,
    pub set_source_tally: Option<unsafe extern "C" fn(*mut c_void, u8, u8) -> i32>,
    pub close_source: Option<unsafe extern "C" fn(*mut c_void)>,
    pub open_sink:
        Option<unsafe extern "C" fn(*mut c_void, *const OpenMixSinkConfigC) -> *mut c_void>,
    pub push_sink_video:
        Option<unsafe extern "C" fn(*mut c_void, *const OpenMixVideoFrameC) -> i32>,
    pub push_sink_audio:
        Option<unsafe extern "C" fn(*mut c_void, *const OpenMixAudioFrameC) -> i32>,
    pub close_sink: Option<unsafe extern "C" fn(*mut c_void)>,
}
