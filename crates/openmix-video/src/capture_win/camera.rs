use std::{
    collections::BTreeSet, io::Read, process::Stdio, sync::atomic::AtomicBool, time::Duration,
};

use openmix_core::FrameRate;
use parking_lot::Mutex;
use windows::{
    Win32::{
        Foundation::E_POINTER,
        Media::MediaFoundation::{
            IMFActivate, IMFAttributes, IMFMediaSource, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
            MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_FRAME_RATE,
            MF_MT_FRAME_SIZE, MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
            MFCreateAttributes, MFCreateDeviceSource, MFCreateSourceReaderFromMediaSource,
            MFEnumDeviceSources, MFSTARTUP_LITE, MFShutdown, MFStartup, MFVideoFormat_ARGB32,
            MFVideoFormat_H264, MFVideoFormat_MJPG, MFVideoFormat_NV12, MFVideoFormat_RGB32,
            MFVideoFormat_UYVY, MFVideoFormat_YUY2,
        },
        System::Com::CoTaskMemFree,
    },
    core::{Error, GUID, HSTRING, PWSTR},
};

use super::Apartment;
use crate::{
    CaptureDeviceDescriptor, CaptureFormatDescriptor, FfmpegCliBackend, capture::CameraModeList,
};

const SYMBOLIC_LINK: GUID = MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK;
static ACTIVE_MODE_PROBES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

struct ModeProbe(String);

impl ModeProbe {
    fn begin(device_id: &str) -> Option<Self> {
        let key = device_id.to_ascii_lowercase();
        ACTIVE_MODE_PROBES
            .lock()
            .insert(key.clone())
            .then(|| Self(key))
    }
}

impl Drop for ModeProbe {
    fn drop(&mut self) {
        ACTIVE_MODE_PROBES.lock().remove(&self.0);
    }
}

struct MediaFoundation {
    _apartment: Apartment,
}

impl MediaFoundation {
    fn start() -> windows::core::Result<Self> {
        let apartment = Apartment::mta()?;
        // SAFETY: The calling thread has entered COM, and Drop pairs every successful startup.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE)? };
        Ok(Self {
            _apartment: apartment,
        })
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: Media Foundation was started on this thread and no media objects remain live.
        let _ = unsafe { MFShutdown() };
    }
}

struct Activations {
    entries: *mut Option<IMFActivate>,
    count: u32,
}

impl Activations {
    fn enumerate() -> windows::core::Result<Self> {
        let attrs = video_attributes()?;
        let mut entries = std::ptr::null_mut();
        let mut count = 0;
        // SAFETY: Both outputs are valid. On success MF transfers each interface and the array.
        unsafe { MFEnumDeviceSources(&attrs, &raw mut entries, &raw mut count)? };
        Ok(Self { entries, count })
    }

    fn entries(&mut self) -> &mut [Option<IMFActivate>] {
        if self.count == 0 {
            return &mut [];
        }
        // SAFETY: MF initialized count owning COM pointers in this valid, exclusively owned array.
        unsafe { std::slice::from_raw_parts_mut(self.entries, self.count as usize) }
    }
}

impl Drop for Activations {
    fn drop(&mut self) {
        self.entries()
            .iter_mut()
            .for_each(|entry| drop(entry.take()));
        // SAFETY: MF allocates this array with CoTaskMemAlloc, and the entries have been released.
        unsafe { CoTaskMemFree(Some(self.entries.cast())) };
    }
}

fn video_attributes() -> windows::core::Result<IMFAttributes> {
    let mut attrs = None;
    // SAFETY: attrs is a writable COM output pointer and both GUIDs are Media Foundation constants.
    unsafe {
        MFCreateAttributes(&raw mut attrs, 2)?;
        let attrs = attrs.ok_or_else(|| Error::from_hresult(E_POINTER))?;
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        Ok(attrs)
    }
}

fn read_attribute(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut value = PWSTR::null();
    let mut length = 0;
    // SAFETY: Both outputs are writable. On success Media Foundation allocates a UTF-16 string
    // with at least length initialized code units and transfers ownership through CoTaskMemAlloc.
    unsafe {
        attrs
            .GetAllocatedString(key, &raw mut value, &raw mut length)
            .ok()?;
        let text = (!value.0.is_null()).then(|| {
            String::from_utf16_lossy(std::slice::from_raw_parts(value.0, length as usize))
        });
        CoTaskMemFree(Some(value.0.cast()));
        text
    }
}

struct MediaSource(IMFMediaSource);

impl Drop for MediaSource {
    fn drop(&mut self) {
        // SAFETY: MediaSource owns a live device source and shuts it down once.
        let _ = unsafe { self.0.Shutdown() };
    }
}

fn formats(device_id: &str) -> windows::core::Result<Vec<CaptureFormatDescriptor>> {
    let attrs = video_attributes()?;
    let id = HSTRING::from(device_id);
    // SAFETY: attrs is an owned capture attribute bag, and id is a NUL-terminated HSTRING.
    let device = unsafe {
        attrs.SetString(&SYMBOLIC_LINK, &id)?;
        MediaSource(MFCreateDeviceSource(&attrs)?)
    };
    // SAFETY: The source remains live through the lifetime of its Source Reader.
    let reader = unsafe { MFCreateSourceReaderFromMediaSource(&device.0, None::<&IMFAttributes>)? };
    let mut modes = Vec::new();
    for index in 0.. {
        // SAFETY: The reader owns the device reference and validates stream/type indices.
        let Ok(media_type) = (unsafe {
            reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0.cast_unsigned(), index)
        }) else {
            break;
        };
        // SAFETY: The returned media type and these attribute keys are valid.
        let descriptor = unsafe {
            media_type
                .GetGUID(&MF_MT_SUBTYPE)
                .ok()
                .and_then(wire_encoding)
                .zip(media_type.GetUINT64(&MF_MT_FRAME_SIZE).ok())
                .zip(media_type.GetUINT64(&MF_MT_FRAME_RATE).ok())
        };
        if let Some(((encoding, size), frame_rate)) = descriptor {
            let (width, height) = unpack_pair(size);
            let (num, den) = unpack_pair(frame_rate);
            let format = CaptureFormatDescriptor {
                width,
                height,
                fps: FrameRate { num, den },
                wire_encoding: encoding.into(),
            };
            if width > 0 && height > 0 && num > 0 && den > 0 && !modes.contains(&format) {
                modes.push(format);
            }
        }
    }
    Ok(modes)
}

fn unpack_pair(value: u64) -> (u32, u32) {
    let high = u32::try_from(value >> 32).expect("high 32 bits");
    let low = u32::try_from(value & u64::from(u32::MAX)).expect("low 32 bits");
    (high, low)
}

fn wire_encoding(id: GUID) -> Option<&'static str> {
    [
        (MFVideoFormat_NV12, "NV12"),
        (MFVideoFormat_YUY2, "YUY2"),
        (MFVideoFormat_UYVY, "UYVY"),
        (MFVideoFormat_MJPG, "MJPG"),
        (MFVideoFormat_RGB32, "BGRA"),
        (MFVideoFormat_ARGB32, "BGRA"),
        (MFVideoFormat_H264, "H264"),
    ]
    .into_iter()
    .find_map(|(guid, name)| (guid == id).then_some(name))
}

fn media_foundation_devices(
    include_formats: bool,
) -> windows::core::Result<Vec<CaptureDeviceDescriptor>> {
    let _platform = MediaFoundation::start()?;
    let mut activations = Activations::enumerate()?;
    Ok(activations
        .entries()
        .iter()
        .flatten()
        .filter_map(|activation| {
            let device_id = read_attribute(activation, &SYMBOLIC_LINK)?;
            let display_name = read_attribute(activation, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                .unwrap_or_else(|| device_id.clone());
            let formats = if include_formats {
                formats(&device_id).unwrap_or_default()
            } else {
                Vec::new()
            };
            Some(CaptureDeviceDescriptor {
                device_id,
                display_name,
                backend: "media-foundation",
                formats,
            })
        })
        .collect())
}

#[derive(Debug)]
struct DirectShowCamera {
    name: String,
    alternate: Option<String>,
}

fn directshow_devices(backend: &FfmpegCliBackend) -> Vec<DirectShowCamera> {
    let mut cmd = backend.ffmpeg();
    cmd.args([
        "-hide_banner",
        "-list_devices",
        "true",
        "-f",
        "dshow",
        "-i",
        "dummy",
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    let Ok(mut child) = cmd.spawn() else {
        return Vec::new();
    };
    let stderr = child
        .stderr
        .take()
        .expect("piped DirectShow discovery output");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.take(512 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let _ = crate::ffmpeg::wait_child(&mut child, Duration::from_secs(2), &AtomicBool::new(false));
    parse_directshow_listing(&String::from_utf8_lossy(&reader.join().unwrap_or_default()))
}

fn parse_directshow_listing(listing: &str) -> Vec<DirectShowCamera> {
    const VIDEO_MONIKER: &str = "@device_sw_{860bb310-5d01-11d0-bd3b-00a0c911ce86}";
    let mut devices = Vec::<DirectShowCamera>::new();
    let mut last_video = false;
    let mut inactive = None;
    for line in listing.lines() {
        let Some((label, quoted)) = line.split_once('"') else {
            continue;
        };
        let Some((name, kind)) = quoted.rsplit_once('"') else {
            continue;
        };
        if label.contains("Alternative name") {
            if last_video && let Some(device) = devices.last_mut() {
                device.alternate = Some(name.into());
            } else if let Some(title) = inactive.take()
                && name.to_ascii_lowercase().starts_with(VIDEO_MONIKER)
            {
                // A stopped virtual camera may expose no active output pin yet.
                devices.push(DirectShowCamera {
                    name: title,
                    alternate: Some(name.into()),
                });
            }
        } else {
            last_video = kind.contains("(video)");
            inactive = kind.contains("(none)").then(|| name.to_owned());
            if last_video {
                devices.push(DirectShowCamera {
                    name: name.into(),
                    alternate: None,
                });
            }
        }
    }
    devices
}

fn physical_link(link: &str) -> &str {
    let link = link.strip_prefix("@device_pnp_").unwrap_or(link);
    link.split_once("#{").map_or(link, |(physical, _)| physical)
}

fn is_same_device(native: &CaptureDeviceDescriptor, dshow: &DirectShowCamera) -> bool {
    dshow
        .alternate
        .as_ref()
        .is_some_and(|id| physical_link(id).eq_ignore_ascii_case(physical_link(&native.device_id)))
}

pub(crate) fn enumerate_cameras(backend: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    camera_inventory(backend, true).unwrap_or_default()
}

pub(crate) fn readiness_camera_inventory(
    backend: &FfmpegCliBackend,
) -> Option<Vec<CaptureDeviceDescriptor>> {
    camera_inventory(backend, false)
}

fn camera_inventory(
    backend: &FfmpegCliBackend,
    include_formats: bool,
) -> Option<Vec<CaptureDeviceDescriptor>> {
    let native = media_foundation_devices(include_formats);
    let native_known = native.is_ok();
    let mut devices = native.unwrap_or_default();
    let directshow = directshow_devices(backend);
    // Device links distinguish identical cameras. Unique friendly names cover software devices
    // whose DirectShow monikers use a different scheme from their MF symbolic link.
    let fallback = directshow
        .iter()
        .filter(|device| {
            !devices.iter().any(|native| is_same_device(native, device))
                && (devices
                    .iter()
                    .filter(|native| native.display_name == device.name)
                    .count()
                    != 1
                    || directshow
                        .iter()
                        .filter(|entry| entry.name == device.name)
                        .count()
                        != 1)
        })
        .map(|device| CaptureDeviceDescriptor {
            device_id: device
                .alternate
                .clone()
                .unwrap_or_else(|| device.name.clone()),
            display_name: device.name.clone(),
            backend: "directshow-bridge",
            formats: Vec::new(),
        })
        .collect::<Vec<_>>();
    devices.extend(fallback);
    (native_known || !devices.is_empty()).then_some(devices)
}

pub(crate) fn camera_modes(backend: &FfmpegCliBackend, device_id: &str) -> CameraModeList {
    let Some(probe) = ModeProbe::begin(device_id) else {
        return default_camera_modes(device_id);
    };
    let (result, modes) = crossbeam_channel::bounded(1);
    let backend = backend.clone();
    let id = device_id.to_owned();
    let worker = std::thread::Builder::new()
        .name("openmix-camera-mode-probe".into())
        .spawn(move || {
            let _probe = probe;
            let _ = result.send(query_camera_modes(&backend, &id));
        });
    if let Ok(worker) = worker {
        match modes.recv_timeout(Duration::from_secs(3)) {
            Ok(modes) => {
                let _ = worker.join();
                return modes;
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                let _ = worker.join();
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                // The driver call owns the probe lock until it returns.
            }
        }
    }
    default_camera_modes(device_id)
}

fn default_camera_modes(device_id: &str) -> CameraModeList {
    let selector = if device_id.starts_with(r"\\?\") {
        format!("@device_pnp_{device_id}")
    } else {
        device_id.into()
    };
    CameraModeList {
        selector,
        formats: Vec::new(),
    }
}

fn query_camera_modes(backend: &FfmpegCliBackend, device_id: &str) -> CameraModeList {
    let devices = media_foundation_devices(false).unwrap_or_default();
    let native = devices.iter().find(|device| {
        device.device_id.eq_ignore_ascii_case(device_id)
            || physical_link(device_id).eq_ignore_ascii_case(physical_link(&device.device_id))
    });
    let native = native.or_else(|| {
        let mut by_name = devices
            .iter()
            .filter(|device| device.display_name == device_id);
        by_name.next().filter(|_| by_name.next().is_none())
    });
    let Some(native) = native else {
        return default_camera_modes(device_id);
    };
    let directshow = directshow_devices(backend);
    let bridged = directshow
        .iter()
        .find(|device| is_same_device(native, device))
        .or_else(|| {
            let mut by_name = directshow
                .iter()
                .filter(|device| device.name == native.display_name);
            by_name.next().filter(|_| by_name.next().is_none())
        });
    let selector = bridged
        .map_or(&native.display_name, |device| {
            device.alternate.as_ref().unwrap_or(&device.name)
        })
        .clone();
    let formats = MediaFoundation::start()
        .and_then(|_platform| formats(&native.device_id))
        .unwrap_or_default();
    CameraModeList { selector, formats }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_directshow_cameras_alongside_audio() {
        let listing = r#"
[dshow @ 000000] "Studio Camera" (video)
[dshow @ 000000]   Alternative name "@device_pnp_\\?\usb#cam1#{GUID}\global"
[dshow @ 000000] "USB Mic" (audio)
[dshow @ 000000]   Alternative name "@device_cm_{MIC}\wave"
[dshow @ 000000] "OBS Virtual Camera" (video)
[dshow @ 000000]   Alternative name "@device_sw_{VIRTUAL}"
[dshow @ 000000] "Stopped Virtual Camera" (none)
[dshow @ 000000]   Alternative name "@device_sw_{860BB310-5D01-11D0-BD3B-00A0C911CE86}\virtual"
"#;
        let devices = parse_directshow_listing(listing);
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].name, "Studio Camera");
        assert_eq!(
            devices[1].alternate.as_deref(),
            Some("@device_sw_{VIRTUAL}")
        );
        assert_eq!(
            physical_link(devices[0].alternate.as_deref().unwrap()),
            r"\\?\usb#cam1"
        );
    }

    #[test]
    #[ignore = "requires Windows camera hardware and device permissions"]
    fn media_foundation_camera_hardware() {
        let cameras = media_foundation_devices(true).unwrap();
        for camera in &cameras {
            eprintln!(
                "{}: {} native modes",
                camera.display_name,
                camera.formats.len()
            );
        }
        assert!(
            cameras.iter().any(|camera| !camera.formats.is_empty()),
            "No camera with native modes"
        );
    }
}
