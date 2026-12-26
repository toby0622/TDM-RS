#![allow(dead_code)]

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use aes::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use futures_util::Stream;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

#[derive(Debug, Clone)]
pub struct ChaosConfig {
    pub total_size: u64,
    pub rst_probability: f64,
    pub rst_after_bytes: usize,
    pub slow_first_n_requests: u64,
    pub slow_bps: u64,
    pub rate_limit_429_every_n: Option<u64>,
    pub transient_503_every_n: Option<u64>,
    pub required_header: Option<(String, String)>,
    pub hls_init_size: usize,
    pub hls_segment_count: usize,
    pub hls_segment_size: usize,
    pub hls_aes_key: [u8; 16],
    pub hls_aes_iv: [u8; 16],
    pub seed: u64,
}

impl Default for ChaosConfig {
    fn default() -> Self {
        Self {
            total_size: 4 * 1024 * 1024,
            rst_probability: 0.0,
            rst_after_bytes: 24 * 1024,
            slow_first_n_requests: 0,
            slow_bps: 40 * 1024,
            rate_limit_429_every_n: None,
            transient_503_every_n: None,
            required_header: None,
            hls_init_size: 1024,
            hls_segment_count: 8,
            hls_segment_size: 32 * 1024,
            hls_aes_key: *b"TDMFAST_KEY_128!",
            hls_aes_iv: [
                0x10, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
                0xff, 0x01,
            ],
            seed: 0x5EED_CAFE_BABE_1234,
        }
    }
}

#[derive(Debug, Default)]
pub struct ChaosMetrics {
    pub total_requests: AtomicU64,
    pub rst_injected: AtomicU64,
    pub status_429_injected: AtomicU64,
    pub status_503_injected: AtomicU64,
    pub bytes_sent: AtomicU64,
}

struct AppState {
    cfg: ChaosConfig,
    metrics: ChaosMetrics,
}

pub struct ChaosServer {
    pub addr: SocketAddr,
    pub base_url: String,
    state: Arc<AppState>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl ChaosServer {
    pub async fn start(cfg: ChaosConfig) -> Self {
        let state = Arc::new(AppState {
            cfg,
            metrics: ChaosMetrics::default(),
        });

        let app = Router::new()
            .route("/range", get(handle_range).head(handle_range))
            .route("/no-range", get(handle_no_range).head(handle_no_range))
            .route("/no-length", get(handle_no_length))
            .route("/hls/master.m3u8", get(handle_hls_master))
            .route("/hls/video.m3u8", get(handle_hls_video_m3u8))
            .route("/hls/audio.m3u8", get(handle_hls_audio_m3u8))
            .route("/hls/key.bin", get(handle_hls_key))
            .route("/hls/init.mp4", get(handle_hls_init))
            .route("/hls/seg/{idx}", get(handle_hls_segment))
            .route("/hls/audio_seg/{idx}", get(handle_hls_audio_segment))
            .route("/dash/manifest.mpd", get(handle_dash_mpd))
            .with_state(Arc::clone(&state));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel::<()>();

        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });

        Self {
            addr,
            base_url: format!("http://{addr}"),
            state,
            shutdown_tx: Some(tx),
        }
    }

    pub fn metrics(&self) -> &ChaosMetrics {
        &self.state.metrics
    }

    pub fn range_url(&self) -> String {
        format!("{}/range", self.base_url)
    }

    pub fn no_range_url(&self) -> String {
        format!("{}/no-range", self.base_url)
    }

    pub fn no_length_url(&self) -> String {
        format!("{}/no-length", self.base_url)
    }

    pub fn hls_master_url(&self) -> String {
        format!("{}/hls/master.m3u8", self.base_url)
    }

    pub fn hls_video_url(&self) -> String {
        format!("{}/hls/video.m3u8", self.base_url)
    }

    pub fn dash_mpd_url(&self) -> String {
        format!("{}/dash/manifest.mpd", self.base_url)
    }
}

impl Drop for ChaosServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Fast deterministic SplitMix64 mixer keyed by 8-byte word index.
#[inline]
fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Generates deterministic content for `[offset, offset + out.len())`.
pub fn fill_deterministic_bytes(seed: u64, offset: u64, out: &mut [u8]) {
    let mut pos = offset;
    let mut idx = 0;
    while idx < out.len() {
        let word_idx = pos / 8;
        let word = mix64(seed ^ word_idx).to_le_bytes();
        let word_off = (pos % 8) as usize;
        let copy_len = (8 - word_off).min(out.len() - idx);
        out[idx..idx + copy_len].copy_from_slice(&word[word_off..word_off + copy_len]);
        pos += copy_len as u64;
        idx += copy_len;
    }
}

/// Computes ground-truth SHA-256 hex digest for `total_size` deterministic bytes in O(1) RAM.
pub fn expected_sha256(seed: u64, total_size: u64) -> String {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut offset = 0u64;
    while offset < total_size {
        let len = (total_size - offset).min(buf.len() as u64) as usize;
        fill_deterministic_bytes(seed, offset, &mut buf[..len]);
        hasher.update(&buf[..len]);
        offset += len as u64;
    }
    hex::encode(hasher.finalize())
}

/// Computes SHA-256 hex digest of a file on disk.
pub fn file_sha256(path: &Path) -> String {
    use std::io::Read;
    let mut file = std::fs::File::open(path).unwrap();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    hex::encode(hasher.finalize())
}

/// Computes expected SHA-256 for concatenated HLS `init + seg[0..count]`.
pub fn expected_hls_sha256(cfg: &ChaosConfig) -> String {
    let total = cfg.hls_init_size as u64 + (cfg.hls_segment_count * cfg.hls_segment_size) as u64;
    expected_sha256(cfg.seed ^ 0xA115_0001, total)
}

fn check_auth(cfg: &ChaosConfig, headers: &HeaderMap) -> bool {
    let Some((key, expected)) = &cfg.required_header else {
        return true;
    };
    headers
        .get(key.as_str())
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == expected)
}

fn parse_range_header(headers: &HeaderMap, total: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(val) = headers.get(header::RANGE) else {
        return Ok(None);
    };
    let s = val.to_str().map_err(|_| ())?;
    let spec = s.strip_prefix("bytes=").ok_or(())?;
    let (start_s, end_s) = spec.split_once('-').ok_or(())?;
    if start_s.is_empty() {
        return Err(());
    }
    let start: u64 = start_s.parse().map_err(|_| ())?;
    if total == 0 || start >= total {
        return Err(());
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().map_err(|_| ())?.min(total - 1)
    };
    if end < start {
        return Err(());
    }
    Ok(Some((start, end)))
}

struct ChaosByteStream {
    seed: u64,
    cursor: u64,
    end_inclusive: u64,
    bytes_emitted: usize,
    rst_at_bytes: Option<usize>,
    slow_bps: Option<u64>,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    metrics: Arc<AppState>,
}

impl Stream for ChaosByteStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(sleep) = self.sleep.as_mut() {
            match sleep.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(()) => self.sleep = None,
            }
        }

        if self.cursor > self.end_inclusive {
            return Poll::Ready(None);
        }

        if let Some(limit) = self.rst_at_bytes
            && self.bytes_emitted >= limit
        {
            self.metrics
                .metrics
                .rst_injected
                .fetch_add(1, Ordering::Relaxed);
            self.rst_at_bytes = None;
            return Poll::Ready(Some(Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "injected chaos RST",
            ))));
        }

        const CHUNK: u64 = 16 * 1024;
        let remaining = self.end_inclusive - self.cursor + 1;
        let to_send = remaining.min(CHUNK) as usize;
        let mut buf = vec![0u8; to_send];
        fill_deterministic_bytes(self.seed, self.cursor, &mut buf);

        self.cursor += to_send as u64;
        self.bytes_emitted += to_send;
        self.metrics
            .metrics
            .bytes_sent
            .fetch_add(to_send as u64, Ordering::Relaxed);

        if let Some(bps) = self.slow_bps
            && bps > 0
        {
            let delay_ms = (to_send as u64 * 1000 / bps).max(1);
            self.sleep = Some(Box::pin(tokio::time::sleep(Duration::from_millis(delay_ms))));
        }

        Poll::Ready(Some(Ok(Bytes::from(buf))))
    }
}

fn should_inject_rst(cfg: &ChaosConfig, req_num: u64) -> bool {
    if cfg.rst_probability <= 0.0 {
        return false;
    }
    let roll = (mix64(cfg.seed ^ req_num ^ 0xDEAD_BEEF) as f64) / (u64::MAX as f64);
    roll < cfg.rst_probability
}

async fn handle_range(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let req_num = state.metrics.total_requests.fetch_add(1, Ordering::Relaxed) + 1;
    let cfg = &state.cfg;

    if !check_auth(cfg, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }

    if method == Method::GET {
        if let Some(every) = cfg.rate_limit_429_every_n
            && every > 0
            && req_num % every == 0
        {
            state
                .metrics
                .status_429_injected
                .fetch_add(1, Ordering::Relaxed);
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, HeaderValue::from_static("0"))],
                "rate limited",
            )
                .into_response();
        }
        if let Some(every) = cfg.transient_503_every_n
            && every > 0
            && req_num % every == 0
        {
            state
                .metrics
                .status_503_injected
                .fetch_add(1, Ordering::Relaxed);
            return (StatusCode::SERVICE_UNAVAILABLE, "transient 503").into_response();
        }
    }

    let range = match parse_range_header(&headers, cfg.total_size) {
        Ok(r) => r,
        Err(()) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(
                    header::CONTENT_RANGE,
                    format!("bytes */{}", cfg.total_size),
                )],
            )
                .into_response();
        }
    };

    let (status, start, end) = match range {
        Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
        None => (StatusCode::OK, 0, cfg.total_size.saturating_sub(1)),
    };
    let content_len = if cfg.total_size == 0 { 0 } else { end - start + 1 };

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    resp_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&content_len.to_string()).unwrap(),
    );
    resp_headers.insert(header::ETAG, HeaderValue::from_static("\"chaos-v1\""));
    if status == StatusCode::PARTIAL_CONTENT {
        resp_headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{}", cfg.total_size)).unwrap(),
        );
    }

    if method == Method::HEAD {
        return (status, resp_headers, Body::empty()).into_response();
    }

    let rst_at_bytes = if should_inject_rst(cfg, req_num) && content_len > 1024 {
        Some(cfg.rst_after_bytes.min((content_len as usize) / 2).max(1024))
    } else {
        None
    };

    let slow_bps = if req_num <= cfg.slow_first_n_requests {
        Some(cfg.slow_bps)
    } else {
        None
    };

    let stream = ChaosByteStream {
        seed: cfg.seed,
        cursor: start,
        end_inclusive: end,
        bytes_emitted: 0,
        rst_at_bytes,
        slow_bps,
        sleep: None,
        metrics: Arc::clone(&state),
    };

    (status, resp_headers, Body::from_stream(stream)).into_response()
}

async fn handle_no_range(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let req_num = state.metrics.total_requests.fetch_add(1, Ordering::Relaxed) + 1;
    let cfg = &state.cfg;
    if !check_auth(cfg, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&cfg.total_size.to_string()).unwrap(),
    );

    if method == Method::HEAD {
        return (StatusCode::OK, resp_headers, Body::empty()).into_response();
    }

    let rst_at_bytes = if should_inject_rst(cfg, req_num) && cfg.total_size > 1024 {
        Some(cfg.rst_after_bytes)
    } else {
        None
    };

    let stream = ChaosByteStream {
        seed: cfg.seed,
        cursor: 0,
        end_inclusive: cfg.total_size.saturating_sub(1),
        bytes_emitted: 0,
        rst_at_bytes,
        slow_bps: None,
        sleep: None,
        metrics: Arc::clone(&state),
    };

    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

async fn handle_no_length(State(state): State<Arc<AppState>>) -> Response {
    let cfg = &state.cfg;
    let stream = ChaosByteStream {
        seed: cfg.seed,
        cursor: 0,
        end_inclusive: cfg.total_size.saturating_sub(1),
        bytes_emitted: 0,
        rst_at_bytes: None,
        slow_bps: None,
        sleep: None,
        metrics: Arc::clone(&state),
    };
    (StatusCode::OK, Body::from_stream(stream)).into_response()
}

async fn handle_hls_master() -> impl IntoResponse {
    let body = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Main\",DEFAULT=YES,AUTOSELECT=YES,URI=\"/hls/audio.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=4500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"aac\"
/hls/video.m3u8
";
    ([(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")], body)
}

async fn handle_hls_video_m3u8(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = &state.cfg;
    let iv_hex = hex::encode(cfg.hls_aes_iv);
    let mut out = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-KEY:METHOD=AES-128,URI=\"/hls/key.bin\",IV=0x{iv_hex}\n#EXT-X-MAP:URI=\"/hls/init.mp4\"\n"
    );
    for idx in 0..cfg.hls_segment_count {
        out.push_str(&format!("#EXTINF:4.0,\n/hls/seg/{idx}\n"));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    ([(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")], out)
}

async fn handle_hls_audio_m3u8(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = &state.cfg;
    let mut out = String::from(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n",
    );
    for idx in 0..cfg.hls_segment_count {
        out.push_str(&format!("#EXTINF:4.0,\n/hls/audio_seg/{idx}\n"));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    ([(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")], out)
}

async fn handle_hls_key(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Bytes::copy_from_slice(&state.cfg.hls_aes_key)
}

async fn handle_hls_init(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = &state.cfg;
    let mut buf = vec![0u8; cfg.hls_init_size];
    fill_deterministic_bytes(cfg.seed ^ 0xA115_0001, 0, &mut buf);
    Bytes::from(buf)
}

async fn handle_hls_segment(
    State(state): State<Arc<AppState>>,
    AxumPath(idx): AxumPath<usize>,
) -> Response {
    let req_num = state.metrics.total_requests.fetch_add(1, Ordering::Relaxed) + 1;
    let cfg = &state.cfg;
    if idx >= cfg.hls_segment_count {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(every) = cfg.transient_503_every_n
        && every > 0
        && req_num % every == 0
    {
        state
            .metrics
            .status_503_injected
            .fetch_add(1, Ordering::Relaxed);
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }

    let offset = cfg.hls_init_size as u64 + (idx * cfg.hls_segment_size) as u64;
    let mut plain = vec![0u8; cfg.hls_segment_size];
    fill_deterministic_bytes(cfg.seed ^ 0xA115_0001, offset, &mut plain);

    let ct = Aes128CbcEnc::new(&cfg.hls_aes_key.into(), &cfg.hls_aes_iv.into())
        .encrypt_padded_vec::<Pkcs7>(&plain);

    let _ = Infallible::into_response;
    Bytes::from(ct).into_response()
}

async fn handle_hls_audio_segment(
    State(state): State<Arc<AppState>>,
    AxumPath(idx): AxumPath<usize>,
) -> Response {
    let cfg = &state.cfg;
    if idx >= cfg.hls_segment_count {
        return StatusCode::NOT_FOUND.into_response();
    }
    let offset = (idx * 8192) as u64;
    let mut plain = vec![0u8; 8192];
    fill_deterministic_bytes(cfg.seed ^ 0xA115_0002, offset, &mut plain);
    Bytes::from(plain).into_response()
}

async fn handle_dash_mpd(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let segs = state.cfg.hls_segment_count;
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT{dur}S" minBufferTime="PT2S">
  <Period id="0">
    <AdaptationSet mimeType="video/mp4" codecs="avc1.640028">
      <Representation id="v1080" bandwidth="4500000" width="1920" height="1080">
        <SegmentTemplate initialization="/hls/init.mp4" media="/hls/audio_seg/$Number$" startNumber="0" duration="4" timescale="1" />
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4" codecs="mp4a.40.2">
      <Representation id="a128" bandwidth="128000">
        <SegmentTemplate initialization="/hls/init.mp4" media="/hls/audio_seg/$Number$" startNumber="0" duration="4" timescale="1" />
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#,
        dur = segs * 4
    );
    ([(header::CONTENT_TYPE, "application/dash+xml")], body)
}
