mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tdm_core::{
    AesKeyInfo, AesMethod, DownloadPlan, EngineError, MediaSource, MediaStream, MediaType, Muxer,
    ProgressSink, ProgressSnapshot, SegmentSpec, StreamProtocol, TaskConfig, TaskId, TaskStatus,
};
use tdm_engine::hls_runner::seg_staging_dir;
use tdm_engine::{DownloadEngine, part_path_for, suffixed_part_path};
use tokio::sync::Notify;
use url::Url;

use common::{
    ChaosConfig, ChaosServer, expected_hls_sha256, expected_sha256, file_sha256,
};

struct RecordingSink {
    done: Notify,
    terminal_status: std::sync::Mutex<Option<TaskStatus>>,
    error_msg: std::sync::Mutex<Option<String>>,
    latest_bytes: AtomicU64,
    saw_active_buckets: AtomicBool,
    downloading_history: std::sync::Mutex<Vec<u64>>,
}

impl RecordingSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Notify::new(),
            terminal_status: std::sync::Mutex::new(None),
            error_msg: std::sync::Mutex::new(None),
            latest_bytes: AtomicU64::new(0),
            saw_active_buckets: AtomicBool::new(false),
            downloading_history: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn history(&self) -> Vec<u64> {
        self.downloading_history.lock().unwrap().clone()
    }

    async fn wait_terminal(&self, timeout_secs: u64) -> TaskStatus {
        tokio::time::timeout(Duration::from_secs(timeout_secs), async {
            loop {
                if let Some(st) = *self.terminal_status.lock().unwrap() {
                    return st;
                }
                self.done.notified().await;
            }
        })
        .await
        .expect("timed out waiting for download task to reach terminal state")
    }
}

impl ProgressSink for RecordingSink {
    fn on_progress(&self, snapshot: ProgressSnapshot) {
        self.latest_bytes
            .store(snapshot.downloaded_bytes, Ordering::Relaxed);
        if snapshot.status == TaskStatus::Downloading {
            self.downloading_history
                .lock()
                .unwrap()
                .push(snapshot.downloaded_bytes);
        }
        if snapshot.buckets.len() == 64 {
            self.saw_active_buckets.store(true, Ordering::Relaxed);
        }
        if snapshot.status.is_terminal() || snapshot.status == TaskStatus::Paused {
            *self.terminal_status.lock().unwrap() = Some(snapshot.status);
            *self.error_msg.lock().unwrap() = snapshot.error_message;
            self.done.notify_waiters();
        }
    }
}

fn direct_plan(
    url: &str,
    out_dir: &Path,
    filename: &str,
    max_connections: u16,
    headers: HashMap<String, String>,
) -> DownloadPlan {
    let parsed = Url::parse(url).unwrap();
    DownloadPlan::SingleFile {
        title: filename.to_string(),
        filename: filename.to_string(),
        stream: MediaStream {
            id: "direct".to_string(),
            label: "Direct".to_string(),
            url: parsed.clone(),
            protocol: StreamProtocol::DirectHttp,
            media_type: MediaType::Unknown,
            container: "bin".to_string(),
            resolution: None,
            fps: None,
            bitrate_bps: None,
            codecs: None,
            estimated_size: None,
            headers,
            source: MediaSource::Direct {
                url: parsed,
                expected_size: None,
                accept_ranges: None,
            },
        },
        config: TaskConfig {
            output_dir: out_dir.to_path_buf(),
            max_connections,
            speed_limit_bps: None,
            proxy: None,
            retry_limit: 16,
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn chaos_20_percent_rst_with_64_workers_matches_sha256() {
    let cfg = ChaosConfig {
        total_size: 24 * 1024 * 1024 + 777,
        rst_probability: 0.20,
        rst_after_bytes: 32 * 1024,
        rate_limit_429_every_n: Some(11),
        transient_503_every_n: Some(17),
        required_header: Some(("referer".to_string(), "https://chaos.test/watch".to_string())),
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.redb");
    let out_dir = tmp.path().join("downloads");
    let engine = DownloadEngine::new(&db, None).unwrap();

    let headers = HashMap::from([("referer".to_string(), "https://chaos.test/watch".to_string())]);
    let plan = direct_plan(&server.range_url(), &out_dir, "chaos_24m.bin", 64, headers);

    let sink = RecordingSink::new();
    let id = engine.enqueue(plan, sink.clone()).await.unwrap();
    let status = sink.wait_terminal(30).await;
    assert_eq!(
        status,
        TaskStatus::Completed,
        "failed: {:?}",
        sink.error_msg.lock().unwrap()
    );
    assert!(sink.saw_active_buckets.load(Ordering::Relaxed));
    assert!(
        server.metrics().rst_injected.load(Ordering::Relaxed) > 0,
        "expected chaos RST injections to trigger"
    );

    let rec = engine
        .list_tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(
        file_sha256(&rec.output_path),
        expected_sha256(cfg.seed, cfg.total_size)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throttled_slow_connection_is_stolen_by_fast_workers() {
    // Connection #1 is capped at 16 KB/s on a 4 MiB file (would take 256s alone!).
    // With 8 workers stealing tails, the whole file finishes in < 5s.
    let cfg = ChaosConfig {
        total_size: 4 * 1024 * 1024,
        slow_first_n_requests: 1,
        slow_bps: 16 * 1024,
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let engine = DownloadEngine::new(&tmp.path().join("state.redb"), None).unwrap();

    let started = Instant::now();
    let sink = RecordingSink::new();
    let plan = direct_plan(&server.range_url(), tmp.path(), "steal.bin", 8, HashMap::new());
    let id = engine.enqueue(plan, sink.clone()).await.unwrap();

    let status = sink.wait_terminal(10).await;
    assert_eq!(status, TaskStatus::Completed);
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "work stealing failed to bypass slow worker: {:?}",
        started.elapsed()
    );

    let rec = engine
        .list_tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(
        file_sha256(&rec.output_path),
        expected_sha256(cfg.seed, cfg.total_size)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fallback_handles_no_range_and_unknown_length() {
    let cfg = ChaosConfig {
        total_size: 768 * 1024 + 33,
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let engine = DownloadEngine::new(&tmp.path().join("state.redb"), None).unwrap();

    for (name, url) in [
        ("no_range.bin", server.no_range_url()),
        ("no_length.bin", server.no_length_url()),
    ] {
        let sink = RecordingSink::new();
        let plan = direct_plan(&url, tmp.path(), name, 16, HashMap::new());
        let id = engine.enqueue(plan, sink.clone()).await.unwrap();
        assert_eq!(sink.wait_terminal(15).await, TaskStatus::Completed);
        let rec = engine
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap();
        assert_eq!(
            file_sha256(&rec.output_path),
            expected_sha256(cfg.seed, cfg.total_size)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_reopen_redb_and_resume_completes_with_exact_sha256() {
    let cfg = ChaosConfig {
        total_size: 4 * 1024 * 1024,
        slow_first_n_requests: 8,
        slow_bps: 300 * 1024,
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("resume.redb");

    let task_id: TaskId;
    {
        let engine = DownloadEngine::new(&db_path, None).unwrap();
        let sink = RecordingSink::new();
        let plan = direct_plan(&server.range_url(), tmp.path(), "resume.bin", 4, HashMap::new());
        task_id = engine.enqueue(plan, sink.clone()).await.unwrap();

        // Wait until some blocks have been committed before pausing.
        let deadline = Instant::now() + Duration::from_secs(5);
        while sink.latest_bytes.load(Ordering::Relaxed) < 256 * 1024 {
            assert!(Instant::now() < deadline, "never made progress before pause");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        engine.pause(&task_id).await.unwrap();
        let st = sink.wait_terminal(5).await;
        assert_eq!(st, TaskStatus::Paused);
    }

    // Reopen redb from scratch on a brand-new DownloadEngine instance and resume.
    let engine2 = DownloadEngine::new(&db_path, None).unwrap();
    let tasks = engine2.list_tasks().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].status, TaskStatus::Paused);

    let sink2 = RecordingSink::new();
    engine2.resume(&task_id, sink2.clone()).await.unwrap();
    let final_st = sink2.wait_terminal(20).await;
    assert_eq!(final_st, TaskStatus::Completed);

    let rec = engine2.list_tasks().unwrap().into_iter().next().unwrap();
    assert_eq!(
        file_sha256(&rec.output_path),
        expected_sha256(cfg.seed, cfg.total_size)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hls_aes128_segmented_stream_decrypts_and_assembles_cleanly() {
    let cfg = ChaosConfig {
        hls_init_size: 2048,
        hls_segment_count: 10,
        hls_segment_size: 40 * 1024,
        transient_503_every_n: Some(4),
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let engine = DownloadEngine::new(&tmp.path().join("hls.redb"), None).unwrap();

    let key_uri = Url::parse(&format!("{}/hls/key.bin", server.base_url)).unwrap();
    let init_url = Url::parse(&format!("{}/hls/init.mp4", server.base_url)).unwrap();
    let segments = (0..cfg.hls_segment_count)
        .map(|i| SegmentSpec {
            index: i as u64,
            url: Url::parse(&format!("{}/hls/seg/{i}", server.base_url)).unwrap(),
            byte_range: None,
            duration_secs: Some(4.0),
            aes_key: Some(AesKeyInfo {
                method: AesMethod::Aes128,
                key_uri: key_uri.clone(),
                iv: Some(cfg.hls_aes_iv),
            }),
        })
        .collect();

    let master_url = Url::parse(&server.hls_video_url()).unwrap();
    let plan = DownloadPlan::SingleFile {
        title: "HLS Test".to_string(),
        filename: "video.mp4".to_string(),
        stream: MediaStream {
            id: "hls-v".to_string(),
            label: "1080p".to_string(),
            url: master_url,
            protocol: StreamProtocol::HlsM3u8,
            media_type: MediaType::Muxed,
            container: "mp4".to_string(),
            resolution: Some((1920, 1080)),
            fps: Some(30.0),
            bitrate_bps: None,
            codecs: None,
            estimated_size: None,
            headers: HashMap::new(),
            source: MediaSource::Segmented {
                init_segment: Some(SegmentSpec {
                    index: 0,
                    url: init_url,
                    byte_range: None,
                    duration_secs: None,
                    aes_key: None,
                }),
                segments,
                is_live: false,
            },
        },
        config: TaskConfig {
            output_dir: tmp.path().to_path_buf(),
            max_connections: 8,
            speed_limit_bps: None,
            proxy: None,
            retry_limit: 8,
        },
    };

    let sink = RecordingSink::new();
    let id = engine.enqueue(plan, sink.clone()).await.unwrap();
    assert_eq!(sink.wait_terminal(15).await, TaskStatus::Completed);

    let rec = engine
        .list_tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(file_sha256(&rec.output_path), expected_hls_sha256(&cfg));
    assert!(!seg_staging_dir(&part_path_for(&rec.output_path)).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hls_aes128_pause_reopen_redb_and_resume_skips_completed_segments() {
    let cfg = ChaosConfig {
        hls_init_size: 2048,
        hls_segment_count: 14,
        hls_segment_size: 32 * 1024,
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("hls_resume.redb");

    let key_uri = Url::parse(&format!("{}/hls/key.bin", server.base_url)).unwrap();
    let init_url = Url::parse(&format!("{}/hls/init.mp4", server.base_url)).unwrap();
    let segments: Vec<SegmentSpec> = (0..cfg.hls_segment_count)
        .map(|i| SegmentSpec {
            index: i as u64,
            url: Url::parse(&format!("{}/hls/seg/{i}", server.base_url)).unwrap(),
            byte_range: None,
            duration_secs: Some(4.0),
            aes_key: Some(AesKeyInfo {
                method: AesMethod::Aes128,
                key_uri: key_uri.clone(),
                iv: Some(cfg.hls_aes_iv),
            }),
        })
        .collect();

    let master_url = Url::parse(&server.hls_video_url()).unwrap();
    let plan = DownloadPlan::SingleFile {
        title: "HLS Resume Test".to_string(),
        filename: "resumed_hls.mp4".to_string(),
        stream: MediaStream {
            id: "hls-resume".to_string(),
            label: "1080p".to_string(),
            url: master_url,
            protocol: StreamProtocol::HlsM3u8,
            media_type: MediaType::Muxed,
            container: "mp4".to_string(),
            resolution: Some((1920, 1080)),
            fps: Some(30.0),
            bitrate_bps: None,
            codecs: None,
            estimated_size: None,
            headers: HashMap::new(),
            source: MediaSource::Segmented {
                init_segment: Some(SegmentSpec {
                    index: 0,
                    url: init_url,
                    byte_range: None,
                    duration_secs: None,
                    aes_key: None,
                }),
                segments,
                is_live: false,
            },
        },
        config: TaskConfig {
            output_dir: tmp.path().to_path_buf(),
            max_connections: 2,
            speed_limit_bps: Some(128 * 1024),
            proxy: None,
            retry_limit: 4,
        },
    };

    let task_id;
    let output_path;
    {
        let engine = DownloadEngine::new(&db_path, None).unwrap();
        let sink = RecordingSink::new();
        let (id, out) = engine.enqueue_with_path(plan, sink.clone()).await.unwrap();
        task_id = id;
        output_path = out;

        // Wait until several segments have been atomically staged to disk.
        let deadline = Instant::now() + Duration::from_secs(10);
        while sink.latest_bytes.load(Ordering::Relaxed) < 96 * 1024 {
            assert!(Instant::now() < deadline, "timed out waiting for HLS progress");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        engine.pause(&task_id).await.unwrap();
        assert_eq!(sink.wait_terminal(8).await, TaskStatus::Paused);
    }

    let stage_dir = seg_staging_dir(&part_path_for(&output_path));
    assert!(stage_dir.is_dir(), "HLS staging directory should persist across pause");
    let staged_bins_before = std::fs::read_dir(&stage_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("bin"))
        .count();
    assert!(
        staged_bins_before >= 2,
        "expected at least 2 staged .bin segments before resume, got {staged_bins_before}"
    );
    let reqs_before_resume = server.metrics().total_requests.load(Ordering::Relaxed);

    // Reopen redb from scratch on a brand-new DownloadEngine instance and resume.
    let engine2 = DownloadEngine::new(&db_path, None).unwrap();
    let tasks = engine2.list_tasks().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].status, TaskStatus::Paused);
    assert!(
        tasks[0].downloaded_bytes > 0,
        "persisted HLS downloaded_bytes estimate should reflect staged .bin files"
    );

    let sink2 = RecordingSink::new();
    engine2.resume(&task_id, sink2.clone()).await.unwrap();
    assert_eq!(sink2.wait_terminal(20).await, TaskStatus::Completed);

    let reqs_during_resume =
        server.metrics().total_requests.load(Ordering::Relaxed) - reqs_before_resume;
    let total_segs = cfg.hls_segment_count + 1; // init + media segments
    // Resume should fetch only remaining unverified segments (+ 1 AES key fetch), never re-downloading staged segments.
    assert!(
        reqs_during_resume <= (total_segs - staged_bins_before + 1) as u64,
        "resume re-downloaded already-staged segments: reqs_during_resume={reqs_during_resume}, total_segs={total_segs}, staged_before={staged_bins_before}"
    );

    assert_eq!(file_sha256(&output_path), expected_hls_sha256(&cfg));
    assert!(
        !stage_dir.exists(),
        "staging directory must be deleted after final assembly"
    );
}

struct MockConcatMuxer {
    called: AtomicBool,
}

#[async_trait]
impl Muxer for MockConcatMuxer {
    async fn is_available(&self) -> bool {
        true
    }

    async fn mux(
        &self,
        video_path: &Path,
        audio_path: &Path,
        output_path: &Path,
        _container: &str,
    ) -> Result<(), EngineError> {
        self.called.store(true, Ordering::SeqCst);
        let mut out = std::fs::read(video_path)?;
        out.extend_from_slice(&std::fs::read(audio_path)?);
        std::fs::write(output_path, out)?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn split_dash_invokes_muxer_and_cleans_part_files() {
    let cfg = ChaosConfig {
        total_size: 512 * 1024,
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let muxer = Arc::new(MockConcatMuxer {
        called: AtomicBool::new(false),
    });
    let engine = DownloadEngine::with_muxer(&tmp.path().join("dash.redb"), muxer.clone()).unwrap();

    let url = Url::parse(&server.range_url()).unwrap();
    let make_stream = |id: &str, mt: MediaType| MediaStream {
        id: id.to_string(),
        label: id.to_string(),
        url: url.clone(),
        protocol: StreamProtocol::DashMpd,
        media_type: mt,
        container: "mp4".to_string(),
        resolution: None,
        fps: None,
        bitrate_bps: None,
        codecs: None,
        estimated_size: Some(cfg.total_size),
        headers: HashMap::new(),
        source: MediaSource::Direct {
            url: url.clone(),
            expected_size: Some(cfg.total_size),
            accept_ranges: Some(true),
        },
    };

    let plan = DownloadPlan::SplitDash {
        title: "SplitDash".to_string(),
        filename: "merged.mp4".to_string(),
        video: make_stream("v", MediaType::VideoOnly),
        audio: make_stream("a", MediaType::AudioOnly),
        target_container: "mp4".to_string(),
        config: TaskConfig {
            output_dir: tmp.path().to_path_buf(),
            max_connections: 6,
            speed_limit_bps: None,
            proxy: None,
            retry_limit: 4,
        },
    };

    let sink = RecordingSink::new();
    let id = engine.enqueue(plan, sink.clone()).await.unwrap();
    assert_eq!(sink.wait_terminal(15).await, TaskStatus::Completed);
    assert!(muxer.called.load(Ordering::SeqCst));
    assert!(sink.saw_active_buckets.load(Ordering::Relaxed));

    let history = sink.history();
    assert!(
        history.windows(2).all(|w| w[0] <= w[1]),
        "SplitDash combined progress must be monotonically non-decreasing, got {history:?}"
    );

    let rec = engine
        .list_tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(std::fs::metadata(&rec.output_path).unwrap().len(), cfg.total_size * 2);
    assert!(!suffixed_part_path(&rec.output_path, ".video.tdm.part").exists());
    assert!(!suffixed_part_path(&rec.output_path, ".audio.tdm.part").exists());
    assert!(!seg_staging_dir(&suffixed_part_path(&rec.output_path, ".video.tdm.part")).exists());
    assert!(!seg_staging_dir(&suffixed_part_path(&rec.output_path, ".audio.tdm.part")).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_downloading_task_normalizes_to_paused_on_reopen() {
    let cfg = ChaosConfig {
        total_size: 256 * 1024,
        ..Default::default()
    };
    let server = ChaosServer::start(cfg.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("crash_recovery.redb");

    {
        let store = tdm_engine::PersistenceStore::open(&db_path).unwrap();
        let id = TaskId::new();
        let plan = direct_plan(&server.range_url(), tmp.path(), "crash.bin", 4, HashMap::new());
        let rec = tdm_core::TaskRecord {
            id: id.clone(),
            plan,
            status: TaskStatus::Downloading,
            downloaded_bytes: 0,
            total_bytes: Some(cfg.total_size),
            created_at_ms: 1,
            updated_at_ms: 1,
            output_path: tmp.path().join("crash.bin"),
            error_message: None,
        };
        store.save_task(&rec).unwrap();
    }

    let engine = DownloadEngine::new(&db_path, None).unwrap();
    let tasks = engine.list_tasks().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].status, TaskStatus::Paused);

    let sink = RecordingSink::new();
    engine.resume(&tasks[0].id, sink.clone()).await.unwrap();
    assert_eq!(sink.wait_terminal(10).await, TaskStatus::Completed);
    assert_eq!(
        file_sha256(&tasks[0].output_path),
        expected_sha256(cfg.seed, cfg.total_size)
    );
}
