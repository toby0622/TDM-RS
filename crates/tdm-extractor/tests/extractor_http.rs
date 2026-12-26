use std::path::PathBuf;
use std::time::Instant;

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use tdm_core::{DownloadPlan, ExtractContext, ExtractionResult, MediaType, TaskConfig};
use tdm_extractor::js_sandbox::JsSandbox;
use tdm_extractor::{ExtractorRegistry, auto_select_best_plan};
use tokio::net::TcpListener;
use url::Url;

#[tokio::test]
async fn registry_probes_direct_html_hls_master_and_dash_end_to_end() {
    let app = Router::new()
        .route(
            "/download",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "application/octet-stream"),
                        (
                            header::CONTENT_DISPOSITION,
                            "attachment; filename*=UTF-8''model%20weights.bin",
                        ),
                        (header::ACCEPT_RANGES, "bytes"),
                    ],
                    vec![0u8; 4096],
                )
            })
            .head(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "application/octet-stream"),
                        (
                            header::CONTENT_DISPOSITION,
                            "attachment; filename*=UTF-8''model%20weights.bin",
                        ),
                        (header::CONTENT_LENGTH, "4096"),
                        (header::ACCEPT_RANGES, "bytes"),
                    ],
                    "",
                )
            }),
        )
        .route(
            "/watch",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    r#"<html><head><title>Demo Page</title></head><body><video src="/hls/master.m3u8"></video></body></html>"#,
                )
            }),
        )
        .route(
            "/hls/master.m3u8",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Main\",URI=\"/hls/audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080,AUDIO=\"aac\"\n/hls/video.m3u8\n",
                )
            }),
        )
        .route(
            "/hls/video.m3u8",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\n/seg0.ts\n#EXT-X-ENDLIST\n",
                )
            }),
        )
        .route(
            "/hls/audio.m3u8",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\n/aseg0.aac\n#EXT-X-ENDLIST\n",
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let tmp = std::env::temp_dir().join("tdm-extractor-empty-js");
    let reg = ExtractorRegistry::with_defaults(Some(tmp));
    let ctx = ExtractContext::default();
    let cfg = TaskConfig {
        output_dir: PathBuf::from("."),
        max_connections: 8,
        speed_limit_bps: None,
        proxy: None,
        retry_limit: 3,
    };

    // 1. Direct file probe with Content-Disposition filename*=UTF-8''...
    let direct_res = reg
        .extract(&Url::parse(&format!("http://{addr}/download")).unwrap(), &ctx)
        .await
        .unwrap();
    let ExtractionResult::Single {
        suggested_filename,
        streams,
        ..
    } = &direct_res
    else {
        panic!("expected single");
    };
    assert_eq!(suggested_filename.as_deref(), Some("model weights.bin"));
    assert_eq!(streams[0].estimated_size, Some(4096));

    // 2. HTML page -> embedded master.m3u8 -> video + audio split plan
    let html_res = reg
        .extract(&Url::parse(&format!("http://{addr}/watch")).unwrap(), &ctx)
        .await
        .unwrap();
    let plan = auto_select_best_plan(&html_res, cfg, "mp4").unwrap();
    match plan {
        DownloadPlan::SplitDash {
            filename,
            video,
            audio,
            ..
        } => {
            assert_eq!(filename, "Demo Page.mp4");
            assert_eq!(video.media_type, MediaType::VideoOnly);
            assert_eq!(audio.media_type, MediaType::AudioOnly);
        }
        other => panic!("expected SplitDash, got {other:?}"),
    }
    let _ = axum::http::StatusCode::OK.into_response();
}

#[tokio::test]
async fn boa_cached_decipher_completes_under_10ms() {
    let sandbox = JsSandbox::new();
    let setup = r#"
        function nTransform(s) {
            var a = s.split("");
            a.reverse();
            return a.join("");
        }
    "#
    .to_string();

    // Warm up cache
    let _ = sandbox
        .eval_string(
            Some("bench".to_string()),
            setup,
            r#"nTransform("warmup123")"#.to_string(),
        )
        .await
        .unwrap();

    let t0 = Instant::now();
    for _ in 0..10 {
        let out = sandbox
            .eval_string(
                Some("bench".to_string()),
                String::new(),
                r#"nTransform("abcdefghijk")"#.to_string(),
            )
            .await
            .unwrap();
        assert_eq!(out, "kjihgfedcba");
    }
    let avg = t0.elapsed() / 10;
    assert!(
        avg.as_millis() < 10,
        "expected cached boa_engine eval < 10ms, got {avg:?}"
    );
}
