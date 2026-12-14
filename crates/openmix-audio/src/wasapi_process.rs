//! WASAPI process activation and Win32 discovery boundary.
#![allow(unsafe_code)]
#![warn(clippy::undocumented_unsafe_blocks)]
use crate::{
    AppAudioCaptureSpec, AudioApplicationInfo, AudioInputProducer,
    wasapi_backend::{Com, device, pump_capture},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{BOOL, CloseHandle, HWND, LPARAM},
        Media::Audio::{
            AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
            AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
            ActivateAudioInterfaceAsync, AudioSessionStateActive,
            IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
            IActivateAudioInterfaceCompletionHandler_Impl, IAudioClient, IAudioSessionControl2,
            IAudioSessionManager2, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        },
        System::{
            Com::CLSCTX_ALL,
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
            Variant::VT_BLOB,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        },
    },
    core::{Interface, PROPVARIANT, Result, implement},
};
unsafe extern "system" fn window(hwnd: HWND, param: LPARAM) -> BOOL {
    // SAFETY: EnumWindows invokes synchronously with our exclusive map pointer and a live HWND.
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
            let mut title = [0; 512];
            let n = GetWindowTextW(hwnd, &mut title);
            if n > 0 {
                let titles = &mut *(param.0 as *mut HashMap<u32, String>);
                titles
                    .entry(pid)
                    .or_insert_with(|| String::from_utf16_lossy(&title[..n as usize]));
            }
        }
    }
    BOOL(1)
}
fn active_sessions() -> Result<HashSet<u32>> {
    let mut ids = HashSet::new();
    // SAFETY: COM is initialized and session references remain live for each query.
    unsafe {
        let manager: IAudioSessionManager2 = device(None)?.Activate(CLSCTX_ALL, None)?;
        let sessions = manager.GetSessionEnumerator()?;
        for i in 0..sessions.GetCount()? {
            if let Ok(session) = sessions
                .GetSession(i)
                .and_then(|s| s.cast::<IAudioSessionControl2>())
                && session.GetState() == Ok(AudioSessionStateActive)
                && let Ok(pid) = session.GetProcessId()
            {
                ids.insert(pid);
            }
        }
    }
    Ok(ids)
}
pub(crate) fn enumerate() -> Vec<AudioApplicationInfo> {
    let _com = Com::init().ok();
    let active = active_sessions().unwrap_or_default();
    let mut titles = HashMap::<u32, String>::new();
    let mut apps = vec![];
    // SAFETY: Snapshot and sized PROCESSENTRY32W are valid throughout enumeration; the callback borrows titles synchronously.
    unsafe {
        let _ = EnumWindows(Some(window), LPARAM((&raw mut titles) as isize));
        let Ok(handle) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return apps;
        };
        let mut row = PROCESSENTRY32W {
            dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap(),
            ..Default::default()
        };
        let mut ok = Process32FirstW(handle, &raw mut row);
        while ok.is_ok() {
            let pid = row.th32ProcessID;
            let end = row
                .szExeFile
                .iter()
                .position(|&v| v == 0)
                .unwrap_or(row.szExeFile.len());
            if pid != 0 {
                apps.push(AudioApplicationInfo {
                    pid,
                    process_name: String::from_utf16_lossy(&row.szExeFile[..end]),
                    window_title: titles.remove(&pid),
                    has_active_audio_session: active.contains(&pid),
                    backend: "wasapi-process-loopback".into(),
                });
            }
            ok = Process32NextW(handle, &raw mut row);
        }
        let _ = CloseHandle(handle);
    }
    apps.sort_by(|a, b| {
        b.has_active_audio_session
            .cmp(&a.has_active_audio_session)
            .then(a.process_name.cmp(&b.process_name))
    });
    apps
}
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion(mpsc::SyncSender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Completion {
    fn ActivateCompleted(&self, _: Option<&IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}
#[repr(C)]
struct BlobVariant {
    tag: u16,
    reserved: [u16; 3],
    size: u32,
    data: *const AUDIOCLIENT_ACTIVATION_PARAMS,
}
pub(crate) fn capture(
    producer: &mut AudioInputProducer,
    spec: &AppAudioCaptureSpec,
    stop: &AtomicBool,
) -> Result<()> {
    let _com = Com::init()?;
    let Some(app) = enumerate()
        .into_iter()
        .filter_map(|a| Some((crate::app_audio::score(spec, &a)?, a)))
        .max_by_key(|v| v.0)
        .map(|v| v.1)
    else {
        return Ok(());
    };
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: app.pid,
                ProcessLoopbackMode: if spec.exclude_target {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    };
    let blob = BlobVariant {
        tag: VT_BLOB.0,
        reserved: [0; 3],
        size: u32::try_from(size_of_val(&params)).unwrap(),
        data: &raw const params,
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Completion(tx).into();
    // SAFETY: Borrowed VT_BLOB uses the PROPVARIANT C layout, with a live, sized activation
    // payload copied by ActivateAudioInterfaceAsync. Only Windows owns the returned COM interfaces.
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some((&raw const blob).cast::<PROPVARIANT>()),
            &handler,
        )?;
        for _ in 0..200 {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            if rx.recv_timeout(Duration::from_millis(10)).is_err() {
                crate::app_audio::push_silence(producer);
                continue;
            }
            let mut status = windows::core::HRESULT::default();
            let mut obj = None;
            op.GetActivateResult(&raw mut status, &raw mut obj)?;
            status.ok()?;
            let client = obj
                .ok_or_else(windows::core::Error::from_win32)?
                .cast::<IAudioClient>()?;
            let process = OpenProcess(PROCESS_SYNCHRONIZE, false, app.pid)?;
            let result = pump_capture(producer, stop, client, || {
                WaitForSingleObject(process, 0) == windows::Win32::Foundation::WAIT_TIMEOUT
            });
            let _ = CloseHandle(process);
            return result;
        }
    }
    Ok(())
}
