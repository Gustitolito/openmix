//! Single-planar V4L2 output, using the kernel's read/write interface.
#![warn(clippy::undocumented_unsafe_blocks)]
use super::vcam::convert::CameraFormat;
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::PathBuf,
};
fn open(path: &str) -> io::Result<File> {
    if !path
        .strip_prefix("/dev/video")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err(io::Error::other("invalid video device"));
    }
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let mut caps = [0u32; 26];
    // SAFETY: VIDIOC_QUERYCAP writes exactly 104 bytes to an aligned writable capability struct.
    if unsafe { libc::ioctl(file.as_raw_fd(), 0x8068_5600, &raw mut caps) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let flags = if caps[21] & 0x8000_0000 != 0 {
        caps[22]
    } else {
        caps[21]
    };
    if flags & 2 == 0 {
        return Err(io::Error::other("device lacks VIDEO_OUTPUT"));
    }
    Ok(file)
}
#[must_use]
pub fn enumerate() -> Vec<PathBuf> {
    std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_str().is_some_and(|s| open(s).is_ok()))
        .collect()
}
#[derive(Debug)]
pub struct Output {
    file: File,
    current: Option<(u32, u32, CameraFormat)>,
}
impl Output {
    pub fn select(name: &str) -> io::Result<Option<Self>> {
        let file = if name.starts_with("/dev/") {
            open(name)?
        } else {
            let Some(path) = enumerate().into_iter().find(|p| {
                std::fs::read_to_string(
                    PathBuf::from("/sys/class/video4linux")
                        .join(p.file_name().unwrap())
                        .join("name"),
                )
                .is_ok_and(|label| label.trim() == name)
            }) else {
                return Ok(None);
            };
            open(path.to_str().unwrap())?
        };
        Ok(Some(Self {
            file,
            current: None,
        }))
    }
    pub fn configure(
        &mut self,
        w: u32,
        h: u32,
        preferred: CameraFormat,
    ) -> io::Result<CameraFormat> {
        if let Some((x, y, f)) = self.current
            && (x, y) == (w, h)
        {
            return Ok(f);
        }
        for fmt in [
            preferred,
            CameraFormat::Yuy2,
            CameraFormat::Nv12,
            CameraFormat::Rgb24,
        ] {
            let (code, bpp) = match fmt {
                CameraFormat::Yuy2 => (*b"YUYV", 2),
                CameraFormat::Nv12 => (*b"NV12", 1),
                CameraFormat::Rgb24 => (*b"RGB3", 3),
                CameraFormat::Bgra8 => continue,
            };
            let Some(len) = fmt.size(w, h) else { continue };
            // v4l2_format has a pointer-aligned 200-byte union after the buffer type.
            let mut raw = [0usize; 1 + 200 / size_of::<usize>()];
            raw[0] = 2;
            let bytes = raw.as_mut_slice();
            let fourcc = u32::from_le_bytes(code);
            let request = 0xc000_5605 | (size_of_val(bytes) << 16);
            // SAFETY: The aligned array covers the complete format union. All fields are integers,
            // and the descriptor remains open for the duration of the synchronous ioctl.
            unsafe {
                let pix = bytes.as_mut_ptr().add(1).cast::<u32>();
                pix.write(w);
                pix.add(1).write(h);
                pix.add(2).write(fourcc);
                pix.add(3).write(1);
                if libc::ioctl(self.file.as_raw_fd(), request as _, bytes.as_mut_ptr()) == 0
                    && pix.read() == w
                    && pix.add(1).read() == h
                    && pix.add(2).read() == fourcc
                    && pix.add(4).read() == w * bpp
                    && pix.add(5).read() as usize == len
                {
                    self.current = Some((w, h, fmt));
                    return Ok(fmt);
                }
            }
        }
        Err(io::Error::other("no compatible tight V4L2 format"))
    }
    pub fn write(&mut self, frame: &[u8]) -> io::Result<()> {
        if self.file.write(frame)? == frame.len() {
            Ok(())
        } else {
            Err(io::Error::other("short V4L2 frame"))
        }
    }
}
