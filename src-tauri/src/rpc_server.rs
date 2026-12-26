use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Map, Value, json};
use tdm_core::{
    DownloadPlan, MediaSource, MediaStream, MediaType, ProgressSink, StreamProtocol, TaskStatus,
};
use tdm_extractor::{
    IgMediaFilter, apply_cloud_drive_headers, apply_instagram_headers, detect_cloud_provider,
    infer_cloud_filename, infer_instagram_filename, is_instagram_cdn_url, is_instagram_web_url,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use url::Url;

use crate::win_platform::open_directory;
use crate::{
    AppState, AppStreamEvent, IgBatchPushDto, begin_instagram_job, cancel_instagram_crawl,
    enqueue_and_emit, finish_instagram_job, get_instagram_crawl_status, push_instagram_batch,
    start_instagram_crawl,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcConfig {
    pub enabled: bool,
    pub port: u16,
    pub secret: String,
}

struct RunningRpc {
    config: RpcConfig,
    secret_live: Arc<RwLock<String>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tauri::async_runtime::JoinHandle<()>,
}

/// Manages the embedded pure-Rust Aria2-compatible JSON-RPC 2.0 server (`127.0.0.1:<port>/jsonrpc`).
///
/// Powers TDM-RS's built-in browser extension cloud-drive bridge and standard Aria2 RPC clients,
/// forwarding full `User-Agent`, `Referer`, `Cookie`, custom `header[]`, `out`, and `dir` options
/// straight into `DownloadEngine` or `TorrentEngine`.
pub struct RpcServerController {
    running: Mutex<Option<RunningRpc>>,
}

const MAX_RPC_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_RPC_BATCH_ITEMS: usize = 200;

impl RpcServerController {
    pub fn new() -> Self {
        Self {
            running: Mutex::new(None),
        }
    }

    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.running.lock()
            && let Some(mut prev) = guard.take()
        {
            if let Some(tx) = prev.shutdown_tx.take() {
                let _ = tx.send(());
            }
            prev.handle.abort();
        }
    }

    pub fn reconfigure(&self, state: Arc<AppState>, config: RpcConfig) {
        let mut guard = self.running.lock().unwrap();
        if let Some(prev) = guard.as_mut() {
            if prev.config == config {
                return;
            }
            // Secret-only rotation updates in-place with zero socket restart (prevents WSAEADDRINUSE).
            if prev.config.enabled && config.enabled && prev.config.port == config.port {
                let new_secret = config.secret.trim().to_string();
                if let Ok(mut sec) = prev.secret_live.write() {
                    *sec = new_secret;
                }
                prev.config = config;
                tracing::info!("Aria2 JSON-RPC secret rotated live without restarting listener");
                return;
            }
        }

        let prev_handle = if let Some(mut prev) = guard.take() {
            if let Some(tx) = prev.shutdown_tx.take() {
                let _ = tx.send(());
            }
            Some(prev.handle)
        } else {
            None
        };

        if !config.enabled {
            if let Some(h) = prev_handle {
                h.abort();
            }
            tracing::info!("Aria2-compatible JSON-RPC server disabled");
            return;
        }

        let port = config.port.max(1024);
        let secret_live = Arc::new(RwLock::new(config.secret.trim().to_string()));
        let secret_for_router = Arc::clone(&secret_live);
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let state_bg = Arc::clone(&state);

        let handle = tauri::async_runtime::spawn(async move {
            // Wait briefly for the previous listener to release its socket cleanly before binding.
            if let Some(prev_h) = prev_handle {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), prev_h).await;
            }
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            let listener = match TcpListener::bind(addr).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!("Failed to bind Aria2 JSON-RPC server on {addr}: {e}");
                    state_bg.send_event(AppStreamEvent::Notice {
                        level: "warning".to_string(),
                        message: format!(
                            "本機 Aria2 RPC 埠號 {port} 已被佔用，請至設定更換埠號（例如 16800）"
                        ),
                    });
                    return;
                }
            };

            tracing::info!("Aria2-compatible JSON-RPC server listening on http://{addr}/jsonrpc");

            let rpc_state = Arc::new(RpcRouterState {
                app: state_bg,
                secret: secret_for_router,
                port,
            });

            let router = Router::new()
                .route(
                    "/jsonrpc",
                    post(handle_jsonrpc_post)
                        .get(handle_jsonrpc_health)
                        .options(handle_cors_preflight),
                )
                .route(
                    "/",
                    post(handle_jsonrpc_post)
                        .get(handle_jsonrpc_health)
                        .options(handle_cors_preflight),
                )
                .layer(DefaultBodyLimit::max(MAX_RPC_BODY_BYTES))
                .with_state(rpc_state);

            let serve = axum::serve(listener, router).with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });

            if let Err(e) = serve.await {
                tracing::warn!("Aria2 JSON-RPC server stopped with error: {e}");
            }
        });

        *guard = Some(RunningRpc {
            config,
            secret_live,
            shutdown_tx: Some(shutdown_tx),
            handle,
        });
    }
}

struct RpcRouterState {
    app: Arc<AppState>,
    secret: Arc<RwLock<String>>,
    port: u16,
}

impl RpcRouterState {
    fn current_secret(&self) -> String {
        self.secret.read().map(|s| s.clone()).unwrap_or_default()
    }
}

/// Validates the `Host` header to defeat DNS rebinding attacks against localhost.
fn is_valid_local_host(headers: &HeaderMap, port: u16) -> bool {
    let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let h = host_val.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}")
        || h == format!("localhost:{port}")
        || h == format!("[::1]:{port}")
}

/// Validates `Origin`: allows requests with no `Origin` (CLI/non-CORS SW) or browser extension origins only.
/// Blocks all public web origins (`http://`, `https://`) so webpages cannot invoke localhost RPC.
fn validate_cors_origin(
    headers: &HeaderMap,
    configured_ext_id: &str,
) -> Result<Option<String>, &'static str> {
    let Some(origin_raw) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    let origin = origin_raw.trim();
    if origin.is_empty() || origin.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Forbidden: malformed Origin header");
    }

    let lower = origin.to_ascii_lowercase();
    let is_ext = lower.starts_with("chrome-extension://")
        || lower.starts_with("moz-extension://")
        || lower.starts_with("extension://");
    if !is_ext {
        return Err("Forbidden: cross-origin web access to localhost RPC is blocked");
    }

    let ext_id = configured_ext_id.trim().to_ascii_lowercase();
    if !ext_id.is_empty()
        && lower.starts_with("chrome-extension://")
        && lower != format!("chrome-extension://{ext_id}")
    {
        return Err("Forbidden: unrecognized browser extension origin");
    }

    Ok(Some(origin.to_string()))
}

fn with_cors_headers(mut resp: Response, allowed_origin: Option<&str>) -> Response {
    let headers = resp.headers_mut();
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = allowed_origin
        && let Ok(val) = HeaderValue::from_str(origin)
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("POST, GET, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Authorization, X-Requested-With"),
        );
        // Only grant Private Network Access to explicitly authorized extension origins, never webpages.
        headers.insert(
            HeaderName::from_static("access-control-allow-private-network"),
            HeaderValue::from_static("true"),
        );
    }
    resp
}

fn json_response(status: StatusCode, body: Value, allowed_origin: Option<&str>) -> Response {
    let payload = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = (status, payload).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    with_cors_headers(resp, allowed_origin)
}

async fn handle_cors_preflight(
    State(ctx): State<Arc<RpcRouterState>>,
    headers: HeaderMap,
) -> Response {
    if !is_valid_local_host(&headers, ctx.port) {
        return (StatusCode::FORBIDDEN, "Forbidden host").into_response();
    }
    let ext_id = ctx
        .app
        .settings
        .read()
        .map(|s| s.extension_id.clone())
        .unwrap_or_default();
    match validate_cors_origin(&headers, &ext_id) {
        Ok(origin) => with_cors_headers(StatusCode::NO_CONTENT.into_response(), origin.as_deref()),
        Err(msg) => (StatusCode::FORBIDDEN, msg).into_response(),
    }
}

async fn handle_jsonrpc_health(
    State(ctx): State<Arc<RpcRouterState>>,
    headers: HeaderMap,
) -> Response {
    if !is_valid_local_host(&headers, ctx.port) {
        return (StatusCode::FORBIDDEN, "Forbidden host").into_response();
    }
    let ext_id = ctx
        .app
        .settings
        .read()
        .map(|s| s.extension_id.clone())
        .unwrap_or_default();
    let origin = match validate_cors_origin(&headers, &ext_id) {
        Ok(o) => o,
        Err(msg) => return (StatusCode::FORBIDDEN, msg).into_response(),
    };
    json_response(
        StatusCode::OK,
        json!({
            "service": "TDM-RS Aria2-Compatible JSON-RPC",
            "version": env!("CARGO_PKG_VERSION"),
            "endpoint": "/jsonrpc",
            "auth_required": true
        }),
        origin.as_deref(),
    )
}

async fn handle_jsonrpc_post(
    State(ctx): State<Arc<RpcRouterState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !is_valid_local_host(&headers, ctx.port) {
        return (StatusCode::FORBIDDEN, "Forbidden host").into_response();
    }
    let ext_id = ctx
        .app
        .settings
        .read()
        .map(|s| s.extension_id.clone())
        .unwrap_or_default();
    let origin = match validate_cors_origin(&headers, &ext_id) {
        Ok(o) => o,
        Err(msg) => {
            return json_response(
                StatusCode::FORBIDDEN,
                rpc_error(Value::Null, -32600, msg),
                None,
            );
        }
    };

    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                rpc_error(Value::Null, -32700, format!("Parse error: {e}")),
                origin.as_deref(),
            );
        }
    };

    if let Some(batch) = parsed.as_array() {
        if batch.len() > MAX_RPC_BATCH_ITEMS {
            return json_response(
                StatusCode::BAD_REQUEST,
                rpc_error(
                    Value::Null,
                    -32600,
                    format!("Batch size exceeds limit of {MAX_RPC_BATCH_ITEMS}"),
                ),
                origin.as_deref(),
            );
        }
        let mut responses = Vec::with_capacity(batch.len());
        for item in batch {
            responses.push(dispatch_single(&ctx, item).await);
        }
        return json_response(StatusCode::OK, Value::Array(responses), origin.as_deref());
    }

    let reply = dispatch_single(&ctx, &parsed).await;
    json_response(StatusCode::OK, reply, origin.as_deref())
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "id": id,
        "jsonrpc": "2.0",
        "result": result,
    })
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "id": id,
        "jsonrpc": "2.0",
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedAddUri {
    uri: String,
    out: Option<String>,
    dir: Option<PathBuf>,
    headers: HashMap<String, String>,
    max_connections: Option<u16>,
}

/// Constant-time byte slice equality to prevent timing leaks on RPC secret comparison.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

fn verify_and_strip_secret<'a>(
    params: &'a [Value],
    expected_secret: &str,
) -> Result<&'a [Value], String> {
    let secret = expected_secret.trim();
    if secret.is_empty() {
        return Err("Unauthorized: RPC secret is not configured".to_string());
    }
    if let Some(first) = params.first().and_then(Value::as_str)
        && let Some(token) = first.strip_prefix("token:")
    {
        if !ct_eq(token.as_bytes(), secret.as_bytes()) {
            return Err("Unauthorized: invalid RPC secret token".to_string());
        }
        return Ok(&params[1..]);
    }

    Err("Unauthorized: missing RPC secret token".to_string())
}

fn is_reserved_win_segment(seg: &str) -> bool {
    let stem = seg
        .split('.')
        .next()
        .unwrap_or(seg)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "CONIN$"
            | "CONOUT$"
            | "CLOCK$"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(crate) fn sanitize_rpc_filename(raw: &str) -> Option<String> {
    let base = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    if is_reserved_win_segment(&trimmed) {
        Some(format!("_{trimmed}"))
    } else {
        Some(trimmed)
    }
}

/// Case-insensitive (on Windows) prefix strip returning the relative suffix if `req` lies under `base`.
fn strip_prefix_platform(req: &Path, base: &Path) -> Option<String> {
    if let Ok(stripped) = req.strip_prefix(base) {
        return Some(stripped.to_string_lossy().into_owned());
    }
    #[cfg(windows)]
    {
        let req_str = req.to_string_lossy().replace('/', "\\");
        let base_str = base.to_string_lossy().replace('/', "\\");
        let base_trimmed = base_str.trim_end_matches('\\');
        let req_lower = req_str.to_ascii_lowercase();
        let base_lower = base_trimmed.to_ascii_lowercase();
        if req_lower == base_lower {
            return Some(String::new());
        }
        if req_lower.starts_with(&format!("{base_lower}\\")) {
            return Some(req_str[base_trimmed.len() + 1..].to_string());
        }
    }
    None
}

/// Resolves an optional subdirectory override strictly sandboxed underneath `default_dir`.
///
/// Formally proven contained in `TdmFormal.Security.resolveOutputDir_contained`:
/// - Rejects/blocks absolute paths outside `default_dir`, Windows drive prefixes (`C:`),
///   root-relative paths (`\Windows`), UNC paths (`\\`), `..` parent traversal, and Windows reserved names.
/// - If an absolute path is already strictly inside `default_dir`, preserves its sanitized relative suffix.
pub(crate) fn resolve_output_dir(default_dir: &Path, requested: Option<&Path>) -> PathBuf {
    let Some(req) = requested else {
        return default_dir.to_path_buf();
    };

    let raw = req.to_string_lossy();
    let is_rooted_or_abs = req.is_absolute()
        || raw.starts_with(r"\\")
        || raw.starts_with('\\')
        || raw.starts_with('/')
        || raw.as_bytes().get(1) == Some(&b':');

    let rel_str: String = if is_rooted_or_abs {
        if let Some(stripped) = strip_prefix_platform(req, default_dir) {
            stripped
        } else {
            // Refuse arbitrary absolute / UNC / root-relative escape outside default_dir.
            return default_dir.to_path_buf();
        }
    } else {
        raw.into_owned()
    };

    let mut out = default_dir.to_path_buf();
    for seg in rel_str.split(['/', '\\']) {
        let trimmed = seg.trim();
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            continue;
        }
        let clean: String = trimmed
            .chars()
            .map(|c| match c {
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
                c if c.is_control() => '_',
                c => c,
            })
            .collect();
        let clean = clean.trim().trim_end_matches(['.', ' ']);
        if !clean.is_empty() && clean != "." && clean != ".." {
            if is_reserved_win_segment(clean) {
                out.push(format!("_{clean}"));
            } else {
                out.push(clean);
            }
        }
    }
    out
}

/// Rejects absolute, UNC, drive-relative, or root-relative paths escaping `default_dir`.
fn validate_rpc_dir_param(default_dir: &Path, requested: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(req) = requested {
        let raw = req.to_string_lossy();
        let is_rooted_or_abs = req.is_absolute()
            || raw.starts_with(r"\\")
            || raw.starts_with('\\')
            || raw.starts_with('/')
            || raw.as_bytes().get(1) == Some(&b':');
        if is_rooted_or_abs && strip_prefix_platform(req, default_dir).is_none() {
            return Err("Forbidden: RPC dir must stay within the configured download directory".to_string());
        }
    }
    Ok(resolve_output_dir(default_dir, requested))
}

fn parse_header_line(line: &str, headers: &mut HashMap<String, String>) {
    if let Some((k, v)) = line.split_once(':') {
        let key = k.trim();
        let val = v.trim();
        if !key.is_empty() && !val.is_empty() {
            // Avoid case-insensitive duplicate keys (e.g. "user-agent" vs "User-Agent").
            headers.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
            headers.insert(key.to_string(), val.to_string());
        }
    }
}

fn parse_add_uri_params(
    params: &[Value],
    expected_secret: &str,
) -> Result<ParsedAddUri, String> {
    let rest = verify_and_strip_secret(params, expected_secret)?;
    let uris = rest
        .first()
        .and_then(Value::as_array)
        .ok_or_else(|| "Invalid params: missing URIs array".to_string())?;

    let uri = uris
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|s| !s.is_empty())
        .ok_or_else(|| "Invalid params: URIs array is empty".to_string())?
        .to_string();

    let mut out = None;
    let mut dir = None;
    let mut headers: HashMap<String, String> = HashMap::new();
    let mut max_connections = None;

    if let Some(opts) = rest.get(1).and_then(Value::as_object) {
        if let Some(v) = opts.get("out").and_then(Value::as_str) {
            out = sanitize_rpc_filename(v);
        }
        if let Some(v) = opts.get("dir").and_then(Value::as_str) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                dir = Some(PathBuf::from(trimmed));
            }
        }
        if let Some(ua) = opts.get("user-agent").and_then(Value::as_str)
            && !ua.trim().is_empty()
        {
            headers.retain(|k, _| !k.eq_ignore_ascii_case("user-agent"));
            headers.insert("User-Agent".to_string(), ua.trim().to_string());
        }
        if let Some(referer) = opts.get("referer").and_then(Value::as_str)
            && !referer.trim().is_empty()
            && referer.trim() != "*"
        {
            headers.retain(|k, _| !k.eq_ignore_ascii_case("referer"));
            headers.insert("Referer".to_string(), referer.trim().to_string());
        }
        if let Some(header_val) = opts.get("header") {
            match header_val {
                Value::Array(items) => {
                    for item in items {
                        if let Some(line) = item.as_str() {
                            parse_header_line(line, &mut headers);
                        }
                    }
                }
                Value::String(single) => {
                    for line in single.lines() {
                        parse_header_line(line, &mut headers);
                    }
                }
                _ => {}
            }
        }

        let conn_str = opts
            .get("split")
            .or_else(|| opts.get("max-connection-per-server"))
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n as u16)
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u16>().ok()))
            });
        if let Some(n) = conn_str
            && n > 0
        {
            max_connections = Some(n.clamp(1, 64));
        }
    }

    if let Ok(parsed_url) = Url::parse(&uri) {
        apply_cloud_drive_headers(&parsed_url, &mut headers);
        apply_instagram_headers(&parsed_url, &mut headers);
    }

    Ok(ParsedAddUri {
        uri,
        out,
        dir,
        headers,
        max_connections,
    })
}

fn is_torrent_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:?") || lower.starts_with("magnet:") {
        return true;
    }
    Url::parse(trimmed)
        .map(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.path().to_ascii_lowercase().ends_with(".torrent")
        })
        .unwrap_or(false)
}

async fn dispatch_single(ctx: &RpcRouterState, req: &Value) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = req.get("method").and_then(Value::as_str) else {
        return rpc_error(id, -32600, "Invalid Request: missing method");
    };
    let params = req
        .get("params")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    match execute_method(ctx, method, params).await {
        Ok(res) => rpc_ok(id, res),
        Err((code, msg)) => rpc_error(id, code, msg),
    }
}

fn build_version_payload() -> Value {
    json!({
        "version": "1.37.0",
        "enabledFeatures": [
            "BitTorrent",
            "GZip",
            "HTTPS"
        ]
    })
}

async fn execute_method(
    ctx: &RpcRouterState,
    method: &str,
    params: &[Value],
) -> Result<Value, (i64, String)> {
    execute_method_inner(ctx, method, params, false).await
}

async fn execute_method_inner(
    ctx: &RpcRouterState,
    method: &str,
    params: &[Value],
    suppress_toast: bool,
) -> Result<Value, (i64, String)> {
    let secret = ctx.current_secret();
    match method {
        "aria2.getVersion" => {
            verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            Ok(build_version_payload())
        }
        "aria2.getGlobalStat" => {
            verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let (active, waiting, stopped, speed_bps) = {
                let tasks = ctx.app.tasks.read().unwrap();
                let mut active = 0usize;
                let mut waiting = 0usize;
                let mut stopped = 0usize;
                let mut speed = 0u64;
                for t in tasks.iter() {
                    match t.status {
                        TaskStatus::Downloading | TaskStatus::Muxing | TaskStatus::Probing => {
                            active += 1;
                            speed = speed.saturating_add(t.speed_bps);
                        }
                        TaskStatus::Queued | TaskStatus::Paused => waiting += 1,
                        TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled => {
                            stopped += 1
                        }
                    }
                }
                (active, waiting, stopped, speed)
            };
            Ok(json!({
                "downloadSpeed": speed_bps.to_string(),
                "uploadSpeed": "0",
                "numActive": active.to_string(),
                "numWaiting": waiting.to_string(),
                "numStopped": stopped.to_string(),
                "numStoppedTotal": stopped.to_string(),
            }))
        }
        "aria2.tellActive" | "aria2.tellWaiting" | "aria2.tellStopped" => {
            verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let list: Vec<Value> = {
                let tasks = ctx.app.tasks.read().unwrap();
                tasks
                    .iter()
                    .filter(|t| match method {
                        "aria2.tellActive" => matches!(
                            t.status,
                            TaskStatus::Downloading | TaskStatus::Muxing | TaskStatus::Probing
                        ),
                        "aria2.tellWaiting" => {
                            matches!(t.status, TaskStatus::Queued | TaskStatus::Paused)
                        }
                        _ => matches!(
                            t.status,
                            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
                        ),
                    })
                    .map(|t| {
                        let status_str = match t.status {
                            TaskStatus::Downloading | TaskStatus::Muxing | TaskStatus::Probing => {
                                "active"
                            }
                            TaskStatus::Queued => "waiting",
                            TaskStatus::Paused => "paused",
                            TaskStatus::Completed => "complete",
                            TaskStatus::Failed => "error",
                            TaskStatus::Cancelled => "removed",
                        };
                        json!({
                            "gid": t.id.0,
                            "status": status_str,
                            "totalLength": t.total_bytes.unwrap_or(0).to_string(),
                            "completedLength": t.downloaded_bytes.to_string(),
                            "downloadSpeed": t.speed_bps.to_string(),
                            "files": [{
                                "path": t.output_path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| t.filename.clone()),
                                "length": t.total_bytes.unwrap_or(0).to_string(),
                                "completedLength": t.downloaded_bytes.to_string(),
                            }]
                        })
                    })
                    .collect()
            };
            Ok(Value::Array(list))
        }
        "aria2.addUri" => {
            let parsed = parse_add_uri_params(params, &secret).map_err(|e| (-32602, e))?;
            let default_dir = ctx.app.settings.read().unwrap().default_output_dir.clone();
            let out_dir = validate_rpc_dir_param(&default_dir, parsed.dir.as_deref())
                .map_err(|e| (-32602, e))?;

            if is_torrent_uri(&parsed.uri) {
                let sink: Arc<dyn ProgressSink> = ctx.app.sink.clone();
                let id = ctx
                    .app
                    .torrent_engine
                    .add_magnet_or_url(&parsed.uri, Some(out_dir), sink)
                    .await
                    .map_err(|e| (-32000, e))?;
                ctx.app.sink.clear_removed(&id);
                if !suppress_toast {
                    ctx.app.send_event(AppStreamEvent::Notice {
                        level: "success".to_string(),
                        message: "已透過 Aria2 RPC 加入 BitTorrent 下載任務".to_string(),
                    });
                }
                return Ok(Value::String(id.0));
            }

            let mut url = Url::parse(&parsed.uri)
                .map_err(|e| (-32602, format!("Invalid HTTP(S) URI: {e}")))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err((-32602, format!("Unsupported URI scheme: {}", url.scheme())));
            }

            let is_ig = is_instagram_cdn_url(&url) || is_instagram_web_url(&url);
            let provider_name = detect_cloud_provider(&url)
                .map(|p| p.display_name())
                .or_else(|| is_ig.then_some("Instagram"));
            let filename = parsed
                .out
                .or_else(|| infer_instagram_filename(&url))
                .or_else(|| infer_cloud_filename(&url))
                .unwrap_or_else(|| "download.bin".to_string());
            url.set_fragment(None);

            let title = match provider_name {
                Some(p) => format!("[{p}] {filename}"),
                None => filename.clone(),
            };
            let ext = filename
                .rsplit('.')
                .next()
                .filter(|e| e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or("bin")
                .to_ascii_lowercase();

            let mut task_cfg = ctx.app.current_task_config();
            task_cfg.output_dir = out_dir;
            if let Some(conns) = parsed.max_connections {
                task_cfg.max_connections = conns;
            }

            let stream = MediaStream {
                id: "rpc-direct-0".to_string(),
                label: provider_name
                    .map(|p| format!("{p} 直鏈 (RPC)"))
                    .unwrap_or_else(|| "Aria2 RPC 直鏈".to_string()),
                url: url.clone(),
                protocol: StreamProtocol::DirectHttp,
                media_type: MediaType::Unknown,
                container: ext,
                resolution: None,
                fps: None,
                bitrate_bps: None,
                codecs: None,
                estimated_size: None,
                headers: parsed.headers,
                source: MediaSource::Direct {
                    url,
                    expected_size: None,
                    accept_ranges: None,
                },
            };

            let plan = DownloadPlan::SingleFile {
                title,
                filename: filename.clone(),
                stream,
                config: task_cfg,
            };

            let gid = enqueue_and_emit(&ctx.app, plan)
                .await
                .map_err(|e| (-32000, e))?;

            if !suppress_toast {
                ctx.app.send_event(AppStreamEvent::Notice {
                    level: "success".to_string(),
                    message: format!("已透過 RPC 接收任務：{filename}"),
                });
            }

            Ok(Value::String(gid))
        }
        "system.multicall" => {
            let calls = params
                .first()
                .and_then(Value::as_array)
                .ok_or_else(|| (-32602, "system.multicall expects an array of calls".to_string()))?;
            if calls.len() > MAX_RPC_BATCH_ITEMS {
                return Err((
                    -32600,
                    format!("system.multicall exceeds limit of {MAX_RPC_BATCH_ITEMS}"),
                ));
            }

            let mut results = Vec::with_capacity(calls.len());
            let mut added_count = 0usize;
            for call in calls {
                let Some(obj) = call.as_object() else {
                    results.push(json!({"code": -32600, "message": "Invalid multicall entry"}));
                    continue;
                };
                let Some(sub_method) = obj.get("methodName").and_then(Value::as_str) else {
                    results.push(json!({"code": -32600, "message": "Missing methodName"}));
                    continue;
                };
                if sub_method == "system.multicall" {
                    results.push(json!({"code": -32600, "message": "Nested multicall not allowed"}));
                    continue;
                }
                let sub_params = obj
                    .get("params")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                match Box::pin(execute_method_inner(ctx, sub_method, sub_params, true)).await {
                    Ok(v) => {
                        if sub_method == "aria2.addUri" {
                            added_count += 1;
                        }
                        results.push(Value::Array(vec![v]));
                    }
                    Err((code, message)) => {
                        let mut err_obj = Map::new();
                        err_obj.insert("code".to_string(), json!(code));
                        err_obj.insert("message".to_string(), json!(message));
                        results.push(Value::Object(err_obj));
                    }
                }
            }
            if added_count > 0 {
                ctx.app.send_event(AppStreamEvent::Notice {
                    level: "success".to_string(),
                    message: format!("已批次接收 {added_count} 個下載任務"),
                });
            }
            Ok(Value::Array(results))
        }
        "tdm.crawlInstagram" => {
            let rest = verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let opts = rest
                .first()
                .and_then(Value::as_object)
                .ok_or_else(|| (-32602, "tdm.crawlInstagram expects an options object".to_string()))?;

            let url = opts
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing url".to_string()))?;

            let filter = match opts.get("filter").and_then(Value::as_str) {
                Some("image") => IgMediaFilter::Image,
                Some("video") => IgMediaFilter::Video,
                _ => IgMediaFilter::All,
            };

            let mut headers = HashMap::new();
            if let Some(h_obj) = opts.get("headers").and_then(Value::as_object) {
                for (k, v) in h_obj {
                    if let Some(s) = v.as_str()
                        && !s.trim().is_empty()
                    {
                        headers.insert(k.clone(), s.trim().to_string());
                    }
                }
            }

            let status = start_instagram_crawl(Arc::clone(&ctx.app), url, headers, filter)
                .map_err(|e| (-32000, e))?;
            serde_json::to_value(status).map_err(|e| (-32000, e.to_string()))
        }
        "tdm.beginInstagramJob" => {
            let rest = verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let opts = rest
                .first()
                .and_then(Value::as_object)
                .ok_or_else(|| (-32602, "tdm.beginInstagramJob expects an object".to_string()))?;
            let username = opts
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or("instagram");
            let is_profile = opts
                .get("is_profile")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let total_posts = opts
                .get("total_posts")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let status = begin_instagram_job(&ctx.app, username, is_profile, total_posts);
            serde_json::to_value(status).map_err(|e| (-32000, e.to_string()))
        }
        "tdm.pushInstagramBatch" => {
            let rest = verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let first = rest
                .first()
                .cloned()
                .ok_or_else(|| (-32602, "tdm.pushInstagramBatch expects a batch object".to_string()))?;
            let batch: IgBatchPushDto = serde_json::from_value(first)
                .map_err(|e| (-32602, format!("invalid IgBatchPushDto: {e}")))?;
            let (status, cancelled) = push_instagram_batch(&ctx.app, batch).await;
            Ok(json!({
                "status": status,
                "cancelled": cancelled,
            }))
        }
        "tdm.finishInstagramJob" => {
            let rest = verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let opts = rest.first().and_then(Value::as_object);
            let username = opts.and_then(|o| o.get("username")).and_then(Value::as_str);
            let pages_fetched = opts
                .and_then(|o| o.get("pages_fetched"))
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let posts_discovered = opts
                .and_then(|o| o.get("posts_discovered"))
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let total_posts = opts
                .and_then(|o| o.get("total_posts"))
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let error = opts
                .and_then(|o| o.get("error"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let status = finish_instagram_job(
                &ctx.app,
                username,
                pages_fetched,
                posts_discovered,
                total_posts,
                error,
            );
            serde_json::to_value(status).map_err(|e| (-32000, e.to_string()))
        }
        "tdm.getInstagramCrawlStatus" => {
            verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let status = get_instagram_crawl_status(&ctx.app);
            serde_json::to_value(status).map_err(|e| (-32000, e.to_string()))
        }
        "tdm.cancelInstagramCrawl" => {
            verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let status = cancel_instagram_crawl(&ctx.app);
            serde_json::to_value(status).map_err(|e| (-32000, e.to_string()))
        }
        "tdm.getDownloadInfo" => {
            verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let default_dir = ctx
                .app
                .settings
                .read()
                .unwrap()
                .default_output_dir
                .display()
                .to_string();
            let crawl = get_instagram_crawl_status(&ctx.app);
            Ok(json!({
                "default_output_dir": default_dir,
                "crawl": crawl,
            }))
        }
        "tdm.openFolder" => {
            let rest = verify_and_strip_secret(params, &secret).map_err(|e| (-32600, e))?;
            let base_dir = ctx.app.settings.read().unwrap().default_output_dir.clone();
            let target = if let Some(sub) = rest
                .first()
                .and_then(|v| v.get("subDir").or_else(|| v.get("sub_dir")))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                validate_rpc_dir_param(&base_dir, Some(Path::new(sub.trim())))
                    .map_err(|e| (-32602, e))?
            } else {
                base_dir
            };
            if target.exists() && !target.is_dir() {
                return Err((-32602, "Refusing to open non-directory path".to_string()));
            }
            open_directory(&target);
            Ok(json!({ "opened": target.display().to_string() }))
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_add_uri_extracts_cloud_headers_cookie_out_and_secret() {
        let params = vec![
            json!("token:my-secret"),
            json!(["https://dl-pc.quark.cn/file/abc123?fin=demo.mkv"]),
            json!({
                "dir": "D:\\Downloads\\Cloud",
                "out": "movie_4k.mkv",
                "user-agent": "QuarkPC/6.9.7.761 quark-cloud-drive/2.5.40",
                "referer": "https://pan.quark.cn/",
                "header": [
                    "Cookie: __pus=abc123; __puus=xyz789",
                    "X-Custom: ok"
                ],
                "split": "16"
            }),
        ];

        let parsed = parse_add_uri_params(&params, "my-secret").expect("should parse");
        assert_eq!(parsed.out.as_deref(), Some("movie_4k.mkv"));
        assert_eq!(parsed.dir, Some(PathBuf::from("D:\\Downloads\\Cloud")));
        assert_eq!(parsed.max_connections, Some(16));
        assert_eq!(
            parsed.headers.get("Cookie").map(String::as_str),
            Some("__pus=abc123; __puus=xyz789")
        );
        assert_eq!(
            parsed.headers.get("Referer").map(String::as_str),
            Some("https://pan.quark.cn/")
        );
    }

    #[test]
    fn parse_add_uri_rejects_wrong_secret_token() {
        let params = vec![
            json!("token:wrong"),
            json!(["https://example.com/file.zip"]),
        ];
        assert!(parse_add_uri_params(&params, "expected").is_err());
        assert!(parse_add_uri_params(&[json!(["https://example.com/file.zip"])], "expected").is_err());
    }

    #[test]
    fn parse_add_uri_injects_baidu_anti_403_ua_when_missing() {
        let params = vec![
            json!("token:test-secret"),
            json!(["https://d.pcs.baidu.com/file/abcdef?fin=archive.7z"]),
            json!({}),
        ];
        let parsed = parse_add_uri_params(&params, "test-secret").expect("should parse");
        assert_eq!(
            parsed.headers.get("User-Agent").map(String::as_str),
            Some("pan.baidu.com")
        );
        assert_eq!(
            parsed.headers.get("Referer").map(String::as_str),
            Some("https://pan.baidu.com/")
        );
    }

    #[test]
    fn empty_rpc_secret_is_always_rejected() {
        let params = vec![json!(["https://example.com/file.zip"])];
        assert!(parse_add_uri_params(&params, "").is_err());
    }

    #[test]
    fn sanitize_rpc_filename_blocks_path_traversal() {
        assert_eq!(
            sanitize_rpc_filename("../../evil/test:file?.zip").as_deref(),
            Some("test_file_.zip")
        );
        assert_eq!(sanitize_rpc_filename(".."), None);
    }

    #[test]
    fn resolve_output_dir_sandboxes_subfolders_and_blocks_escape() {
        let base = PathBuf::from(r"C:\Users\TOBY\Downloads");
        let resolved = resolve_output_dir(&base, Some(Path::new("../../Instagram/natgeo")));
        assert_eq!(resolved, base.join("Instagram").join("natgeo"));

        // Arbitrary absolute paths outside base must NOT escape default_dir.
        let escaped = PathBuf::from(r"C:\Users\TOBY\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup");
        assert_eq!(resolve_output_dir(&base, Some(escaped.as_path())), base);
        assert!(validate_rpc_dir_param(&base, Some(escaped.as_path())).is_err());

        // UNC paths are blocked.
        assert!(validate_rpc_dir_param(&base, Some(Path::new(r"\\attacker\share"))).is_err());

        // Paths already inside base are allowed and preserved.
        let inside = base.join("Instagram").join("demo");
        assert_eq!(validate_rpc_dir_param(&base, Some(inside.as_path())).unwrap(), inside);
    }

    #[test]
    fn rpc_cors_and_host_block_public_webpages_and_dns_rebinding() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("127.0.0.1:6800"));
        assert!(is_valid_local_host(&h, 6800));
        assert!(!is_valid_local_host(&h, 16800));

        h.insert(header::HOST, HeaderValue::from_static("evil.attacker.test:6800"));
        assert!(!is_valid_local_host(&h, 6800));

        let mut web_origin = HeaderMap::new();
        web_origin.insert(header::ORIGIN, HeaderValue::from_static("https://evil.com"));
        assert!(validate_cors_origin(&web_origin, "").is_err());

        let mut ext_origin = HeaderMap::new();
        ext_origin.insert(
            header::ORIGIN,
            HeaderValue::from_static("chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        );
        assert!(validate_cors_origin(&ext_origin, "").is_ok());
        assert!(validate_cors_origin(&ext_origin, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").is_ok());
        assert!(validate_cors_origin(&ext_origin, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").is_err());
    }

    #[test]
    fn torrent_uri_blocks_local_and_unc_paths() {
        assert!(is_torrent_uri("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"));
        assert!(is_torrent_uri("https://example.com/ubuntu.torrent"));
        assert!(!is_torrent_uri(r"C:\evil\file.torrent"));
        assert!(!is_torrent_uri(r"\\attacker\share\file.torrent"));
    }
}
