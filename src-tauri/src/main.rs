#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ipc_server;
mod rpc_server;
mod settings;
mod win_platform;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::image::Image;
use tauri::ipc::Channel;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WindowEvent};
use tdm_core::{
    BucketState, DownloadPlan, ExtractContext, ExtractionResult, MediaSource, MediaStream,
    MediaType, NmhResponse, PlaylistEntry, ProgressSink, ProgressSnapshot, SniffedMediaItem,
    StreamProtocol, TaskConfig, TaskId, TaskStatus,
};
use tdm_engine::{DownloadEngine, FfmpegMuxer, TorrentEngine, fetch_remote_trackers};
use tdm_extractor::{
    ExtractorRegistry, HotJsExtractor, IgCrawlOptions, IgCrawlProgress, IgMediaFilter,
    IgResolvedFile, InstagramRoute, apply_cloud_drive_headers, apply_instagram_headers,
    auto_select_best_plan, crawl_instagram_profile, ensure_extension, extract_cookie_value,
    is_instagram_cdn_url, is_instagram_web_url, parse_instagram_route, resolve_safe_mux_container,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::ipc_server::{IpcInbound, spawn_named_pipe_server};
use crate::rpc_server::{
    RpcConfig, RpcServerController, resolve_output_dir, sanitize_rpc_filename,
};
use crate::settings::{AppSettings, generate_rpc_secret};
use crate::win_platform::{
    TaskbarProgressState, acquire_single_instance_mutex, open_directory, open_in_explorer,
    register_native_messaging, set_clipboard_watch_enabled, start_clipboard_listener,
    update_taskbar_progress_for_hwnd,
};

const EMBEDDED_ICON_RGBA: &[u8] = include_bytes!("../icons/icon_32x32.rgba");

#[derive(Debug, Clone, Serialize)]
pub(crate) struct TaskDto {
    id: TaskId,
    title: String,
    filename: String,
    status: TaskStatus,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    speed_bps: u64,
    eta_secs: Option<u64>,
    active_workers: u16,
    buckets: Vec<u8>,
    output_path: Option<PathBuf>,
    error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct BootstrapData {
    tasks: Vec<TaskDto>,
    settings: AppSettings,
    ffmpeg_available: bool,
    app_version: String,
}

#[derive(Debug, Clone, Serialize)]
struct SettingsUpdateResult {
    settings: AppSettings,
    ffmpeg_available: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct IgCrawlStatusDto {
    pub running: bool,
    pub username: String,
    pub pages_fetched: usize,
    pub posts_discovered: usize,
    pub total_posts: Option<usize>,
    pub files_enqueued: usize,
    pub output_dir: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum AppStreamEvent {
    Progress { snapshot: ProgressSnapshot },
    ClipboardUrl { url: String },
    SniffedItem { item: SniffedMediaItem, auto_start: bool },
    Notice { level: String, message: String },
    IgCrawl { status: IgCrawlStatusDto },
}

pub(crate) struct AppState {
    pub(crate) engine: Arc<DownloadEngine>,
    pub(crate) torrent_engine: Arc<TorrentEngine>,
    pub(crate) registry: Arc<ExtractorRegistry>,
    pub(crate) settings: RwLock<AppSettings>,
    pub(crate) tasks: RwLock<Vec<TaskDto>>,
    channel: RwLock<Option<Channel<AppStreamEvent>>>,
    pub(crate) sink: Arc<TauriProgressSink>,
    app_handle: RwLock<Option<AppHandle>>,
    rpc_controller: RpcServerController,
    pub(crate) ig_crawl: Mutex<(IgCrawlStatusDto, Option<CancellationToken>)>,
    last_taskbar: Mutex<(TaskbarProgressState, u64)>,
}

pub(crate) struct TauriProgressSink {
    app_state: RwLock<Option<Arc<AppState>>>,
    last_emit: Mutex<HashMap<TaskId, (Instant, TaskStatus)>>,
    /// Tombstone set preventing delayed 30Hz/BT progress events from resurrecting deleted tasks
    /// (formally proven in `TdmFormal.TaskLifecycle.tombstone_prevents_resurrection`).
    removed_ids: Mutex<HashSet<TaskId>>,
}

impl TauriProgressSink {
    fn new() -> Self {
        Self {
            app_state: RwLock::new(None),
            last_emit: Mutex::new(HashMap::new()),
            removed_ids: Mutex::new(HashSet::new()),
        }
    }

    fn bind(&self, state: Arc<AppState>) {
        if let Ok(mut guard) = self.app_state.write() {
            *guard = Some(state);
        }
    }

    fn mark_removed(&self, id: &TaskId) {
        if let Ok(mut set) = self.removed_ids.lock() {
            if set.len() > 8_192 {
                set.clear();
            }
            set.insert(id.clone());
        }
        if let Ok(mut map) = self.last_emit.lock() {
            map.remove(id);
        }
    }

    pub(crate) fn clear_removed(&self, id: &TaskId) {
        if let Ok(mut set) = self.removed_ids.lock() {
            set.remove(id);
        }
    }
}

impl ProgressSink for TauriProgressSink {
    fn on_progress(&self, snapshot: ProgressSnapshot) {
        if let Ok(set) = self.removed_ids.lock()
            && set.contains(&snapshot.task_id)
        {
            return;
        }
        let state = match self.app_state.read() {
            Ok(g) => g.clone(),
            Err(_) => None,
        };
        let Some(state) = state else {
            return;
        };

        // 30Hz per-task throttle while always passing status transitions immediately.
        let should_emit = {
            let mut map = self.last_emit.lock().unwrap();
            let now = Instant::now();
            match map.get(&snapshot.task_id) {
                Some((prev_t, prev_status))
                    if *prev_status == snapshot.status
                        && now.duration_since(*prev_t) < Duration::from_millis(33) =>
                {
                    false
                }
                _ => {
                    map.insert(snapshot.task_id.clone(), (now, snapshot.status));
                    true
                }
            }
        };

        let taskbar_agg = {
            let mut list = state.tasks.write().unwrap();
            if let Some(existing) = list.iter_mut().find(|t| t.id == snapshot.task_id) {
                // `Completed` is absorbing; also prevent stale `Queued` from regressing an active download,
                // while still allowing `Paused`/`Failed` -> `Queued` on user resume.
                if existing.status == TaskStatus::Completed {
                    return;
                }
                if snapshot.status == TaskStatus::Queued
                    && matches!(
                        existing.status,
                        TaskStatus::Probing | TaskStatus::Downloading | TaskStatus::Muxing
                    )
                {
                    return;
                }
                existing.title = snapshot.title.clone();
                existing.filename = snapshot.filename.clone();
                existing.status = snapshot.status;
                existing.downloaded_bytes = snapshot.downloaded_bytes;
                existing.total_bytes = snapshot.total_bytes;
                existing.speed_bps = snapshot.speed_bps;
                existing.eta_secs = snapshot.eta_secs;
                existing.active_workers = snapshot.active_workers;
                existing.buckets = snapshot.buckets.clone();
                if snapshot.output_path.is_some() {
                    existing.output_path = snapshot.output_path.clone();
                }
                existing.error_message = snapshot.error_message.clone();
            } else {
                list.insert(
                    0,
                    TaskDto {
                        id: snapshot.task_id.clone(),
                        title: snapshot.title.clone(),
                        filename: snapshot.filename.clone(),
                        status: snapshot.status,
                        downloaded_bytes: snapshot.downloaded_bytes,
                        total_bytes: snapshot.total_bytes,
                        speed_bps: snapshot.speed_bps,
                        eta_secs: snapshot.eta_secs,
                        active_workers: snapshot.active_workers,
                        buckets: snapshot.buckets.clone(),
                        output_path: snapshot.output_path.clone(),
                        error_message: snapshot.error_message.clone(),
                    },
                );
            }
            compute_aggregate_taskbar(&list)
        };

        if !should_emit {
            return;
        }

        state.send_event(AppStreamEvent::Progress { snapshot });
        state.update_taskbar(taskbar_agg);
    }
}

impl AppState {
    pub(crate) fn send_event(&self, ev: AppStreamEvent) {
        if let Ok(guard) = self.channel.read()
            && let Some(ch) = guard.as_ref()
        {
            let _ = ch.send(ev);
        }
    }

    fn update_taskbar(&self, (done, total, tb_state): (u64, u64, TaskbarProgressState)) {
        let permille = if total > 0 {
            ((done.min(total) as u128 * 1000) / total as u128) as u64
        } else {
            0
        };
        if let Ok(mut last) = self.last_taskbar.lock() {
            if *last == (tb_state, permille) {
                return;
            }
            *last = (tb_state, permille);
        }

        #[cfg(windows)]
        {
            let handle = self.app_handle.read().ok().and_then(|g| g.clone());
            if let Some(app) = handle
                && let Some(win) = app.get_webview_window("main")
            {
                let win_clone = win.clone();
                let _ = win.run_on_main_thread(move || {
                    if let Ok(hwnd) = win_clone.hwnd() {
                        update_taskbar_progress_for_hwnd(hwnd.0 as isize, done, total, tb_state);
                    }
                });
            }
        }
        #[cfg(not(windows))]
        let _ = (done, total, tb_state);
    }

    pub(crate) fn current_task_config(&self) -> TaskConfig {
        let s = self.settings.read().unwrap().clone();
        build_task_config(&s)
    }

    fn show_main_window(&self) {
        if let Some(app) = self.app_handle.read().ok().and_then(|g| g.clone())
            && let Some(win) = app.get_webview_window("main")
        {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
    }
}

fn build_task_config(s: &AppSettings) -> TaskConfig {
    TaskConfig {
        output_dir: s.default_output_dir.clone(),
        max_connections: s.max_connections.clamp(1, 64),
        speed_limit_bps: s.speed_limit_kbps.map(|k| k.saturating_mul(1024)),
        proxy: if s.proxy.trim().is_empty() {
            None
        } else {
            Some(s.proxy.trim().to_string())
        },
        retry_limit: 12,
    }
}

fn override_plan_filename(plan: &mut DownloadPlan, custom: &str) {
    let trimmed = custom.trim();
    if trimmed.is_empty() {
        return;
    }
    match plan {
        DownloadPlan::SingleFile { filename, .. } | DownloadPlan::SplitDash { filename, .. } => {
            *filename = trimmed.to_string();
        }
    }
}

fn compute_aggregate_taskbar(tasks: &[TaskDto]) -> (u64, u64, TaskbarProgressState) {
    let mut done = 0u64;
    let mut total = 0u64;
    let mut any_active = false;
    let mut any_paused = false;
    let mut any_failed = false;

    for t in tasks {
        match t.status {
            TaskStatus::Downloading
            | TaskStatus::Muxing
            | TaskStatus::Probing
            | TaskStatus::Queued => {
                any_active = true;
                if let Some(tot) = t.total_bytes {
                    done += t.downloaded_bytes.min(tot);
                    total += tot;
                }
            }
            TaskStatus::Paused => {
                any_paused = true;
                if let Some(tot) = t.total_bytes {
                    done += t.downloaded_bytes.min(tot);
                    total += tot;
                }
            }
            TaskStatus::Failed => any_failed = true,
            _ => {}
        }
    }

    if any_active && total > 0 {
        (done, total, TaskbarProgressState::Normal)
    } else if any_paused && total > 0 {
        (done, total, TaskbarProgressState::Paused)
    } else if any_failed {
        (1, 1, TaskbarProgressState::Error)
    } else {
        (0, 0, TaskbarProgressState::NoProgress)
    }
}

fn check_ffmpeg_available(ffmpeg_path: &str) -> bool {
    let opt = if ffmpeg_path.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(ffmpeg_path.trim()))
    };
    FfmpegMuxer::new(opt).resolve_binary().is_some()
}

#[tauri::command]
fn get_bootstrap(state: State<'_, Arc<AppState>>) -> BootstrapData {
    let settings = state.settings.read().unwrap().clone();
    let tasks = state.tasks.read().unwrap().clone();
    let ffmpeg_available = check_ffmpeg_available(&settings.ffmpeg_path);
    BootstrapData {
        tasks,
        settings,
        ffmpeg_available,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

#[tauri::command]
fn subscribe_events(state: State<'_, Arc<AppState>>, on_event: Channel<AppStreamEvent>) {
    if let Ok(mut guard) = state.channel.write() {
        *guard = Some(on_event);
    }
}

fn normalize_ig_cookie_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('=') {
        Some(trimmed.to_string())
    } else {
        Some(format!("sessionid={trimmed}"))
    }
}

pub(crate) fn sync_or_inject_instagram_cookie(
    state: &AppState,
    url: &Url,
    headers: &mut HashMap<String, String>,
) {
    if !is_instagram_web_url(url) && !is_instagram_cdn_url(url) {
        return;
    }

    if extract_cookie_value(headers, "sessionid").is_some() {
        if let Some(incoming_cookie) = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .map(|(_, v)| v.trim().to_string())
            && !incoming_cookie.is_empty()
        {
            let should_save = state
                .settings
                .read()
                .map(|s| s.instagram_cookie != incoming_cookie)
                .unwrap_or(false);
            if should_save && let Ok(mut s) = state.settings.write() {
                s.instagram_cookie = incoming_cookie;
                let _ = s.save();
            }
        }
        return;
    }

    let saved = state
        .settings
        .read()
        .ok()
        .and_then(|s| normalize_ig_cookie_str(&s.instagram_cookie));
    if let Some(cookie_val) = saved {
        headers.retain(|k, _| !k.eq_ignore_ascii_case("cookie"));
        headers.insert("Cookie".to_string(), cookie_val);
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct IgIncomingFileDto {
    pub url: String,
    pub filename: String,
    #[serde(default)]
    pub shortcode: String,
    #[serde(default)]
    pub is_video: bool,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct IgBatchPushDto {
    pub username: String,
    #[serde(default = "default_true_flag")]
    pub is_profile: bool,
    #[serde(default)]
    pub pages_fetched: usize,
    #[serde(default)]
    pub posts_discovered: usize,
    pub total_posts: Option<usize>,
    #[serde(default)]
    pub files: Vec<IgIncomingFileDto>,
}

fn default_true_flag() -> bool {
    true
}

pub(crate) fn begin_instagram_job(
    state: &Arc<AppState>,
    username: &str,
    is_profile: bool,
    total_posts: Option<usize>,
) -> IgCrawlStatusDto {
    let clean_user = username.trim().trim_start_matches('@');
    let label = if clean_user.is_empty() {
        "instagram"
    } else {
        clean_user
    };

    let base_output_dir = state.settings.read().unwrap().default_output_dir.clone();
    let target_dir = if is_profile || !clean_user.is_empty() {
        resolve_output_dir(&base_output_dir, Some(Path::new(label)))
    } else {
        base_output_dir
    };
    let _ = std::fs::create_dir_all(&target_dir);

    let cancel = CancellationToken::new();
    let initial_status = IgCrawlStatusDto {
        running: true,
        username: label.to_string(),
        pages_fetched: 0,
        posts_discovered: 0,
        total_posts,
        files_enqueued: 0,
        output_dir: target_dir.display().to_string(),
        error: None,
    };

    {
        let mut guard = state.ig_crawl.lock().unwrap();
        if let Some(prev_tok) = guard.1.take() {
            prev_tok.cancel();
        }
        *guard = (initial_status.clone(), Some(cancel));
    }

    state.send_event(AppStreamEvent::IgCrawl {
        status: initial_status.clone(),
    });
    state.send_event(AppStreamEvent::Notice {
        level: "info".to_string(),
        message: format!("開始下載 @{label} 貼文 → 儲存至 {}", target_dir.display()),
    });

    initial_status
}

pub(crate) async fn push_instagram_batch(
    state: &Arc<AppState>,
    batch: IgBatchPushDto,
) -> (IgCrawlStatusDto, bool) {
    {
        let guard = state.ig_crawl.lock().unwrap();
        let cancelled = guard.1.as_ref().is_some_and(|t| t.is_cancelled()) || !guard.0.running;
        if cancelled {
            return (guard.0.clone(), true);
        }
    }

    let clean_user = batch.username.trim().trim_start_matches('@');
    let label = if clean_user.is_empty() {
        "instagram"
    } else {
        clean_user
    };

    let base_dir = state.settings.read().unwrap().default_output_dir.clone();
    let resolved_folder = if batch.is_profile || !clean_user.is_empty() {
        resolve_output_dir(&base_dir, Some(Path::new(label)))
    } else {
        base_dir
    };
    let _ = std::fs::create_dir_all(&resolved_folder);

    if let Some(first) = batch.files.first()
        && let Ok(ig_root) = Url::parse("https://www.instagram.com/")
    {
        let mut h = first.headers.clone();
        sync_or_inject_instagram_cookie(state, &ig_root, &mut h);
    }

    let mut added = 0usize;
    for file in batch.files {
        {
            let guard = state.ig_crawl.lock().unwrap();
            if guard.1.as_ref().is_some_and(|t| t.is_cancelled()) || !guard.0.running {
                break;
            }
        }
        let Ok(mut parsed_url) = Url::parse(file.url.trim()) else {
            continue;
        };
        if !matches!(parsed_url.scheme(), "http" | "https") {
            continue;
        }
        parsed_url.set_fragment(None);

        let filename = sanitize_rpc_filename(&file.filename)
            .unwrap_or_else(|| format!("{}_media.jpg", label));

        let mut dl_headers = file.headers;
        // Strip internal hints & web cookies on signed CDN hosts (*.cdninstagram.com / *.fbcdn.net)
        dl_headers.retain(|k, _| !k.to_ascii_lowercase().starts_with("x-tdm-ig-"));
        if is_instagram_cdn_url(&parsed_url) {
            dl_headers.retain(|k, _| !k.eq_ignore_ascii_case("cookie"));
        }
        apply_instagram_headers(&parsed_url, &mut dl_headers);

        let mut cfg = state.current_task_config();
        cfg.output_dir = resolved_folder.clone();
        cfg.max_connections = cfg.max_connections.min(4);

        let ext = filename
            .rsplit('.')
            .next()
            .filter(|e| e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or(if file.is_video { "mp4" } else { "jpg" })
            .to_ascii_lowercase();

        let code_tag = if file.shortcode.is_empty() {
            "media"
        } else {
            file.shortcode.as_str()
        };

        let stream = MediaStream {
            id: format!("ig-crawl-{code_tag}"),
            label: if file.is_video {
                "Instagram 影片".to_string()
            } else {
                "Instagram 原圖".to_string()
            },
            url: parsed_url.clone(),
            protocol: StreamProtocol::DirectHttp,
            media_type: if file.is_video {
                MediaType::Muxed
            } else {
                MediaType::Unknown
            },
            container: ext,
            resolution: None,
            fps: None,
            bitrate_bps: None,
            codecs: None,
            estimated_size: None,
            headers: dl_headers,
            source: MediaSource::Direct {
                url: parsed_url,
                expected_size: None,
                accept_ranges: None,
            },
        };

        let plan = DownloadPlan::SingleFile {
            title: format!("[Instagram] {filename}"),
            filename,
            stream,
            config: cfg,
        };

        if enqueue_and_emit(state, plan).await.is_ok() {
            added += 1;
        }
    }

    let updated = {
        let mut guard = state.ig_crawl.lock().unwrap();
        let cancelled = guard.1.as_ref().is_some_and(|t| t.is_cancelled()) || !guard.0.running;
        guard.0.username = label.to_string();
        if batch.pages_fetched > 0 {
            guard.0.pages_fetched = batch.pages_fetched;
        }
        if batch.posts_discovered > 0 {
            guard.0.posts_discovered = batch.posts_discovered;
        }
        if batch.total_posts.is_some() {
            guard.0.total_posts = batch.total_posts;
        }
        guard.0.files_enqueued += added;
        guard.0.output_dir = resolved_folder.display().to_string();
        (guard.0.clone(), cancelled)
    };

    state.send_event(AppStreamEvent::IgCrawl {
        status: updated.0.clone(),
    });
    updated
}

pub(crate) fn finish_instagram_job(
    state: &Arc<AppState>,
    username: Option<&str>,
    pages_fetched: Option<usize>,
    posts_discovered: Option<usize>,
    total_posts: Option<usize>,
    error: Option<String>,
) -> IgCrawlStatusDto {
    let (final_status, was_cancelled) = {
        let mut guard = state.ig_crawl.lock().unwrap();
        let was_cancelled = guard.1.as_ref().is_some_and(|t| t.is_cancelled()) || !guard.0.running;
        guard.0.running = false;
        if let Some(u) = username.map(str::trim).filter(|s| !s.is_empty()) {
            guard.0.username = u.trim_start_matches('@').to_string();
        }
        if let Some(p) = pages_fetched {
            guard.0.pages_fetched = p;
        }
        if let Some(d) = posts_discovered {
            guard.0.posts_discovered = d;
        }
        if total_posts.is_some() {
            guard.0.total_posts = total_posts;
        }
        guard.0.error = error.clone();
        guard.1 = None;
        (guard.0.clone(), was_cancelled)
    };

    state.send_event(AppStreamEvent::IgCrawl {
        status: final_status.clone(),
    });

    if let Some(err) = error {
        state.send_event(AppStreamEvent::Notice {
            level: "error".to_string(),
            message: format!("Instagram 抓取失敗：{err}"),
        });
    } else if !was_cancelled {
        state.send_event(AppStreamEvent::Notice {
            level: "success".to_string(),
            message: format!(
                "Instagram @{} 全量掃描完成！共發現 {} 則貼文、排入 {} 個高畫質檔案",
                final_status.username, final_status.posts_discovered, final_status.files_enqueued
            ),
        });
    }

    final_status
}

pub(crate) fn get_instagram_crawl_status(state: &Arc<AppState>) -> IgCrawlStatusDto {
    state.ig_crawl.lock().unwrap().0.clone()
}

pub(crate) fn cancel_instagram_crawl(state: &Arc<AppState>) -> IgCrawlStatusDto {
    let status = {
        let mut guard = state.ig_crawl.lock().unwrap();
        if let Some(tok) = guard.1.take() {
            tok.cancel();
        }
        guard.0.running = false;
        guard.0.clone()
    };
    state.send_event(AppStreamEvent::IgCrawl {
        status: status.clone(),
    });
    status
}

pub(crate) fn start_instagram_crawl(
    state: Arc<AppState>,
    raw_url: &str,
    mut headers: HashMap<String, String>,
    filter: IgMediaFilter,
) -> Result<IgCrawlStatusDto, String> {
    let parsed = Url::parse(raw_url.trim()).map_err(|e| format!("無效網址：{e}"))?;
    let route = parse_instagram_route(&parsed)
        .ok_or_else(|| "請提供 Instagram 個人主頁（instagram.com/{username}/）或貼文網址".to_string())?;

    sync_or_inject_instagram_cookie(&state, &parsed, &mut headers);

    let label_name = match &route {
        InstagramRoute::Profile { username, .. } => username.clone(),
        InstagramRoute::Post { shortcode, .. } => shortcode.clone(),
    };

    let base_output_dir = state.settings.read().unwrap().default_output_dir.clone();
    let initial_target_dir = match &route {
        InstagramRoute::Profile { username, .. } => {
            resolve_output_dir(&base_output_dir, Some(Path::new(username)))
        }
        InstagramRoute::Post { .. } => base_output_dir.clone(),
    };

    let cancel = CancellationToken::new();
    let initial_status = IgCrawlStatusDto {
        running: true,
        username: label_name.clone(),
        pages_fetched: 0,
        posts_discovered: 0,
        total_posts: None,
        files_enqueued: 0,
        output_dir: initial_target_dir.display().to_string(),
        error: None,
    };

    {
        let mut guard = state.ig_crawl.lock().unwrap();
        if let Some(prev_tok) = guard.1.take() {
            prev_tok.cancel();
        }
        *guard = (initial_status.clone(), Some(cancel.clone()));
    }

    state.send_event(AppStreamEvent::IgCrawl {
        status: initial_status.clone(),
    });
    state.send_event(AppStreamEvent::Notice {
        level: "info".to_string(),
        message: format!(
            "開始下載 @{label_name} 貼文 → 儲存至 {}",
            initial_target_dir.display()
        ),
    });

    let proxy = {
        let s = state.settings.read().unwrap();
        let trimmed = s.proxy.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };

    let (batch_tx, mut batch_rx) = mpsc::unbounded_channel::<(IgCrawlProgress, Vec<IgResolvedFile>)>();
    let state_enq = Arc::clone(&state);

    let enq_join = tauri::async_runtime::spawn(async move {
        let mut enqueued_total = 0usize;
        while let Some((prog, files)) = batch_rx.recv().await {
            let base_dir = state_enq.settings.read().unwrap().default_output_dir.clone();
            let resolved_folder = resolve_output_dir(&base_dir, Some(Path::new(&prog.username)));
            let _ = std::fs::create_dir_all(&resolved_folder);

            for file in files {
                let mut cfg = state_enq.current_task_config();
                cfg.output_dir = resolved_folder.clone();
                cfg.max_connections = cfg.max_connections.min(4);

                let ext = file
                    .filename
                    .rsplit('.')
                    .next()
                    .filter(|e| e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
                    .unwrap_or("jpg")
                    .to_ascii_lowercase();

                let stream = MediaStream {
                    id: format!("ig-crawl-{}", file.shortcode),
                    label: if file.is_video {
                        "Instagram 影片 (Rust)".to_string()
                    } else {
                        "Instagram 原圖 (Rust)".to_string()
                    },
                    url: file.url.clone(),
                    protocol: StreamProtocol::DirectHttp,
                    media_type: if file.is_video {
                        MediaType::Muxed
                    } else {
                        MediaType::Unknown
                    },
                    container: ext,
                    resolution: None,
                    fps: None,
                    bitrate_bps: None,
                    codecs: None,
                    estimated_size: None,
                    headers: file.headers,
                    source: MediaSource::Direct {
                        url: file.url,
                        expected_size: None,
                        accept_ranges: None,
                    },
                };

                let plan = DownloadPlan::SingleFile {
                    title: format!("[Instagram] {}", file.filename),
                    filename: file.filename,
                    stream,
                    config: cfg,
                };
                if enqueue_and_emit(&state_enq, plan).await.is_ok() {
                    enqueued_total += 1;
                }
            }

            let updated = {
                let mut guard = state_enq.ig_crawl.lock().unwrap();
                guard.0.username = prog.username.clone();
                guard.0.pages_fetched = prog.pages_fetched;
                guard.0.posts_discovered = prog.posts_discovered;
                guard.0.total_posts = prog.total_posts;
                guard.0.files_enqueued = enqueued_total;
                guard.0.output_dir = resolved_folder.display().to_string();
                guard.0.clone()
            };
            state_enq.send_event(AppStreamEvent::IgCrawl { status: updated });
        }
        enqueued_total
    });

    tauri::async_runtime::spawn(async move {
        let crawl_res = crawl_instagram_profile(
            IgCrawlOptions {
                url: parsed,
                headers,
                proxy,
                filter,
                max_posts: None,
            },
            cancel.clone(),
            |prog, files| {
                let _ = batch_tx.send((prog.clone(), files));
            },
        )
        .await;
        drop(batch_tx);
        let enqueued_total = enq_join.await.unwrap_or(0);

        let final_status = {
            let mut guard = state.ig_crawl.lock().unwrap();
            guard.0.running = false;
            guard.0.files_enqueued = enqueued_total;
            match &crawl_res {
                Ok(prog) => {
                    guard.0.username = prog.username.clone();
                    guard.0.pages_fetched = prog.pages_fetched;
                    guard.0.posts_discovered = prog.posts_discovered;
                    guard.0.total_posts = prog.total_posts;
                    guard.0.error = None;
                }
                Err(e) => {
                    guard.0.error = Some(e.to_string());
                }
            }
            guard.1 = None;
            guard.0.clone()
        };

        state.send_event(AppStreamEvent::IgCrawl {
            status: final_status.clone(),
        });

        match crawl_res {
            Ok(prog) => {
                let msg = if cancel.is_cancelled() {
                    format!(
                        "已停止 Instagram 爬蟲 · @{} 共排入 {} 個媒體檔",
                        prog.username, enqueued_total
                    )
                } else {
                    format!(
                        "Instagram @{} 全量掃描完成！共發現 {} 則貼文、排入 {} 個高畫質檔案",
                        prog.username, prog.posts_discovered, enqueued_total
                    )
                };
                state.send_event(AppStreamEvent::Notice {
                    level: "success".to_string(),
                    message: msg,
                });
            }
            Err(err) => {
                state.send_event(AppStreamEvent::Notice {
                    level: "error".to_string(),
                    message: format!("Instagram 抓取失敗：{err}"),
                });
            }
        }
    });

    Ok(initial_status)
}

#[tauri::command]
async fn start_instagram_crawl_cmd(
    state: State<'_, Arc<AppState>>,
    url: String,
    headers: Option<HashMap<String, String>>,
    filter: Option<IgMediaFilter>,
) -> Result<IgCrawlStatusDto, String> {
    start_instagram_crawl(
        Arc::clone(state.inner()),
        &url,
        headers.unwrap_or_default(),
        filter.unwrap_or_default(),
    )
}

#[tauri::command]
fn cancel_instagram_crawl_cmd(state: State<'_, Arc<AppState>>) -> IgCrawlStatusDto {
    cancel_instagram_crawl(state.inner())
}

#[tauri::command]
async fn probe_url(
    state: State<'_, Arc<AppState>>,
    url: String,
    headers: Option<HashMap<String, String>>,
    page_title: Option<String>,
) -> Result<ExtractionResult, String> {
    let parsed = Url::parse(url.trim()).map_err(|e| format!("無效網址：{e}"))?;
    let mut merged_headers = headers.unwrap_or_default();
    sync_or_inject_instagram_cookie(state.inner(), &parsed, &mut merged_headers);
    let proxy = {
        let s = state.settings.read().unwrap();
        let trimmed = s.proxy.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    let ctx = ExtractContext {
        headers: merged_headers,
        proxy,
        page_title,
    };
    state
        .registry
        .extract(&parsed, &ctx)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_torrent_url(state: State<'_, Arc<AppState>>, url: String) -> Result<String, String> {
    let output_dir = state.settings.read().unwrap().default_output_dir.clone();
    let sink: Arc<dyn ProgressSink> = state.sink.clone();
    let id = state
        .torrent_engine
        .add_magnet_or_url(&url, Some(output_dir), sink)
        .await?;
    state.sink.clear_removed(&id);
    Ok(id.0)
}

#[tauri::command]
async fn pick_and_add_torrent_file(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<String>, String> {
    let picked = rfd::AsyncFileDialog::new()
        .add_filter("BitTorrent 種子檔", &["torrent"])
        .pick_file()
        .await
        .map(|h| h.path().to_path_buf());

    let Some(path) = picked else {
        return Ok(None);
    };

    let output_dir = state.settings.read().unwrap().default_output_dir.clone();
    let sink: Arc<dyn ProgressSink> = state.sink.clone();
    let id = state
        .torrent_engine
        .add_torrent_file(&path, Some(output_dir), sink)
        .await?;
    state.sink.clear_removed(&id);
    Ok(Some(id.0))
}

#[tauri::command]
async fn refresh_bt_trackers(state: State<'_, Arc<AppState>>) -> Result<Vec<String>, String> {
    let proxy = {
        let s = state.settings.read().unwrap();
        s.resolved_bt_socks_proxy().or_else(|| {
            let p = s.proxy.trim();
            (!p.is_empty()).then(|| p.to_string())
        })
    };
    let trackers = fetch_remote_trackers(proxy.as_deref()).await?;

    let updated_cfg = {
        let mut s = state.settings.write().unwrap();
        s.bt_extra_trackers = trackers.clone();
        s.save()?;
        s.to_torrent_config()
    };

    let sink: Arc<dyn ProgressSink> = state.sink.clone();
    state.torrent_engine.reconfigure(updated_cfg, sink).await?;
    Ok(trackers)
}

pub(crate) async fn enqueue_and_emit(
    state: &Arc<AppState>,
    plan: DownloadPlan,
) -> Result<String, String> {
    let title = plan.title().to_string();
    let filename = plan.filename().to_string();
    let sink: Arc<dyn ProgressSink> = state.sink.clone();
    let (id, output_path) = state
        .engine
        .enqueue_with_path(plan, sink.clone())
        .await
        .map_err(|e| e.to_string())?;

    sink.on_progress(ProgressSnapshot {
        task_id: id.clone(),
        title,
        filename,
        status: TaskStatus::Queued,
        downloaded_bytes: 0,
        total_bytes: None,
        speed_bps: 0,
        eta_secs: None,
        active_workers: 0,
        buckets: vec![BucketState::Pending as u8; 64],
        output_path: Some(output_path),
        error_message: None,
    });
    Ok(id.0)
}

async fn enqueue_direct_ipc_item(
    state: &Arc<AppState>,
    item: &SniffedMediaItem,
) -> Result<String, String> {
    let mut url = Url::parse(item.url.trim()).map_err(|e| e.to_string())?;
    let lower_path = url.path().to_ascii_lowercase();
    if lower_path.ends_with(".m3u8") || lower_path.ends_with(".mpd") {
        return Err("segmented manifest requires full probe".to_string());
    }

    let raw_name = item
        .suggested_filename
        .as_deref()
        .and_then(sanitize_rpc_filename)
        .ok_or_else(|| "missing suggested_filename".to_string())?;

    let mut headers = item.headers.clone();
    apply_cloud_drive_headers(&url, &mut headers);
    apply_instagram_headers(&url, &mut headers);

    let is_ig = is_instagram_cdn_url(&url);
    url.set_fragment(None);

    let mut cfg = state.current_task_config();
    let default_dir = cfg.output_dir.clone();
    if let Some(sub) = item.sub_dir.as_deref() {
        cfg.output_dir = resolve_output_dir(&default_dir, Some(Path::new(sub)));
    }
    if is_ig {
        cfg.max_connections = cfg.max_connections.min(4);
    }

    let ext = raw_name
        .rsplit('.')
        .next()
        .filter(|e| e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("bin")
        .to_ascii_lowercase();

    let title = if is_ig {
        format!("[Instagram] {raw_name}")
    } else {
        raw_name.clone()
    };

    let stream = MediaStream {
        id: "ipc-direct-0".to_string(),
        label: if is_ig {
            "Instagram 直鏈".to_string()
        } else {
            "瀏覽器直鏈".to_string()
        },
        url: url.clone(),
        protocol: StreamProtocol::DirectHttp,
        media_type: MediaType::Unknown,
        container: ext,
        resolution: None,
        fps: None,
        bitrate_bps: None,
        codecs: None,
        estimated_size: item.size_hint,
        headers,
        source: MediaSource::Direct {
            url,
            expected_size: item.size_hint,
            accept_ranges: None,
        },
    };

    let plan = DownloadPlan::SingleFile {
        title,
        filename: raw_name,
        stream,
        config: cfg,
    };
    enqueue_and_emit(state, plan).await
}

#[tauri::command]
async fn start_best_auto(
    state: State<'_, Arc<AppState>>,
    extraction: ExtractionResult,
    custom_filename: Option<String>,
) -> Result<String, String> {
    let cfg = state.current_task_config();
    let mut plan =
        auto_select_best_plan(&extraction, cfg, "mp4").map_err(|e| e.to_string())?;
    if let Some(custom) = custom_filename {
        override_plan_filename(&mut plan, &custom);
    }
    enqueue_and_emit(state.inner(), plan).await
}

#[tauri::command]
async fn start_split_dash(
    state: State<'_, Arc<AppState>>,
    title: String,
    filename: String,
    video: MediaStream,
    audio: MediaStream,
) -> Result<String, String> {
    // Select a lossless `-c copy` compatible container (proven in `TdmFormal.MediaSelection`).
    let target_container = resolve_safe_mux_container("mp4", &video, &audio).to_string();
    let safe_filename = ensure_extension(&filename, &target_container);
    let plan = DownloadPlan::SplitDash {
        title,
        filename: safe_filename,
        video,
        audio,
        target_container,
        config: state.current_task_config(),
    };
    enqueue_and_emit(state.inner(), plan).await
}

#[tauri::command]
async fn start_single_stream(
    state: State<'_, Arc<AppState>>,
    title: String,
    filename: String,
    stream: MediaStream,
) -> Result<String, String> {
    let plan = DownloadPlan::SingleFile {
        title,
        filename,
        stream,
        config: state.current_task_config(),
    };
    enqueue_and_emit(state.inner(), plan).await
}

#[tauri::command]
async fn enqueue_playlist_entry(
    state: State<'_, Arc<AppState>>,
    url: String,
    mut headers: HashMap<String, String>,
    page_title: Option<String>,
) -> Result<String, String> {
    let parsed = Url::parse(url.trim()).map_err(|e| format!("無效網址：{e}"))?;
    sync_or_inject_instagram_cookie(state.inner(), &parsed, &mut headers);
    let cfg = state.current_task_config();
    let ctx = ExtractContext {
        headers,
        proxy: cfg.proxy.clone(),
        page_title,
    };
    let extracted = state
        .registry
        .extract(&parsed, &ctx)
        .await
        .map_err(|e| e.to_string())?;
    let plan = auto_select_best_plan(&extracted, cfg, "mp4").map_err(|e| e.to_string())?;
    enqueue_and_emit(state.inner(), plan).await
}

#[tauri::command]
async fn enqueue_all_playlist(
    state: State<'_, Arc<AppState>>,
    entries: Vec<PlaylistEntry>,
    mut headers: HashMap<String, String>,
) -> Result<String, String> {
    let total = entries.len();
    if let Some(first) = entries.first() {
        sync_or_inject_instagram_cookie(state.inner(), &first.url, &mut headers);
    }
    let cfg = state.current_task_config();
    let mut ok_count = 0usize;

    for entry in entries {
        let ctx = ExtractContext {
            headers: headers.clone(),
            proxy: cfg.proxy.clone(),
            page_title: Some(entry.title.clone()),
        };
        if let Ok(res) = state.registry.extract(&entry.url, &ctx).await
            && let Ok(plan) = auto_select_best_plan(&res, cfg.clone(), "mp4")
            && enqueue_and_emit(state.inner(), plan).await.is_ok()
        {
            ok_count += 1;
        }
    }

    Ok(format!("已加入 {ok_count} / {total} 個播放清單下載任務"))
}

#[tauri::command]
async fn pause_task(state: State<'_, Arc<AppState>>, task_id: String) -> Result<(), String> {
    let id = TaskId(task_id);
    if id.0.starts_with("bt-") {
        state.torrent_engine.pause(&id).await
    } else {
        state.engine.pause(&id).await.map_err(|e| e.to_string())
    }
}

#[tauri::command]
async fn resume_task(state: State<'_, Arc<AppState>>, task_id: String) -> Result<(), String> {
    let id = TaskId(task_id);
    if id.0.starts_with("bt-") {
        state.torrent_engine.resume(&id).await
    } else {
        let sink: Arc<dyn ProgressSink> = state.sink.clone();
        state
            .engine
            .resume(&id, sink)
            .await
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
async fn remove_task(
    state: State<'_, Arc<AppState>>,
    task_id: String,
    delete_file: bool,
) -> Result<(), String> {
    let id = TaskId(task_id);
    // Tombstone BEFORE tearing down workers so delayed 30Hz/BT snapshots can never resurrect the task.
    state.sink.mark_removed(&id);
    {
        let mut list = state.tasks.write().unwrap();
        list.retain(|t| t.id != id);
        let agg = compute_aggregate_taskbar(&list);
        drop(list);
        state.update_taskbar(agg);
    }
    if id.0.starts_with("bt-") {
        state.torrent_engine.remove(&id, delete_file).await
    } else {
        state
            .engine
            .remove(&id, delete_file)
            .await
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
async fn pause_all_tasks(state: State<'_, Arc<AppState>>) -> Result<usize, String> {
    let ids: Vec<TaskId> = state
        .tasks
        .read()
        .unwrap()
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                TaskStatus::Queued | TaskStatus::Probing | TaskStatus::Downloading | TaskStatus::Muxing
            ) && !t.id.0.starts_with("bt-")
        })
        .map(|t| t.id.clone())
        .collect();
    let mut paused = 0usize;
    for id in ids {
        if state.engine.pause(&id).await.is_ok() {
            paused += 1;
        }
    }
    state.torrent_engine.pause_all().await;
    Ok(paused)
}

#[tauri::command]
async fn resume_all_tasks(state: State<'_, Arc<AppState>>) -> Result<usize, String> {
    let ids: Vec<TaskId> = state
        .tasks
        .read()
        .unwrap()
        .iter()
        .filter(|t| t.status == TaskStatus::Paused)
        .map(|t| t.id.clone())
        .collect();
    let sink: Arc<dyn ProgressSink> = state.sink.clone();
    let mut resumed = 0usize;
    for id in ids {
        let ok = if id.0.starts_with("bt-") {
            state.torrent_engine.resume(&id).await.is_ok()
        } else {
            state.engine.resume(&id, sink.clone()).await.is_ok()
        };
        if ok {
            resumed += 1;
        }
    }
    Ok(resumed)
}

#[tauri::command]
async fn retry_failed_tasks(state: State<'_, Arc<AppState>>) -> Result<usize, String> {
    let ids: Vec<TaskId> = state
        .tasks
        .read()
        .unwrap()
        .iter()
        .filter(|t| t.status == TaskStatus::Failed)
        .map(|t| t.id.clone())
        .collect();
    let sink: Arc<dyn ProgressSink> = state.sink.clone();
    let mut retried = 0usize;
    for id in ids {
        let ok = if id.0.starts_with("bt-") {
            state.torrent_engine.resume(&id).await.is_ok()
        } else {
            state.engine.resume(&id, sink.clone()).await.is_ok()
        };
        if ok {
            retried += 1;
        }
    }
    Ok(retried)
}

#[tauri::command]
async fn clear_completed_tasks(state: State<'_, Arc<AppState>>) -> Result<usize, String> {
    let completed_ids: Vec<TaskId> = {
        let mut list = state.tasks.write().unwrap();
        let ids: Vec<TaskId> = list
            .iter()
            .filter(|t| matches!(t.status, TaskStatus::Completed | TaskStatus::Cancelled))
            .map(|t| t.id.clone())
            .collect();
        list.retain(|t| !matches!(t.status, TaskStatus::Completed | TaskStatus::Cancelled));
        ids
    };

    let mut count = 0usize;
    for id in completed_ids {
        state.sink.mark_removed(&id);
        if id.0.starts_with("bt-") {
            if state.torrent_engine.remove(&id, false).await.is_ok() {
                count += 1;
            }
        } else if state.engine.remove(&id, false).await.is_ok() {
            count += 1;
        }
    }
    count += state.torrent_engine.clear_completed().await;
    Ok(count)
}

/// Lexically normalizes `.` and `..` components without touching the filesystem, preventing
/// `C:\Downloads\..\..\Windows` from bypassing `starts_with` (proven in `TdmFormal.Security`).
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_path_under_dir(candidate: &Path, base_dir: &Path) -> bool {
    let norm_cand = normalize_lexical_path(candidate);
    let norm_base = normalize_lexical_path(base_dir);
    if norm_cand.starts_with(&norm_base) {
        return true;
    }
    #[cfg(windows)]
    {
        let c_str = norm_cand.to_string_lossy().to_ascii_lowercase();
        let b_str = norm_base
            .to_string_lossy()
            .trim_end_matches('\\')
            .to_ascii_lowercase();
        c_str == b_str || c_str.starts_with(&format!("{b_str}\\"))
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[tauri::command]
fn open_task_folder(state: State<'_, Arc<AppState>>, path: String) -> Result<(), String> {
    let candidate = PathBuf::from(path.trim());
    let default_dir = state.settings.read().unwrap().default_output_dir.clone();
    let known_task_path = state
        .tasks
        .read()
        .unwrap()
        .iter()
        .any(|t| t.output_path.as_ref() == Some(&candidate));
    let under_default = is_path_under_dir(&candidate, &default_dir);
    if !known_task_path && !under_default {
        return Err("拒絕開啟非下載目錄內之路徑".to_string());
    }
    open_in_explorer(&candidate);
    Ok(())
}

#[tauri::command]
fn open_default_download_dir(state: State<'_, Arc<AppState>>, sub_path: Option<String>) {
    let base = state.settings.read().unwrap().default_output_dir.clone();
    let target = match sub_path {
        Some(p) if !p.trim().is_empty() => resolve_output_dir(&base, Some(Path::new(p.trim()))),
        _ => base,
    };
    open_directory(&target);
}

#[tauri::command]
async fn save_settings(
    state: State<'_, Arc<AppState>>,
    mut settings: AppSettings,
) -> Result<SettingsUpdateResult, String> {
    settings.max_connections = settings.max_connections.clamp(1, 64);
    if settings.rpc_port < 1024 {
        settings.rpc_port = 6800;
    }
    if settings.rpc_secret.trim().is_empty() {
        settings.rpc_secret = generate_rpc_secret();
    }
    settings.save()?;
    set_clipboard_watch_enabled(settings.clipboard_watch);

    let ffmpeg_opt = if settings.ffmpeg_path.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(settings.ffmpeg_path.trim()))
    };
    state.engine.set_ffmpeg_path(ffmpeg_opt);
    let ffmpeg_available = check_ffmpeg_available(&settings.ffmpeg_path);

    let bt_cfg = settings.to_torrent_config();
    let rpc_cfg = RpcConfig {
        enabled: settings.rpc_enabled,
        port: settings.rpc_port,
        secret: settings.rpc_secret.clone(),
    };
    {
        let mut guard = state.settings.write().unwrap();
        *guard = settings.clone();
    }

    state
        .rpc_controller
        .reconfigure(Arc::clone(state.inner()), rpc_cfg);

    let sink: Arc<dyn ProgressSink> = state.sink.clone();
    if let Err(e) = state.torrent_engine.reconfigure(bt_cfg, sink).await {
        tracing::warn!("BitTorrent session reconfigure warning: {e}");
    }

    Ok(SettingsUpdateResult {
        settings,
        ffmpeg_available,
    })
}

#[tauri::command]
async fn regenerate_rpc_secret(
    state: State<'_, Arc<AppState>>,
) -> Result<SettingsUpdateResult, String> {
    let mut updated = state.settings.read().unwrap().clone();
    updated.rpc_secret = generate_rpc_secret();
    updated.save()?;
    let rpc_cfg = RpcConfig {
        enabled: updated.rpc_enabled,
        port: updated.rpc_port,
        secret: updated.rpc_secret.clone(),
    };
    {
        let mut guard = state.settings.write().unwrap();
        *guard = updated.clone();
    }
    state
        .rpc_controller
        .reconfigure(Arc::clone(state.inner()), rpc_cfg);
    let ffmpeg_available = check_ffmpeg_available(&updated.ffmpeg_path);
    Ok(SettingsUpdateResult {
        settings: updated,
        ffmpeg_available,
    })
}

#[tauri::command]
async fn pick_download_folder() -> Option<String> {
    rfd::AsyncFileDialog::new()
        .pick_folder()
        .await
        .map(|h| h.path().display().to_string())
}

#[tauri::command]
async fn pick_ffmpeg_binary() -> Option<String> {
    rfd::AsyncFileDialog::new()
        .add_filter("FFmpeg 執行檔", &["exe"])
        .pick_file()
        .await
        .map(|h| h.path().display().to_string())
}

#[tauri::command]
fn register_nmh(extension_id: String) -> Result<String, String> {
    register_native_messaging(&extension_id).map(|p| p.display().to_string())
}

#[tauri::command]
fn open_hot_js_dir() -> String {
    let dir = HotJsExtractor::default_user_dir();
    open_directory(&dir);
    dir.display().to_string()
}

fn setup_tray(app: &tauri::App, state: Arc<AppState>) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "show", "顯示 TDM-RS", true, None::<&str>)?;
    let pause_item = MenuItem::with_id(app, "pause_all", "全部暫停", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "結束程式", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &pause_item, &sep, &quit_item])?;

    let icon = Image::new_owned(EMBEDDED_ICON_RGBA.to_vec(), 32, 32);

    let state_menu = Arc::clone(&state);
    let state_click = Arc::clone(&state);

    let _tray = TrayIconBuilder::with_id("tdm-tray")
        .icon(icon)
        .tooltip("TDM-RS 下載器")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app_handle, event| match event.id().as_ref() {
            "show" => state_menu.show_main_window(),
            "pause_all" => {
                let ids: Vec<TaskId> = state_menu
                    .tasks
                    .read()
                    .unwrap()
                    .iter()
                    .filter(|t| {
                        matches!(
                            t.status,
                            TaskStatus::Queued
                                | TaskStatus::Probing
                                | TaskStatus::Downloading
                                | TaskStatus::Muxing
                        ) && !t.id.0.starts_with("bt-")
                    })
                    .map(|t| t.id.clone())
                    .collect();
                let eng = Arc::clone(&state_menu.engine);
                let bt = Arc::clone(&state_menu.torrent_engine);
                let st = Arc::clone(&state_menu);
                tauri::async_runtime::spawn(async move {
                    for id in ids {
                        let _ = eng.pause(&id).await;
                    }
                    bt.pause_all().await;
                    st.send_event(AppStreamEvent::Notice {
                        level: "info".to_string(),
                        message: "已從系統匣暫停所有進行中任務".to_string(),
                    });
                });
            }
            "quit" => {
                let st = Arc::clone(&state_menu);
                let app_h = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    st.rpc_controller.shutdown();
                    st.engine.shutdown().await;
                    st.torrent_engine.shutdown().await;
                    app_h.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(move |_tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = event
            {
                state_click.show_main_window();
            }
        })
        .build(app)?;

    Ok(())
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if cfg!(not(debug_assertions)) {
        let log_dir = AppSettings::data_dir().join("logs");
        if std::fs::create_dir_all(&log_dir).is_ok() {
            let log_path = log_dir.join("tdm-gui.log");
            let truncate = std::fs::metadata(&log_path)
                .map(|m| m.len() > 5 * 1024 * 1024)
                .unwrap_or(false);
            if let Ok(file) = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(!truncate)
                .truncate(truncate)
                .open(&log_path)
            {
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(filter)
                    .with_ansi(false)
                    .with_writer(Mutex::new(file))
                    .try_init();
                return;
            }
        }
    }
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

async fn handle_ipc_inbound(state: &Arc<AppState>, msg: IpcInbound) {
    match msg {
        IpcInbound::EnqueueOne {
            item,
            auto_start,
            reply,
        } => {
            if auto_start
                && item.mime_type.as_deref() != Some("text/html")
                && let Ok(real_id) = enqueue_direct_ipc_item(state, &item).await
            {
                let _ = reply.send(NmhResponse::Accepted {
                    task_ids: vec![TaskId(real_id)],
                    message: "已加入 TDM-RS 下載佇列".to_string(),
                });
                return;
            }
            if !auto_start {
                state.show_main_window();
            }
            state.send_event(AppStreamEvent::SniffedItem { item, auto_start });
            let _ = reply.send(NmhResponse::Accepted {
                task_ids: Vec::new(),
                message: "已送交 TDM-RS 解析".to_string(),
            });
        }
        IpcInbound::EnqueueBatch {
            items,
            auto_start,
            reply,
        } => {
            let total = items.len();
            let mut task_ids = Vec::new();
            let mut forwarded = 0usize;
            let mut showed_window = false;

            for item in items {
                if auto_start
                    && item.mime_type.as_deref() != Some("text/html")
                    && let Ok(real_id) = enqueue_direct_ipc_item(state, &item).await
                {
                    task_ids.push(TaskId(real_id));
                    continue;
                }
                if !auto_start && !showed_window {
                    state.show_main_window();
                    showed_window = true;
                }
                state.send_event(AppStreamEvent::SniffedItem { item, auto_start });
                forwarded += 1;
            }

            let message = if forwarded == 0 {
                format!("已直接加入 {} 個下載任務", task_ids.len())
            } else if task_ids.is_empty() {
                format!("已送交 {forwarded} 個串流項目解析")
            } else {
                format!(
                    "已加入 {} 個下載任務，另有 {forwarded} 個項目送交解析（共 {total} 項）",
                    task_ids.len()
                )
            };
            let _ = reply.send(NmhResponse::Accepted { task_ids, message });
        }
    }
}

fn main() {
    init_logging();

    let Some(_instance_guard) = acquire_single_instance_mutex() else {
        return;
    };

    let start_minimized = std::env::args().any(|a| a == "--minimized");
    let settings = AppSettings::load();
    set_clipboard_watch_enabled(settings.clipboard_watch);
    let ffmpeg_opt = if settings.ffmpeg_path.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(settings.ffmpeg_path.trim()))
    };

    let engine = Arc::new(
        DownloadEngine::new(&AppSettings::db_path(), ffmpeg_opt)
            .expect("failed to initialize redb download engine"),
    );
    let torrent_engine = Arc::new(TorrentEngine::new(settings.to_torrent_config()));
    let registry = Arc::new(ExtractorRegistry::with_defaults(None));

    let initial_tasks: Vec<TaskDto> = engine
        .list_tasks()
        .unwrap_or_default()
        .into_iter()
        .map(|rec| {
            let buckets = if rec.status == TaskStatus::Completed {
                vec![BucketState::Done as u8; 64]
            } else {
                vec![BucketState::Pending as u8; 64]
            };
            TaskDto {
                id: rec.id,
                title: rec.plan.title().to_string(),
                filename: rec.plan.filename().to_string(),
                status: rec.status,
                downloaded_bytes: rec.downloaded_bytes,
                total_bytes: rec.total_bytes,
                speed_bps: 0,
                eta_secs: None,
                active_workers: 0,
                buckets,
                output_path: Some(rec.output_path),
                error_message: rec.error_message,
            }
        })
        .collect();

    let sink = Arc::new(TauriProgressSink::new());
    let app_state = Arc::new(AppState {
        engine,
        torrent_engine,
        registry,
        settings: RwLock::new(settings),
        tasks: RwLock::new(initial_tasks),
        channel: RwLock::new(None),
        sink: Arc::clone(&sink),
        app_handle: RwLock::new(None),
        rpc_controller: RpcServerController::new(),
        ig_crawl: Mutex::new((IgCrawlStatusDto::default(), None)),
        last_taskbar: Mutex::new((TaskbarProgressState::NoProgress, 0)),
    });
    sink.bind(Arc::clone(&app_state));

    let state_setup = Arc::clone(&app_state);

    tauri::Builder::default()
        .manage(app_state)
        .setup(move |app| {
            {
                let mut h = state_setup.app_handle.write().unwrap();
                *h = Some(app.handle().clone());
            }

            if let Err(e) = setup_tray(app, Arc::clone(&state_setup)) {
                tracing::warn!("failed to create system tray icon: {e}");
            }

            if !start_minimized
                && let Some(win) = app.get_webview_window("main")
            {
                let _ = win.show();
                let _ = win.set_focus();
            }

            // Start local Aria2-compatible JSON-RPC server (extension cloud bridge & standard Aria2 RPC)
            let initial_rpc_cfg = {
                let s = state_setup.settings.read().unwrap();
                RpcConfig {
                    enabled: s.rpc_enabled,
                    port: s.rpc_port,
                    secret: s.rpc_secret.clone(),
                }
            };
            state_setup
                .rpc_controller
                .reconfigure(Arc::clone(&state_setup), initial_rpc_cfg);

            // Start BitTorrent session asynchronously so startup stays instantaneous.
            let st_bt = Arc::clone(&state_setup);
            tauri::async_runtime::spawn(async move {
                let sink: Arc<dyn ProgressSink> = st_bt.sink.clone();
                if let Err(e) = st_bt.torrent_engine.start(sink).await {
                    tracing::warn!("BitTorrent session startup error: {e}");
                }
            });

            // Start Windows Named Pipe IPC server
            let (ipc_tx, mut ipc_rx) = mpsc::unbounded_channel::<IpcInbound>();
            spawn_named_pipe_server(ipc_tx);
            let st_ipc = Arc::clone(&state_setup);
            tauri::async_runtime::spawn(async move {
                while let Some(msg) = ipc_rx.recv().await {
                    handle_ipc_inbound(&st_ipc, msg).await;
                }
            });

            // Start Windows zero-poll clipboard listener (supports http/https + magnet:)
            let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<String>();
            start_clipboard_listener(clip_tx);
            let st_clip = Arc::clone(&state_setup);
            tauri::async_runtime::spawn(async move {
                while let Some(url) = clip_rx.recv().await {
                    let enabled = st_clip
                        .settings
                        .read()
                        .map(|s| s.clipboard_watch)
                        .unwrap_or(false);
                    if enabled {
                        st_clip.send_event(AppStreamEvent::ClipboardUrl { url });
                    }
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap,
            subscribe_events,
            probe_url,
            start_instagram_crawl_cmd,
            cancel_instagram_crawl_cmd,
            add_torrent_url,
            pick_and_add_torrent_file,
            refresh_bt_trackers,
            start_best_auto,
            start_split_dash,
            start_single_stream,
            enqueue_playlist_entry,
            enqueue_all_playlist,
            pause_task,
            resume_task,
            remove_task,
            pause_all_tasks,
            resume_all_tasks,
            retry_failed_tasks,
            clear_completed_tasks,
            open_task_folder,
            open_default_download_dir,
            save_settings,
            regenerate_rpc_secret,
            pick_download_folder,
            pick_ffmpeg_binary,
            register_nmh,
            open_hot_js_dir,
        ])
        .run(tauri::generate_context!())
        .expect("error while running TDM-RS Tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ThemeMode;

    #[test]
    fn settings_default_theme_and_bt_defaults_are_backwards_compatible() {
        let legacy_json = r#"{
            "default_output_dir": "C:\\Downloads",
            "max_connections": 16,
            "speed_limit_kbps": null,
            "proxy": "",
            "ffmpeg_path": "",
            "clipboard_watch": true,
            "extension_id": ""
        }"#;
        let parsed: AppSettings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.theme_mode, ThemeMode::Obsidian);
        assert!(parsed.bt_enable_dht);
        assert!(parsed.bt_enable_lsd);
        assert!(parsed.bt_enable_upnp);
        assert!(parsed.bt_auto_trackers);
        assert!(!parsed.bt_extra_trackers.is_empty());
        assert!(parsed.rpc_enabled);
        assert_eq!(parsed.rpc_port, 6800);
        assert!(parsed.rpc_secret.is_empty());
    }

    #[test]
    fn taskbar_aggregate_tracks_active_paused_and_idle_states() {
        let active = TaskDto {
            id: TaskId::new(),
            title: "t".to_string(),
            filename: "t.mp4".to_string(),
            status: TaskStatus::Downloading,
            downloaded_bytes: 500,
            total_bytes: Some(1000),
            speed_bps: 100,
            eta_secs: Some(5),
            active_workers: 4,
            buckets: vec![0; 64],
            output_path: None,
            error_message: None,
        };
        assert_eq!(
            compute_aggregate_taskbar(&[active]),
            (500, 1000, TaskbarProgressState::Normal)
        );
        assert_eq!(
            compute_aggregate_taskbar(&[]),
            (0, 0, TaskbarProgressState::NoProgress)
        );
    }

    #[test]
    fn open_task_folder_blocks_parent_directory_traversal() {
        let base = PathBuf::from(r"C:\Users\TOBY\Downloads");
        let safe_inside = PathBuf::from(r"C:\Users\TOBY\Downloads\Instagram\demo.jpg");
        let evil_escape = PathBuf::from(r"C:\Users\TOBY\Downloads\..\..\..\Windows\System32\cmd.exe");
        assert!(is_path_under_dir(&safe_inside, &base));
        assert!(!is_path_under_dir(&evil_escape, &base));
    }

    #[test]
    fn rpc_sandbox_rejects_root_relative_and_escapes_reserved_segments() {
        let base = PathBuf::from(r"C:\Users\TOBY\Downloads");
        let resolved = resolve_output_dir(&base, Some(Path::new("CON/sub . ")));
        assert_eq!(resolved, base.join("_CON").join("sub"));
        assert_eq!(
            resolve_output_dir(&base, Some(Path::new(r"\Windows\System32"))),
            base
        );
    }
}
