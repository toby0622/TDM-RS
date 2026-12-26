use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

use tdm_core::{NmhRequest, NmhResponse, TaskId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ServerOptions;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nmh_binary_relays_native_messaging_frame_over_named_pipe() {
    let pipe_name = format!(r"\\.\pipe\tdm_fast_nmh_test_{}", std::process::id());
    let server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe_name)
        .unwrap();

    let server_task = tokio::spawn(async move {
        server.connect().await.unwrap();
        let (mut r, mut w) = tokio::io::split(server);
        let mut len_buf = [0u8; 4];
        r.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_ne_bytes(len_buf) as usize;
        let mut payload = vec![0u8; len];
        r.read_exact(&mut payload).await.unwrap();

        let req: NmhRequest = serde_json::from_slice(&payload).unwrap();
        let NmhRequest::EnqueueUrl { url, headers, .. } = req else {
            panic!("expected EnqueueUrl");
        };
        assert_eq!(url, "https://example.com/stream.m3u8");
        assert_eq!(headers.get("cookie").map(String::as_str), Some("sid=123"));
        assert_eq!(
            headers.get("referer").map(String::as_str),
            Some("https://example.com/watch")
        );

        let resp = NmhResponse::Accepted {
            task_ids: vec![TaskId("tdm-test-1".to_string())],
            message: "queued".to_string(),
        };
        let resp_bytes = serde_json::to_vec(&resp).unwrap();
        let resp_len = (resp_bytes.len() as u32).to_ne_bytes();
        w.write_all(&resp_len).await.unwrap();
        w.write_all(&resp_bytes).await.unwrap();
        w.flush().await.unwrap();
    });

    let nmh_exe = env!("CARGO_BIN_EXE_tdm-nmh");
    let mut child = Command::new(nmh_exe)
        .arg("--pipe")
        .arg(&pipe_name)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let req = NmhRequest::EnqueueUrl {
        url: "https://example.com/stream.m3u8".to_string(),
        headers: HashMap::from([
            ("cookie".to_string(), "sid=123".to_string()),
            ("referer".to_string(), "https://example.com/watch".to_string()),
        ]),
        suggested_filename: Some("video.mp4".to_string()),
        page_title: Some("Test Video".to_string()),
        mime_type: Some("application/vnd.apple.mpegurl".to_string()),
        auto_start: true,
    };
    let json = serde_json::to_vec(&req).unwrap();
    let len_bytes = (json.len() as u32).to_ne_bytes();

    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&len_bytes).unwrap();
        stdin.write_all(&json).unwrap();
        stdin.flush().unwrap();
    }

    let mut stdout_bytes = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut stdout_bytes).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());

    assert!(stdout_bytes.len() > 4);
    let resp_len = u32::from_ne_bytes(stdout_bytes[..4].try_into().unwrap()) as usize;
    assert_eq!(stdout_bytes.len(), 4 + resp_len);
    let parsed: NmhResponse = serde_json::from_slice(&stdout_bytes[4..]).unwrap();
    assert!(
        matches!(parsed, NmhResponse::Accepted { .. }),
        "unexpected NMH response: {parsed:?}"
    );

    tokio::time::timeout(std::time::Duration::from_secs(3), server_task)
        .await
        .expect("pipe server timed out")
        .unwrap();
}
