use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tdm_core::{IpcError, NmhRequest, NmhResponse, WINDOWS_NAMED_PIPE_PATH};

const MAX_INBOUND_FRAME_BYTES: usize = 16 * 1024 * 1024;

fn log_line(msg: &str) {
    let Ok(local_app_data) = std::env::var("LOCALAPPDATA") else {
        return;
    };
    let dir = PathBuf::from(local_app_data).join("tdm-fast").join("logs");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("nmh.log");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{ts}] {msg}");
    }
}

/// Reads a single 4-byte native-endian length-prefixed JSON frame. Returns `Ok(None)` on clean EOF.
fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, IpcError> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(IpcError::Io(e)),
    }

    let len = u32::from_ne_bytes(len_buf) as usize;
    if len == 0 || len > MAX_INBOUND_FRAME_BYTES {
        return Err(IpcError::Protocol(format!(
            "invalid frame length: {len} bytes"
        )));
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// Writes a 4-byte native-endian length-prefixed JSON frame and flushes immediately.
fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), IpcError> {
    let len: u32 = payload
        .len()
        .try_into()
        .map_err(|_| IpcError::Protocol("frame exceeds u32 length".to_string()))?;
    writer.write_all(&len.to_ne_bytes())?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

#[cfg(windows)]
mod win_pipe {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, HANDLE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_NONE, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows::Win32::System::Pipes::WaitNamedPipeW;
    use windows::Win32::System::Threading::{
        CreateProcessW, DETACHED_PROCESS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::core::{PCWSTR, PWSTR};

    fn to_wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn try_open_pipe(pipe_wide: &[u16]) -> Result<OwnedHandle, windows::core::Error> {
        let handle = unsafe {
            CreateFileW(
                PCWSTR(pipe_wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )?
        };
        Ok(OwnedHandle(handle))
    }

    fn spawn_gui_minimized() -> Result<(), IpcError> {
        let exe = std::env::current_exe().map_err(IpcError::Io)?;
        let gui_path = exe
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("tdm-gui.exe");
        if !gui_path.is_file() {
            return Err(IpcError::GuiLaunchFailed(format!(
                "desktop binary not found at {}",
                gui_path.display()
            )));
        }

        let app_wide = to_wide(gui_path.as_os_str());
        let mut cmd_wide = to_wide(OsStr::new(&format!(
            "\"{}\" --minimized",
            gui_path.display()
        )));

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();

        unsafe {
            CreateProcessW(
                PCWSTR(app_wide.as_ptr()),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                DETACHED_PROCESS,
                None,
                None,
                &si,
                &mut pi,
            )
            .map_err(|e| IpcError::GuiLaunchFailed(e.to_string()))?;

            let _ = CloseHandle(pi.hProcess);
            let _ = CloseHandle(pi.hThread);
        }
        Ok(())
    }

    pub fn forward_to_pipe(
        pipe_path: &str,
        request_bytes: &[u8],
        allow_spawn: bool,
    ) -> Result<Vec<u8>, IpcError> {
        let pipe_wide = to_wide(OsStr::new(pipe_path));
        let mut spawned_gui = false;
        let deadline = Instant::now() + Duration::from_secs(8);

        let handle = loop {
            match try_open_pipe(&pipe_wide) {
                Ok(h) => break h,
                Err(err) => {
                    let code = err.code().0 as u32 & 0xFFFF;
                    if code == ERROR_PIPE_BUSY.0 {
                        unsafe {
                            let _ = WaitNamedPipeW(PCWSTR(pipe_wide.as_ptr()), 1000);
                        }
                        if Instant::now() < deadline {
                            continue;
                        }
                    } else if code == ERROR_FILE_NOT_FOUND.0 && allow_spawn {
                        if !spawned_gui {
                            spawn_gui_minimized()?;
                            spawned_gui = true;
                        }
                        if Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    }
                    return Err(IpcError::PipeUnavailable(format!(
                        "unable to connect to {pipe_path}: {err}"
                    )));
                }
            }
        };

        let len: u32 = request_bytes
            .len()
            .try_into()
            .map_err(|_| IpcError::Protocol("request exceeds u32".to_string()))?;
        write_all_pipe(handle.0, &len.to_ne_bytes())?;
        write_all_pipe(handle.0, request_bytes)?;

        let mut resp_len_buf = [0u8; 4];
        read_exact_pipe(handle.0, &mut resp_len_buf)?;
        let resp_len = u32::from_ne_bytes(resp_len_buf) as usize;
        if resp_len == 0 || resp_len > MAX_INBOUND_FRAME_BYTES {
            return Err(IpcError::Protocol(format!(
                "invalid pipe response length: {resp_len}"
            )));
        }
        let mut resp = vec![0u8; resp_len];
        read_exact_pipe(handle.0, &mut resp)?;
        Ok(resp)
    }

    fn write_all_pipe(h: HANDLE, mut buf: &[u8]) -> Result<(), IpcError> {
        while !buf.is_empty() {
            let mut written = 0u32;
            unsafe {
                WriteFile(h, Some(buf), Some(&mut written), None)
                    .map_err(|e| IpcError::Io(io::Error::from_raw_os_error(e.code().0)))?;
            }
            if written == 0 {
                return Err(IpcError::Io(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "pipe write returned 0 bytes",
                )));
            }
            buf = &buf[written as usize..];
        }
        Ok(())
    }

    fn read_exact_pipe(h: HANDLE, mut buf: &mut [u8]) -> Result<(), IpcError> {
        while !buf.is_empty() {
            let mut read = 0u32;
            unsafe {
                ReadFile(h, Some(buf), Some(&mut read), None)
                    .map_err(|e| IpcError::Io(io::Error::from_raw_os_error(e.code().0)))?;
            }
            if read == 0 {
                return Err(IpcError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "pipe closed before response completed",
                )));
            }
            buf = &mut buf[read as usize..];
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod win_pipe {
    use super::*;
    pub fn forward_to_pipe(
        _pipe_path: &str,
        _request_bytes: &[u8],
        _allow_spawn: bool,
    ) -> Result<Vec<u8>, IpcError> {
        Err(IpcError::PipeUnavailable(
            "Windows Named Pipe only supported on Windows".to_string(),
        ))
    }
}

fn process_one_frame(raw_json: &[u8]) -> Vec<u8> {
    let resp_bytes = match serde_json::from_slice::<NmhRequest>(raw_json) {
        Ok(_validated) => match win_pipe::forward_to_pipe(WINDOWS_NAMED_PIPE_PATH, raw_json, true) {
            Ok(bytes) => bytes,
            Err(err) => {
                log_line(&format!("IPC forward error: {err}"));
                serde_json::to_vec(&NmhResponse::Error {
                    message: err.to_string(),
                })
                .unwrap_or_default()
            }
        },
        Err(err) => {
            log_line(&format!("invalid Native Messaging JSON: {err}"));
            serde_json::to_vec(&NmhResponse::Error {
                message: format!("invalid request JSON: {err}"),
            })
            .unwrap_or_default()
        }
    };
    resp_bytes
}

fn main() {
    // Allow passing `--pipe <name>` in integration tests to hit an isolated test pipe.
    let mut args = std::env::args().skip(1);
    let mut override_pipe: Option<String> = None;
    while let Some(arg) = args.next() {
        if arg == "--pipe" {
            override_pipe = args.next();
        }
    }

    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    loop {
        match read_frame(&mut stdin) {
            Ok(Some(raw)) => {
                let resp_bytes = if let Some(ref pipe) = override_pipe {
                    match serde_json::from_slice::<NmhRequest>(&raw) {
                        Ok(_) => match win_pipe::forward_to_pipe(pipe, &raw, false) {
                            Ok(b) => b,
                            Err(e) => serde_json::to_vec(&NmhResponse::Error {
                                message: e.to_string(),
                            })
                            .unwrap(),
                        },
                        Err(e) => serde_json::to_vec(&NmhResponse::Error {
                            message: format!("invalid request JSON: {e}"),
                        })
                        .unwrap(),
                    }
                } else {
                    process_one_frame(&raw)
                };

                if let Err(e) = write_frame(&mut stdout, &resp_bytes) {
                    log_line(&format!("stdout write error: {e}"));
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                log_line(&format!("stdin read error: {e}"));
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn native_messaging_frame_roundtrip() {
        let req = NmhRequest::Ping;
        let json = serde_json::to_vec(&req).unwrap();
        let mut wire = Vec::new();
        write_frame(&mut wire, &json).unwrap();

        let mut cursor = Cursor::new(wire);
        let read_back = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(read_back, json);
        assert!(read_frame(&mut cursor).unwrap().is_none());
    }
}
