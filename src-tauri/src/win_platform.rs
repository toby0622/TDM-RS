use std::path::{Path, PathBuf};

use tdm_core::NATIVE_HOST_NAME;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarProgressState {
    NoProgress,
    Normal,
    Paused,
    Error,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, HGLOBAL, HINSTANCE,
        HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::System::DataExchange::{
        AddClipboardFormatListener, CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Shell::{
        ITaskbarList3, ShellExecuteW, TBPF_ERROR, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED,
        TaskbarList,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetMessageW, HWND_MESSAGE,
        MSG, RegisterClassW, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
        TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WNDCLASSW,
    };
    use windows::core::{PCWSTR, w};

    static CLIPBOARD_TX: OnceLock<mpsc::UnboundedSender<String>> = OnceLock::new();
    static LAST_CLIP_URL: OnceLock<Mutex<String>> = OnceLock::new();
    static CLIPBOARD_ENABLED: AtomicBool = AtomicBool::new(true);

    pub fn set_clipboard_watch_enabled(enabled: bool) {
        CLIPBOARD_ENABLED.store(enabled, Ordering::Relaxed);
    }

    thread_local! {
        static TASKBAR: RefCell<Option<ITaskbarList3>> = const { RefCell::new(None) };
    }

    pub struct SingleInstanceGuard(HANDLE);

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    pub fn acquire_single_instance_mutex() -> Option<SingleInstanceGuard> {
        unsafe {
            let handle = CreateMutexW(None, false, w!("Local\\tdm_fast_single_instance")).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                if let Ok(existing) = FindWindowW(PCWSTR::null(), w!("TDM-RS"))
                    && !existing.is_invalid()
                {
                    let _ = ShowWindow(existing, SW_SHOW);
                    let _ = ShowWindow(existing, SW_RESTORE);
                    let _ = SetForegroundWindow(existing);
                }
                return None;
            }
            Some(SingleInstanceGuard(handle))
        }
    }

    pub fn update_taskbar_progress_for_hwnd(
        hwnd_raw: isize,
        downloaded: u64,
        total: u64,
        state: TaskbarProgressState,
    ) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);

        TASKBAR.with(|slot| {
            let mut borrow = slot.borrow_mut();
            if borrow.is_none() {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    if let Ok(tb) = CoCreateInstance::<_, ITaskbarList3>(
                        &TaskbarList,
                        None,
                        CLSCTX_INPROC_SERVER,
                    ) && tb.HrInit().is_ok()
                    {
                        *borrow = Some(tb);
                    }
                }
            }

            if let Some(tb) = borrow.as_ref() {
                let flag = match state {
                    TaskbarProgressState::NoProgress => TBPF_NOPROGRESS,
                    TaskbarProgressState::Normal => TBPF_NORMAL,
                    TaskbarProgressState::Paused => TBPF_PAUSED,
                    TaskbarProgressState::Error => TBPF_ERROR,
                };
                unsafe {
                    let _ = tb.SetProgressState(hwnd, flag);
                    if state != TaskbarProgressState::NoProgress && total > 0 {
                        let _ = tb.SetProgressValue(hwnd, downloaded.min(total), total);
                    }
                }
            }
        });
    }

    pub fn start_clipboard_listener(tx: mpsc::UnboundedSender<String>) {
        let _ = CLIPBOARD_TX.set(tx);
        let _ = LAST_CLIP_URL.set(Mutex::new(String::new()));

        let _ = std::thread::Builder::new()
            .name("tdm-clipboard-hook".to_string())
            .spawn(|| unsafe {
                let hinstance: HINSTANCE = GetModuleHandleW(PCWSTR::null())
                    .map(|m| HINSTANCE(m.0))
                    .unwrap_or_default();
                let class_name = w!("TDMFastClipboardWatcher");

                let wc = WNDCLASSW {
                    lpfnWndProc: Some(clipboard_wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);

                let Ok(hwnd) = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class_name,
                    w!("TDMClipboard"),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinstance),
                    None,
                ) else {
                    return;
                };

                if AddClipboardFormatListener(hwnd).is_err() {
                    return;
                }

                let mut msg = MSG::default();
                // GetMessageW returns >0 for normal messages, 0 for WM_QUIT, and -1 on error (do not use .as_bool()).
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            });
    }

    unsafe extern "system" fn clipboard_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CLIPBOARDUPDATE {
            if !CLIPBOARD_ENABLED.load(Ordering::Relaxed) {
                return LRESULT(0);
            }
            if let Some(url) = unsafe { read_clipboard_http_url(hwnd) }
                && let Some(last_lock) = LAST_CLIP_URL.get()
                && let Ok(mut last) = last_lock.lock()
                && *last != url
            {
                *last = url.clone();
                if let Some(tx) = CLIPBOARD_TX.get() {
                    let _ = tx.send(url);
                }
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    unsafe fn read_clipboard_http_url(hwnd: HWND) -> Option<String> {
        const CF_UNICODETEXT: u32 = 13;
        unsafe {
            let mut opened = false;
            for _ in 0..3 {
                if OpenClipboard(Some(hwnd)).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
            if !opened {
                return None;
            }
            let result = (|| {
                let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
                let hglobal = HGLOBAL(handle.0);
                let byte_size = GlobalSize(hglobal);
                if byte_size < 2 {
                    return None;
                }
                let max_u16 = (byte_size / 2).min(4096);
                let ptr = GlobalLock(hglobal) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let mut len = 0usize;
                while len < max_u16 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(hglobal);

                let trimmed = text.trim();
                if trimmed.is_empty() || trimmed.contains(['\n', '\r', ' ']) {
                    return None;
                }
                if trimmed.to_ascii_lowercase().starts_with("magnet:?") {
                    return Some(trimmed.to_string());
                }
                let parsed = url::Url::parse(trimmed).ok()?;
                if matches!(parsed.scheme(), "http" | "https") {
                    Some(parsed.to_string())
                } else {
                    None
                }
            })();
            let _ = CloseClipboard();
            result
        }
    }

    pub fn register_native_messaging(ext_id: &str) -> Result<PathBuf, String> {
        let clean_id = ext_id.trim();
        if clean_id.is_empty() {
            return Err("請先填入瀏覽器擴充套件 ID（可於 chrome://extensions 複製）".to_string());
        }
        if clean_id.len() != 32 || !clean_id.bytes().all(|b| matches!(b, b'a'..=b'p')) {
            return Err(
                "擴充套件 ID 格式不正確（應為 32 碼小寫英文字母 a-p，請於 chrome://extensions 複製）"
                    .to_string(),
            );
        }

        let nmh_exe = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("tdm-nmh.exe");
        if !nmh_exe.is_file() {
            return Err(format!(
                "找不到 {}（請先執行 cargo build --release 建置 tdm-nmh.exe 並置於同目錄）",
                nmh_exe.display()
            ));
        }

        let data_dir = crate::settings::AppSettings::data_dir();
        std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        let manifest_path = data_dir.join(format!("{NATIVE_HOST_NAME}.json"));

        let manifest = serde_json::json!({
            "name": NATIVE_HOST_NAME,
            "description": "TDM-RS Native Messaging Host",
            "path": nmh_exe.to_string_lossy(),
            "type": "stdio",
            "allowed_origins": [
                format!("chrome-extension://{clean_id}/")
            ]
        });
        let raw = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
        std::fs::write(&manifest_path, raw).map_err(|e| e.to_string())?;

        let subkeys = [
            format!(r"Software\Google\Chrome\NativeMessagingHosts\{NATIVE_HOST_NAME}"),
            format!(r"Software\Microsoft\Edge\NativeMessagingHosts\{NATIVE_HOST_NAME}"),
            format!(r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\{NATIVE_HOST_NAME}"),
        ];

        let manifest_wide: Vec<u16> = manifest_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let manifest_bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(
                manifest_wide.as_ptr() as *const u8,
                manifest_wide.len() * 2,
            )
        };

        for subkey in subkeys {
            let key_wide: Vec<u16> = OsStr::new(&subkey)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut hkey = HKEY::default();
            let err = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(key_wide.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut hkey,
                    None,
                )
            };
            if err != ERROR_SUCCESS {
                return Err(format!("寫入註冊表 {subkey} 失敗 (code {})", err.0));
            }
            let set_err = unsafe {
                RegSetValueExW(
                    hkey,
                    PCWSTR::null(),
                    None,
                    REG_SZ,
                    Some(manifest_bytes),
                )
            };
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            if set_err != ERROR_SUCCESS {
                return Err(format!("設定註冊表預設值失敗 (code {})", set_err.0));
            }
        }

        Ok(manifest_path)
    }

    pub fn open_directory(dir: &Path) {
        if dir.exists() && !dir.is_dir() {
            tracing::warn!(
                "refusing ShellExecuteW open on non-directory path: {}",
                dir.display()
            );
            return;
        }
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!("open_directory create_dir_all failed for {}: {e}", dir.display());
            return;
        }
        if !dir.is_dir() {
            return;
        }
        let wide: Vec<u16> = dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("explore"),
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
            );
        }
    }

    pub fn open_in_explorer(path: &Path) {
        if path.is_file() {
            let _ = std::process::Command::new("explorer.exe")
                .arg(format!("/select,{}", path.display()))
                .spawn();
        } else if path.is_dir() {
            open_directory(path);
        } else {
            let dir = path.parent().unwrap_or(path);
            open_directory(dir);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub struct SingleInstanceGuard;
    pub fn acquire_single_instance_mutex() -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }
    pub fn update_taskbar_progress_for_hwnd(
        _hwnd_raw: isize,
        _downloaded: u64,
        _total: u64,
        _state: TaskbarProgressState,
    ) {
    }
    pub fn start_clipboard_listener(_tx: mpsc::UnboundedSender<String>) {}
    pub fn set_clipboard_watch_enabled(_enabled: bool) {}
    pub fn register_native_messaging(_ext_id: &str) -> Result<PathBuf, String> {
        Err("僅支援 Windows 平台".to_string())
    }
    pub fn open_directory(_dir: &Path) {}
    pub fn open_in_explorer(_path: &Path) {}
}

pub use imp::{
    acquire_single_instance_mutex, open_directory, open_in_explorer, register_native_messaging,
    set_clipboard_watch_enabled, start_clipboard_listener, update_taskbar_progress_for_hwnd,
};
