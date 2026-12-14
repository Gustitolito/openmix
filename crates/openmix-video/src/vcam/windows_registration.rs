//! Per-user `DirectShow` registration. The two owned subtrees share the class ID.
#![warn(clippy::undocumented_unsafe_blocks)]
pub const CLSID_OPEN_MIX_VIRTUAL_CAM: u128 = 0x75b8_9f3d_402e_4695_9fa7_0b85_77bb_311d;
#[cfg(windows)]
mod registry {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
                RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW,
                RegSetValueExW,
            },
        },
        core::HSTRING,
    };
    const ID: &str = "{75B89F3D-402E-4695-9FA7-0B8577BB311D}";
    const ROOT: &str = r"Software\Classes\CLSID";
    fn keys() -> [String; 2] {
        [
            format!(r"{ROOT}\{ID}"),
            format!(r"{ROOT}\{{860BB310-5D01-11D0-BD3B-00A0C911CE86}}\Instance\{ID}"),
        ]
    }
    fn set(key: &str, value: &str, data: &OsStr) -> Result<(), String> {
        let bytes: Vec<_> = data
            .encode_wide()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut handle = HKEY::default();
        // SAFETY: The key names and nul-terminated REG_SZ buffer live through the
        // synchronous registry calls. Only close a successfully opened handle.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &raw mut handle,
                None,
            )
            .ok()
            .map_err(|e| e.to_string())?;
            let status = RegSetValueExW(handle, &HSTRING::from(value), None, REG_SZ, Some(&bytes));
            let _ = RegCloseKey(handle);
            status.ok().map_err(|e| e.to_string())
        }
    }
    fn exists(key: &str, value: &str) -> bool {
        let mut len = 0;
        // SAFETY: This size-only query writes just the byte count.
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                &HSTRING::from(value),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&raw mut len),
            ) == ERROR_SUCCESS
                && len > 2
        }
    }
    #[must_use]
    pub fn is_vcam_registered() -> bool {
        let [class, instance] = keys();
        exists(&format!(r"{class}\InprocServer32"), "")
            && exists(&instance, "CLSID")
            && exists(&instance, "FriendlyName")
    }
    pub fn register_vcam_current_user(path: &Path) -> Result<(), String> {
        if !path.is_absolute() || !path.is_file() {
            return Err("expected an absolute DLL path".into());
        }
        let [class, instance] = keys();
        let server = format!(r"{class}\InprocServer32");
        let name = OsStr::new("OpenMix Virtual Camera");
        set(&class, "", name)?;
        set(&server, "", path.as_os_str())?;
        set(&server, "ThreadingModel", "Both".as_ref())?;
        set(&instance, "FriendlyName", name)?;
        set(&instance, "CLSID", ID.as_ref())
    }
    pub fn unregister_vcam_current_user() -> Result<(), String> {
        for key in keys().iter().rev() {
            // SAFETY: Only the two fixed, class-specific subtrees are passed to RegDeleteTreeW.
            let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
            if status != ERROR_FILE_NOT_FOUND {
                status.ok().map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}
#[cfg(windows)]
pub use registry::*;
#[cfg(not(windows))]
#[must_use]
pub fn is_vcam_registered() -> bool {
    false
}
#[cfg(not(windows))]
pub fn register_vcam_current_user(_: &std::path::Path) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub fn unregister_vcam_current_user() -> Result<(), String> {
    Ok(())
}
