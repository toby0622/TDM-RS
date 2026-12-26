use std::collections::HashMap;
use std::path::PathBuf;

use tdm_core::{
    BucketState, DownloadPlan, ExtractContext, ExtractionResult, MediaSource, MediaStream,
    MediaType, NmhRequest, NmhResponse, ProgressSnapshot, SniffedMediaItem, StreamProtocol,
    TaskConfig, TaskId, TaskStatus,
};
use url::Url;

#[test]
fn task_id_is_unique_and_sortable() {
    let a = TaskId::new();
    let b = TaskId::new();
    assert_ne!(a, b);
    assert!(a.0.starts_with("tdm-"));
    assert!(b.0.starts_with("tdm-"));
}

#[test]
fn download_plan_roundtrip_json_preserves_headers() {
    let mut headers = HashMap::new();
    headers.insert("referer".to_string(), "https://example.com/watch".to_string());
    headers.insert("cookie".to_string(), "SESSDATA=abc".to_string());

    let stream = MediaStream {
        id: "v-1080p".to_string(),
        label: "1080p AV1".to_string(),
        url: Url::parse("https://cdn.example.com/video.m4s").unwrap(),
        protocol: StreamProtocol::DashMpd,
        media_type: MediaType::VideoOnly,
        container: "mp4".to_string(),
        resolution: Some((1920, 1080)),
        fps: Some(60.0),
        bitrate_bps: Some(4_500_000),
        codecs: Some("av01.0.08M.08".to_string()),
        estimated_size: Some(123_456_789),
        headers,
        source: MediaSource::Direct {
            url: Url::parse("https://cdn.example.com/video.m4s").unwrap(),
            expected_size: Some(123_456_789),
            accept_ranges: Some(true),
        },
    };

    let plan = DownloadPlan::SingleFile {
        title: "Sample".to_string(),
        filename: "sample.mp4".to_string(),
        stream,
        config: TaskConfig {
            output_dir: PathBuf::from(r"C:\Users\TOBY\Downloads"),
            max_connections: 128,
            speed_limit_bps: None,
            proxy: None,
            retry_limit: 5,
        },
    };

    assert_eq!(plan.config().clamped_connections(), 64);

    let json = serde_json::to_string(&plan).unwrap();
    let decoded: DownloadPlan = serde_json::from_str(&json).unwrap();
    assert_eq!(plan, decoded);
}

#[test]
fn ipc_messages_roundtrip_json() {
    let req = NmhRequest::EnqueueUrl {
        url: "https://example.com/video.m3u8".to_string(),
        headers: HashMap::from([("user-agent".to_string(), "Mozilla/5.0".to_string())]),
        suggested_filename: Some("clip.mp4".to_string()),
        page_title: Some("Clip Title".to_string()),
        mime_type: Some("application/vnd.apple.mpegurl".to_string()),
        auto_start: true,
    };

    let raw = serde_json::to_string(&req).unwrap();
    let parsed: NmhRequest = serde_json::from_str(&raw).unwrap();
    assert_eq!(req, parsed);

    let resp = NmhResponse::Accepted {
        task_ids: vec![TaskId::new()],
        message: "queued".to_string(),
    };
    let raw_resp = serde_json::to_string(&resp).unwrap();
    let parsed_resp: NmhResponse = serde_json::from_str(&raw_resp).unwrap();
    assert_eq!(resp, parsed_resp);

    let batch = NmhRequest::EnqueueBatch {
        items: vec![SniffedMediaItem {
            url: "https://scontent.cdninstagram.com/v/t51.2885-15/sample.jpg".to_string(),
            headers: HashMap::new(),
            suggested_filename: Some("20261202_C9abc_01.jpg".to_string()),
            page_title: Some("@demo".to_string()),
            mime_type: Some("image/jpeg".to_string()),
            size_hint: None,
            sub_dir: Some("Instagram/demo".to_string()),
        }],
        auto_start: true,
    };
    let raw_batch = serde_json::to_string(&batch).unwrap();
    let parsed_batch: NmhRequest = serde_json::from_str(&raw_batch).unwrap();
    assert_eq!(batch, parsed_batch);
}

#[test]
fn extraction_and_progress_types_behave_as_expected() {
    let ctx = ExtractContext::default();
    assert!(ctx.headers.is_empty());

    let res = ExtractionResult::Playlist {
        title: "Playlist".to_string(),
        webpage_url: Url::parse("https://example.com/list").unwrap(),
        entries: vec![],
    };
    let json = serde_json::to_string(&res).unwrap();
    assert!(json.contains("Playlist"));

    assert!(!TaskStatus::Downloading.is_terminal());
    assert!(TaskStatus::Completed.is_terminal());
    assert_eq!(BucketState::from(2), BucketState::Done);

    let snap = ProgressSnapshot {
        task_id: TaskId::new(),
        title: "Test".to_string(),
        filename: "test.bin".to_string(),
        status: TaskStatus::Downloading,
        downloaded_bytes: 512,
        total_bytes: Some(1024),
        speed_bps: 256,
        eta_secs: Some(2),
        active_workers: 4,
        buckets: vec![BucketState::Done as u8; 64],
        output_path: None,
        error_message: None,
    };
    assert_eq!(snap.buckets.len(), 64);
}
