use std::time::Duration;

use tdm_core::{NmhRequest, NmhResponse, SniffedMediaItem, TaskId, WINDOWS_NAMED_PIPE_PATH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

const MAX_PIPE_FRAME: usize = 16 * 1024 * 1024;
const MAX_IPC_BATCH_ITEMS: usize = 1000;
const PIPE_IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub enum IpcInbound {
    Sniffed {
        item: SniffedMediaItem,
        auto_start: bool,
    },
}

/// Starts the Windows Named Pipe server (`\\.\pipe\tdm_fast_ipc`), spawning a fresh instance
/// immediately after each accepted client so concurrent browser messages never block.
/// Enforces `reject_remote_clients(true)` and restricts DACL to the current user (owner) + SYSTEM.
pub fn spawn_named_pipe_server(tx: mpsc::UnboundedSender<IpcInbound>) {
    #[cfg(windows)]
    tauri::async_runtime::spawn(async move {
        let mut server = match create_hardened_pipe_instance(true) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(
                    "failed to create primary named pipe {WINDOWS_NAMED_PIPE_PATH}: {e}"
                );
                return;
            }
        };

        loop {
            if let Err(e) = server.connect().await {
                tracing::warn!("named pipe connect error: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }

            let connected = server;
            let mut next_server = None;
            for attempt in 0..5u64 {
                match create_hardened_pipe_instance(false) {
                    Ok(next) => {
                        next_server = Some(next);
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(
                            "failed to create next pipe instance (attempt {}): {e}",
                            attempt + 1
                        );
                        tokio::time::sleep(Duration::from_millis(100 * (attempt + 1))).await;
                    }
                }
            }
            let Some(next) = next_server else {
                tracing::error!("named pipe server exhausted instance recovery retries");
                break;
            };
            server = next;

            let client_tx = tx.clone();
            tauri::async_runtime::spawn(async move {
                let _ = tokio::time::timeout(
                    PIPE_IO_TIMEOUT,
                    handle_pipe_client(connected, client_tx),
                )
                .await;
            });
        }
    });

    #[cfg(not(windows))]
    let _ = tx;
}

#[cfg(windows)]
fn create_hardened_pipe_instance(
    first: bool,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::core::w;

    let mut opts = ServerOptions::new();
    opts.reject_remote_clients(true);
    if first {
        opts.first_pipe_instance(true);
    }

    // SDDL: Allow full access strictly to Current Owner (OW), Builtin Administrators (BA), and SYSTEM (SY).
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let sd_ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;GA;;;BA)"),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .is_ok();

    // Fail closed if SDDL security descriptor cannot be constructed (never expose an unprotected pipe).
    if !sd_ok || sd.0.is_null() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "failed to construct SDDL security descriptor for Named Pipe",
        ));
    }

    let mut sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let res = unsafe {
        opts.create_with_security_attributes_raw(
            WINDOWS_NAMED_PIPE_PATH,
            (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
        )
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    res
}

#[cfg(windows)]
async fn handle_pipe_client(
    mut stream: tokio::net::windows::named_pipe::NamedPipeServer,
    tx: mpsc::UnboundedSender<IpcInbound>,
) {
    let mut len_buf = [0u8; 4];
    if stream.read_exact(&mut len_buf).await.is_err() {
        return;
    }
    let len = u32::from_ne_bytes(len_buf) as usize;
    if len == 0 || len > MAX_PIPE_FRAME {
        return;
    }

    let mut payload = vec![0u8; len];
    if stream.read_exact(&mut payload).await.is_err() {
        return;
    }

    let response = match serde_json::from_slice::<NmhRequest>(&payload) {
        Ok(NmhRequest::Ping) => NmhResponse::Pong {
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        Ok(NmhRequest::EnqueueUrl {
            url,
            headers,
            suggested_filename,
            page_title,
            mime_type,
            auto_start,
        }) => {
            let item = SniffedMediaItem {
                url,
                headers,
                suggested_filename,
                page_title,
                mime_type,
                size_hint: None,
                sub_dir: None,
            };
            let _ = tx.send(IpcInbound::Sniffed { item, auto_start });
            NmhResponse::Accepted {
                task_ids: vec![TaskId::new()],
                message: "已送交 TDM-RS".to_string(),
            }
        }
        Ok(NmhRequest::EnqueueBatch { items, auto_start }) => {
            if items.len() > MAX_IPC_BATCH_ITEMS {
                NmhResponse::Error {
                    message: format!("batch size exceeds maximum of {MAX_IPC_BATCH_ITEMS} items"),
                }
            } else {
                let count = items.len();
                let mut ids = Vec::with_capacity(count);
                for item in items {
                    ids.push(TaskId::new());
                    let _ = tx.send(IpcInbound::Sniffed { item, auto_start });
                }
                NmhResponse::Accepted {
                    task_ids: ids,
                    message: format!("已接收 {count} 個串流項目"),
                }
            }
        }
        Err(e) => NmhResponse::Error {
            message: format!("invalid request JSON: {e}"),
        },
    };

    if let Ok(resp_bytes) = serde_json::to_vec(&response)
        && let Ok(resp_len) = u32::try_from(resp_bytes.len())
    {
        let _ = stream.write_all(&resp_len.to_ne_bytes()).await;
        let _ = stream.write_all(&resp_bytes).await;
        let _ = stream.flush().await;
    }
}
