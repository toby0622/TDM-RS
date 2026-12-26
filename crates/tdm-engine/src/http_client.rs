use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Proxy, StatusCode};
use tdm_core::EngineError;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub final_url: Url,
    pub total_size: Option<u64>,
    pub accept_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// Builds a `reqwest::Client` respecting optional proxy and sane connect/read timeouts.
/// Disables automatic gzip decompression so byte offsets and Content-Length stay exact.
pub fn build_http_client(proxy: Option<&str>) -> Result<Client, EngineError> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(64)
        .no_gzip()
        .redirect(reqwest::redirect::Policy::limited(10));

    if let Some(proxy_url) = proxy
        && !proxy_url.trim().is_empty()
    {
        let p = Proxy::all(proxy_url.trim())
            .map_err(|e| EngineError::InvalidPlan(format!("invalid proxy URL: {e}")))?;
        builder = builder.proxy(p);
    }

    builder
        .build()
        .map_err(|e| EngineError::Network(format!("build http client: {e}")))
}

/// Converts string headers into a `reqwest::header::HeaderMap`, skipping unsafe hop-by-hop headers.
pub fn to_header_map(headers: &HashMap<String, String>) -> HeaderMap {
    let mut map = HeaderMap::new();
    let mut has_ua = false;

    for (k, v) in headers {
        let lower = k.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "connection"
                | "range"
                | "accept-encoding"
                | "transfer-encoding"
                | "te"
                | "upgrade"
                | "proxy-connection"
                | "keep-alive"
        ) {
            continue;
        }
        if lower == "user-agent" {
            has_ua = true;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(v.trim()),
        ) {
            map.insert(name, val);
        }
    }

    if !has_ua {
        map.insert(
            reqwest::header::USER_AGENT,
            HeaderValue::from_static(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
            ),
        );
    }
    map
}

/// Probes remote resource metadata (`total_size`, `accept_ranges`, `etag`, `last_modified`)
/// via HEAD and Range 0-0 fallback.
pub async fn probe_remote(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
) -> Result<ProbeResult, EngineError> {
    if let Ok(resp) = client.head(url.clone()).headers(headers.clone()).send().await
        && resp.status().is_success()
    {
        let final_url = resp.url().clone();
        let total_size = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        let accept_ranges_header = resp
            .headers()
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok());
        let accept_ranges = accept_ranges_header.is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
        let explicit_no_ranges =
            accept_ranges_header.is_some_and(|v| v.eq_ignore_ascii_case("none"));
        let etag = extract_header_str(resp.headers(), reqwest::header::ETAG);
        let last_modified = extract_header_str(resp.headers(), reqwest::header::LAST_MODIFIED);

        // Return immediately for:
        // 1. Known size + bytes range support,
        // 2. Zero-byte files (avoiding HTTP 416 on Range: bytes=0-0),
        // 3. Explicit `Accept-Ranges: none` (avoiding wasting a full GET stream).
        if total_size == Some(0) || (total_size.is_some() && (accept_ranges || explicit_no_ranges)) {
            return Ok(ProbeResult {
                final_url,
                total_size,
                accept_ranges: accept_ranges && total_size != Some(0),
                etag,
                last_modified,
            });
        }
    }

    // Fallback: GET with `Range: bytes=0-0` (handles servers disabling HEAD or omitting Accept-Ranges on HEAD).
    let mut probe_headers = headers.clone();
    probe_headers.insert(reqwest::header::RANGE, HeaderValue::from_static("bytes=0-0"));
    let resp = client
        .get(url.clone())
        .headers(probe_headers)
        .send()
        .await
        .map_err(|e| EngineError::Network(format!("probe failed: {e}")))?;

    let status = resp.status();
    let final_url = resp.url().clone();
    let etag = extract_header_str(resp.headers(), reqwest::header::ETAG);
    let last_modified = extract_header_str(resp.headers(), reqwest::header::LAST_MODIFIED);

    // Handle RFC 9110 zero-byte file response to Range: bytes=0-0 (`416` with `Content-Range: bytes */0`).
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        let total_from_cr = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_total_from_content_range);
        if total_from_cr == Some(0) {
            return Ok(ProbeResult {
                final_url,
                total_size: Some(0),
                accept_ranges: false,
                etag,
                last_modified,
            });
        }
    }

    if !status.is_success() && status != StatusCode::PARTIAL_CONTENT {
        return Err(EngineError::HttpStatus {
            status: status.as_u16(),
            message: format!("probe returned HTTP {status}"),
        });
    }

    if status == StatusCode::PARTIAL_CONTENT {
        let total_size = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_total_from_content_range);
        return Ok(ProbeResult {
            final_url,
            total_size,
            accept_ranges: total_size.is_some(),
            etag,
            last_modified,
        });
    }

    let total_size = resp
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    Ok(ProbeResult {
        final_url,
        total_size,
        accept_ranges: false,
        etag,
        last_modified,
    })
}

fn extract_header_str(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_total_from_content_range(val: &str) -> Option<u64> {
    let (_unit_range, total_part) = val.split_once('/')?;
    if total_part.trim() == "*" {
        return None;
    }
    total_part.trim().parse::<u64>().ok()
}

/// Parses the starting byte offset from a `Content-Range: bytes <start>-<end>/<total>` header.
pub fn parse_content_range_start(val: &str) -> Option<u64> {
    let trimmed = val.trim();
    let prefix = trimmed.get(..5)?;
    if !prefix.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let rest = trimmed[5..].trim();
    let (range_part, _total) = rest.split_once('/')?;
    let (start_str, _end_str) = range_part.trim().split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

/// Parses `Retry-After` seconds or computes jittered exponential backoff with bounded cap.
pub fn compute_retry_delay(resp_headers: Option<&HeaderMap>, attempt: u32) -> Duration {
    if let Some(secs) = resp_headers
        .and_then(|h| h.get(reqwest::header::RETRY_AFTER))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(secs.min(60));
    }
    let base_ms = 200u64.saturating_mul(1u64 << attempt.min(5)).min(8_000);
    // Add +/-20% jitter derived from monotonic/wall nanos to avoid 64-worker thundering herds.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let jitter_span = (base_ms / 5).max(1);
    let jitter = (nanos ^ (attempt as u64 * 0x9E37_79B9)) % (jitter_span * 2);
    let ms = base_ms
        .saturating_sub(jitter_span)
        .saturating_add(jitter)
        .clamp(50, 8_000);
    Duration::from_millis(ms)
}

/// Debt-allowing token-bucket rate limiter shared across workers when `speed_limit_bps` is set.
///
/// Supports arbitrary single-acquire sizes (`bytes > capacity`, e.g. large HLS/DASH segments)
/// without livelocking and respects cancellation tokens immediately.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Option<Arc<Mutex<TokenBucket>>>,
}

struct TokenBucket {
    rate_bps: f64,
    capacity: f64,
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(speed_limit_bps: Option<u64>) -> Self {
        let inner = speed_limit_bps.filter(|&r| r > 0).map(|rate| {
            let rate_f = rate as f64;
            let cap = (rate_f * 0.25).max(64.0 * 1024.0);
            Arc::new(Mutex::new(TokenBucket {
                rate_bps: rate_f,
                capacity: cap,
                tokens: cap,
                last: Instant::now(),
            }))
        });
        Self { inner }
    }

    pub async fn acquire(
        &self,
        bytes: usize,
        cancel: &CancellationToken,
    ) -> Result<(), EngineError> {
        let Some(bucket_arc) = &self.inner else {
            return Ok(());
        };
        if bytes == 0 {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        let wait_dur = {
            let mut b = bucket_arc.lock().await;
            let now = Instant::now();
            let elapsed = now.duration_since(b.last).as_secs_f64();
            b.last = now;
            b.tokens = (b.tokens + elapsed * b.rate_bps).min(b.capacity);
            b.tokens -= bytes as f64;
            if b.tokens >= 0.0 {
                return Ok(());
            }
            Duration::from_secs_f64((-b.tokens / b.rate_bps).max(0.005))
        };

        tokio::select! {
            _ = cancel.cancelled() => Err(EngineError::Cancelled),
            _ = tokio::time::sleep(wait_dur) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rate_limiter_handles_request_larger_than_capacity_without_livelock() {
        // 512 KiB/s -> capacity = 128 KiB, acquire 256 KiB (> capacity) must finish cleanly.
        let limiter = RateLimiter::new(Some(512 * 1024));
        let cancel = CancellationToken::new();
        let started = Instant::now();
        tokio::time::timeout(
            Duration::from_secs(2),
            limiter.acquire(256 * 1024, &cancel),
        )
        .await
        .expect("rate limiter livelocked when bytes > capacity")
        .expect("acquire should succeed");
        assert!(started.elapsed() >= Duration::from_millis(180));
    }

    #[tokio::test]
    async fn rate_limiter_cancels_immediately_during_sleep() {
        let limiter = RateLimiter::new(Some(10 * 1024)); // 10 KiB/s
        let cancel = CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            c2.cancel();
        });
        let started = Instant::now();
        let res = limiter.acquire(1024 * 1024, &cancel).await;
        assert!(matches!(res, Err(EngineError::Cancelled)));
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn parses_content_range_start_correctly() {
        assert_eq!(parse_content_range_start("bytes 0-65535/100000"), Some(0));
        assert_eq!(parse_content_range_start("bytes 131072-196607/*"), Some(131072));
        assert_eq!(parse_content_range_start("bytes */0"), None);
    }
}
