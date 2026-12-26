use std::time::Duration;

use tdm_core::{NmhRequest, NmhResponse, SniffedMediaItem, WINDOWS_NAMED_PIPE_PATH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

const MAX_PIPE_FRAME: usize = 16 * 1024 * 1024;
const MAX_IPC_BATCH_ITEMS: usize = 1000;
const PIPE_IO_TIMEOUT: Duration = Duration::from_secs(12);
const IPC_REPLY_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug)]
pub enum IpcInbound {
    EnqueueOne {
        item: SniffedMediaItem,
        auto_start: bool,
        reply: oneshot::Sender<NmhResponse>,
    },
    EnqueueBatch {
        items: Vec<SniffedMediaItem>,
        auto_start: bool,
        reply: oneshot::Sender<NmhResponse>,
    },
}

/// Correlates a validated Native Messaging request with the desktop engine via a `oneshot`
/// reply channel so `NmhResponse::Accepted.task_ids` always contains genuine engine-created
/// `TaskId`s (never fabricated throwaway UUIDs).
pub async fn dispatch_nmh_request(
    req: NmhRequest,
    tx: &mpsc::UnboundedSender<IpcInbound>,
) -> NmhResponse {
    match req {
        NmhRequest::Ping => NmhResponse::Pong {
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        NmhRequest::EnqueueUrl {
            url,
            headers,
            suggested_filename,
            page_title,
            mime_type,
            auto_start,
        } => {
            let item = SniffedMediaItem {
                url,
                headers,
                suggested_filename,
                page_title,
                mime_type,
                size_hint: None,
                sub_dir: None,
            };
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(IpcInbound::EnqueueOne {
                    item,
                    auto_start,
                    reply: reply_tx,
                })
                .is_err()
            {
                return NmhResponse::Error {
                    message: "TDM-RS IPC 佇列已關閉".to_string(),
                };
            }
            await_ipc_reply(reply_rx).await
        }
        NmhRequest::EnqueueBatch { items, auto_start } => {
            if items.len() > MAX_IPC_BATCH_ITEMS {
                return NmhResponse::Error {
                    message: format!("batch size exceeds maximum of {MAX_IPC_BATCH_ITEMS} items"),
                };
            }
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(IpcInbound::EnqueueBatch {
                    items,
                    auto_start,
                    reply: reply_tx,
                })
                .is_err()
            {
                return NmhResponse::Error {
                    message: "TDM-RS IPC 佇列已關閉".to_string(),
                };
            }
            await_ipc_reply(reply_rx).await
        }
    }
}

async fn await_ipc_reply(reply_rx: oneshot::Receiver<NmhResponse>) -> NmhResponse {
    match tokio::time::timeout(IPC_REPLY_TIMEOUT, reply_rx).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(_)) => NmhResponse::Error {
            message: "TDM-RS 未回傳任務確認結果".to_string(),
        },
        Err(_) => NmhResponse::Error {
            message: "TDM-RS 處理 IPC 請求逾時".to_string(),
        },
    }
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
        Ok(req) => dispatch_nmh_request(req, &tx).await,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tdm_core::TaskId;

    #[tokio::test]
    async fn dispatch_correlates_real_task_id_over_oneshot() {
        let (tx, mut rx) = mpsc::unbounded_channel::<IpcInbound>();
        let expected_id = TaskId("real-engine-id-42".to_string());
        let expected_clone = expected_id.clone();

        let consumer = tokio::spawn(async move {
            let msg = rx.recv().await.expect("expected EnqueueOne");
            match msg {
                IpcInbound::EnqueueOne {
                    item,
                    auto_start,
                    reply,
                } => {
                    assert_eq!(item.url, "https://example.com/archive.zip");
                    assert!(auto_start);
                    let _ = reply.send(NmhResponse::Accepted {
                        task_ids: vec![expected_clone],
                        message: "ok".to_string(),
                    });
                }
                _ => panic!("unexpected variant"),
            }
        });

        let resp = dispatch_nmh_request(
            NmhRequest::EnqueueUrl {
                url: "https://example.com/archive.zip".to_string(),
                headers: HashMap::new(),
                suggested_filename: Some("archive.zip".to_string()),
                page_title: None,
                mime_type: Some("application/zip".to_string()),
                auto_start: true,
            },
            &tx,
        )
        .await;
        consumer.await.unwrap();

        match resp {
            NmhResponse::Accepted { task_ids, .. } => {
                assert_eq!(task_ids, vec![expected_id]);
            }
            other => panic!("expected Accepted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_returns_error_when_receiver_drops_without_replying() {
        let (tx, mut rx) = mpsc::unbounded_channel::<IpcInbound>();
        let consumer = tokio::spawn(async move {
            let _msg = rx.recv().await;
            // Drop reply sender without replying.
        });

        let resp = dispatch_nmh_request(
            NmhRequest::EnqueueBatch {
                items: vec![],
                auto_start: true,
            },
            &tx,
        )
        .await;
        consumer.await.unwrap();

        assert!(matches!(resp, NmhResponse::Error { .. }));
    }

    #[tokio::test]
    async fn dispatch_rejects_oversized_batch_before_queuing() {
        let (tx, mut rx) = mpsc::unbounded_channel::<IpcInbound>();
        let items = (0..=MAX_IPC_BATCH_ITEMS)
            .map(|i| SniffedMediaItem {
                url: format!("https://example.com/{i}.bin"),
                headers: HashMap::new(),
                suggested_filename: None,
                page_title: None,
                mime_type: None,
                size_hint: None,
                sub_dir: None,
            })
            .collect();

        let resp = dispatch_nmh_request(
            NmhRequest::EnqueueBatch {
                items,
                auto_start: true,
            },
            &tx,
        )
        .await;

        assert!(matches!(resp, NmhResponse::Error { .. }));
        assert!(rx.try_recv().is_err());
    }
}
