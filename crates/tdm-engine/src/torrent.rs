use std::collections::HashSet;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, ConnectionOptions, DhtSessionConfig, ListenerMode,
    ListenerOptions, ManagedTorrent, Session, SessionOptions, SessionPersistenceConfig,
    TorrentStatsState,
};

type TorrentHandle = Arc<ManagedTorrent>;
use tdm_core::{BucketState, ProgressSink, ProgressSnapshot, TaskId, TaskStatus};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use url::Url;

/// Curated high-availability public trackers (UDP + HTTP/HTTPS) inspired by
/// ngosang/trackerslist & XIU2/TrackersListCollection (qBittorrent Enhanced defaults).
pub const DEFAULT_PUBLIC_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://explodie.org:6969/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://tracker.dler.org:6969/announce",
    "udp://tracker.tiny-vps.com:6969/announce",
    "udp://tracker.bittor.pw:1337/announce",
    "udp://tracker1.bt.moack.co.kr:80/announce",
    "udp://tracker.tryhackx.org:6969/announce",
    "udp://tracker.srv00.com:6969/announce",
    "udp://retracker01-msk-virt.corbina.net:80/announce",
    "udp://p4p.arenabg.com:1337/announce",
    "http://tracker.opentrackr.org:1337/announce",
    "https://tracker.tamersunion.org:443/announce",
    "https://tracker.gbitt.info:443/announce",
    "http://tracker.bt4g.com:2095/announce",
];

/// Remote public tracker list mirrors for one-click refresh.
pub const TRACKER_LIST_SOURCES: &[&str] = &[
    "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt",
    "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best.txt",
    "https://cf.trackerslist.com/best.txt",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentEngineConfig {
    pub default_output_dir: PathBuf,
    pub persistence_dir: PathBuf,
    pub enable_dht: bool,
    pub enable_lsd: bool,
    pub enable_upnp: bool,
    pub socks_proxy: Option<String>,
    pub blocklist_url: Option<String>,
    pub download_limit_bps: Option<u64>,
    pub upload_limit_bps: Option<u64>,
    pub auto_trackers: bool,
    pub trackers: Vec<String>,
    pub peer_limit: Option<usize>,
}

impl Default for TorrentEngineConfig {
    fn default() -> Self {
        Self {
            default_output_dir: PathBuf::from("."),
            persistence_dir: PathBuf::from(".tdm-bt-session"),
            enable_dht: true,
            enable_lsd: true,
            enable_upnp: true,
            socks_proxy: None,
            blocklist_url: None,
            download_limit_bps: None,
            upload_limit_bps: None,
            auto_trackers: true,
            trackers: default_public_trackers(),
            peer_limit: Some(128),
        }
    }
}

pub fn default_public_trackers() -> Vec<String> {
    DEFAULT_PUBLIC_TRACKERS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Returns `true` for magnet URIs, bare 40-char hex BTv1 info-hashes, or `.torrent` URLs/paths.
pub fn is_torrent_or_magnet(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:?") || lower.starts_with("magnet:") {
        return true;
    }
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if let Ok(url) = Url::parse(trimmed) {
        if url.path().to_ascii_lowercase().ends_with(".torrent") {
            return true;
        }
    } else if lower.ends_with(".torrent") {
        return true;
    }
    false
}

/// Parses newline-delimited tracker lists (ngosang/XIU2 format), returning valid deduplicated URLs.
pub fn parse_tracker_lines(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Ok(parsed) = Url::parse(trimmed)
            && matches!(parsed.scheme(), "udp" | "http" | "https" | "wss" | "ws")
        {
            let norm = parsed.to_string();
            if seen.insert(norm.clone()) {
                out.push(norm);
            }
        }
    }
    out
}

/// Fetches the latest high-availability public tracker list from curated mirrors.
pub async fn fetch_remote_trackers(proxy: Option<&str>) -> Result<Vec<String>, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("TDM-RS/0.1");
    if let Some(p) = proxy.map(str::trim).filter(|s| !s.is_empty()) {
        let px = reqwest::Proxy::all(p).map_err(|e| format!("無效代理設定：{e}"))?;
        builder = builder.proxy(px);
    }
    let client = builder
        .build()
        .map_err(|e| format!("建立 HTTP 用戶端失敗：{e}"))?;

    let mut last_err = String::from("所有 Tracker 清單來源皆無法連線");
    for src in TRACKER_LIST_SOURCES {
        match client.get(*src).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(body) = resp.text().await {
                    let parsed = parse_tracker_lines(&body);
                    if !parsed.is_empty() {
                        return Ok(parsed);
                    }
                }
            }
            Ok(resp) => {
                last_err = format!("{src} 回傳 HTTP {}", resp.status());
            }
            Err(e) => {
                last_err = format!("{src}: {e}");
            }
        }
    }

    Err(last_err)
}

/// Pure-Rust BitTorrent engine wrapping `librqbit::Session` with DHT, LSD (LAN discovery),
/// UPnP + TCP/uTP, public tracker acceleration, optional SOCKS5 proxy, and IP blocklist.
pub struct TorrentEngine {
    session: RwLock<Option<Arc<Session>>>,
    config: RwLock<TorrentEngineConfig>,
    reporter: RwLock<Option<JoinHandle<()>>>,
    init_lock: tokio::sync::Mutex<()>,
}

impl TorrentEngine {
    pub fn new(config: TorrentEngineConfig) -> Self {
        Self {
            session: RwLock::new(None),
            config: RwLock::new(config),
            reporter: RwLock::new(None),
            init_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Initializes the underlying `librqbit::Session` (restoring persisted torrents) and starts
    /// pushing live snapshots to `sink`.
    pub async fn start(&self, sink: Arc<dyn ProgressSink>) -> Result<(), String> {
        let _guard = self.init_lock.lock().await;
        if self.session.read().await.is_some() {
            return Ok(());
        }
        let cfg = self.config.read().await.clone();
        let sess = create_session(&cfg).await?;
        {
            let mut guard = self.session.write().await;
            *guard = Some(Arc::clone(&sess));
        }
        self.restart_reporter(sess, sink).await;
        Ok(())
    }

    /// Applies updated configuration. Rate limits apply live; network/proxy/DHT/LSD/UPnP/tracker
    /// changes cleanly recreate the session while preserving persisted torrents.
    pub async fn reconfigure(
        &self,
        new_cfg: TorrentEngineConfig,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<(), String> {
        let _guard = self.init_lock.lock().await;
        let old_cfg = self.config.read().await.clone();
        let needs_restart = old_cfg.enable_dht != new_cfg.enable_dht
            || old_cfg.enable_lsd != new_cfg.enable_lsd
            || old_cfg.enable_upnp != new_cfg.enable_upnp
            || old_cfg.socks_proxy != new_cfg.socks_proxy
            || old_cfg.blocklist_url != new_cfg.blocklist_url
            || old_cfg.auto_trackers != new_cfg.auto_trackers
            || old_cfg.trackers != new_cfg.trackers
            || old_cfg.peer_limit != new_cfg.peer_limit
            || old_cfg.default_output_dir != new_cfg.default_output_dir;

        if needs_restart {
            let old = self.session.write().await.take();
            if let Some(prev) = old {
                prev.stop().await;
            }
            if let Some(handle) = self.reporter.write().await.take() {
                handle.abort();
            }
            match create_session(&new_cfg).await {
                Ok(sess) => {
                    *self.config.write().await = new_cfg;
                    *self.session.write().await = Some(Arc::clone(&sess));
                    self.restart_reporter(sess, sink).await;
                }
                Err(err) => {
                    // Roll back to previous config/session so BT does not remain dead until restart.
                    if let Ok(restored) = create_session(&old_cfg).await {
                        *self.session.write().await = Some(Arc::clone(&restored));
                        self.restart_reporter(restored, sink).await;
                    }
                    return Err(err);
                }
            }
        } else {
            *self.config.write().await = new_cfg.clone();
            if let Some(sess) = self.session.read().await.as_ref() {
                sess.ratelimits
                    .set_download_bps(to_nonzero_u32(new_cfg.download_limit_bps));
                sess.ratelimits
                    .set_upload_bps(to_nonzero_u32(new_cfg.upload_limit_bps));
            }
        }
        Ok(())
    }

    /// Gracefully stops the BitTorrent session and telemetry reporter on app shutdown.
    pub async fn shutdown(&self) {
        if let Some(handle) = self.reporter.write().await.take() {
            handle.abort();
        }
        if let Some(sess) = self.session.write().await.take() {
            sess.stop().await;
        }
    }

    async fn ensure_session(&self, sink: Arc<dyn ProgressSink>) -> Result<Arc<Session>, String> {
        if let Some(sess) = self.session.read().await.as_ref() {
            return Ok(Arc::clone(sess));
        }
        self.start(sink).await?;
        self.session
            .read()
            .await
            .as_ref()
            .cloned()
            .ok_or_else(|| "BitTorrent 引擎初始化失敗".to_string())
    }

    async fn restart_reporter(&self, sess: Arc<Session>, sink: Arc<dyn ProgressSink>) {
        if let Some(prev) = self.reporter.write().await.take() {
            prev.abort();
        }
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(333));
            loop {
                ticker.tick().await;
                if sess.cancellation_token().is_cancelled() {
                    break;
                }
                let snapshots = collect_snapshots(&sess);
                for snap in snapshots {
                    sink.on_progress(snap);
                }
            }
        });
        *self.reporter.write().await = Some(handle);
    }

    pub async fn add_magnet_or_url(
        &self,
        url: &str,
        output_dir: Option<PathBuf>,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<TaskId, String> {
        let sess = self.ensure_session(Arc::clone(&sink)).await?;
        let opts = self.build_add_opts(output_dir).await;
        let resp = sess
            .add_torrent(AddTorrent::from_url(url.trim()), Some(opts))
            .await
            .map_err(|e| format!("加入磁力/種子失敗：{e:#}"))?;
        let handle = resp
            .into_handle()
            .ok_or_else(|| "無法取得種子控制句柄".to_string())?;
        let snap = snapshot_for_torrent(&handle);
        let id = snap.task_id.clone();
        sink.on_progress(snap);
        Ok(id)
    }

    pub async fn add_torrent_file(
        &self,
        path: &PathBuf,
        output_dir: Option<PathBuf>,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<TaskId, String> {
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| format!("讀取 .torrent 檔案失敗：{e}"))?;
        let sess = self.ensure_session(Arc::clone(&sink)).await?;
        let opts = self.build_add_opts(output_dir).await;
        let resp = sess
            .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await
            .map_err(|e| format!("解析 .torrent 檔案失敗：{e:#}"))?;
        let handle = resp
            .into_handle()
            .ok_or_else(|| "無法取得種子控制句柄".to_string())?;
        let snap = snapshot_for_torrent(&handle);
        let id = snap.task_id.clone();
        sink.on_progress(snap);
        Ok(id)
    }

    async fn build_add_opts(&self, output_dir: Option<PathBuf>) -> AddTorrentOptions {
        let cfg = self.config.read().await;
        let trackers = if cfg.auto_trackers && !cfg.trackers.is_empty() {
            Some(cfg.trackers.clone())
        } else {
            None
        };
        AddTorrentOptions {
            overwrite: true,
            output_folder: output_dir.map(|p| p.to_string_lossy().into_owned()),
            trackers,
            peer_limit: cfg.peer_limit,
            ..Default::default()
        }
    }

    pub async fn list_snapshots(&self) -> Vec<ProgressSnapshot> {
        let guard = self.session.read().await;
        match guard.as_ref() {
            Some(sess) => collect_snapshots(sess),
            None => Vec::new(),
        }
    }

    pub async fn pause(&self, task_id: &TaskId) -> Result<(), String> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or_else(|| "BitTorrent 引擎尚未啟動".to_string())?;
        let handle = find_torrent_by_task_id(&sess, task_id)
            .ok_or_else(|| format!("找不到 BT 任務：{}", task_id.0))?;
        sess.pause(&handle)
            .await
            .map_err(|e| format!("暫停 BT 任務失敗：{e:#}"))
    }

    pub async fn resume(&self, task_id: &TaskId) -> Result<(), String> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or_else(|| "BitTorrent 引擎尚未啟動".to_string())?;
        let handle = find_torrent_by_task_id(&sess, task_id)
            .ok_or_else(|| format!("找不到 BT 任務：{}", task_id.0))?;
        sess.unpause(&handle)
            .await
            .map_err(|e| format!("繼續 BT 任務失敗：{e:#}"))
    }

    pub async fn remove(&self, task_id: &TaskId, delete_files: bool) -> Result<(), String> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or_else(|| "BitTorrent 引擎尚未啟動".to_string())?;
        let handle = find_torrent_by_task_id(&sess, task_id)
            .ok_or_else(|| format!("找不到 BT 任務：{}", task_id.0))?;
        sess.delete(TorrentIdOrHash::Id(handle.id()), delete_files)
            .await
            .map_err(|e| format!("移除 BT 任務失敗：{e:#}"))
    }

    pub async fn clear_completed(&self) -> usize {
        let Some(sess) = self.session.read().await.clone() else {
            return 0;
        };
        let done_ids: Vec<usize> = sess.with_torrents(|iter| {
            let mut ids = Vec::new();
            for (id, handle) in iter {
                if handle.stats().finished {
                    ids.push(id);
                }
            }
            ids
        });
        let mut count = 0;
        for id in done_ids {
            if sess.delete(TorrentIdOrHash::Id(id), false).await.is_ok() {
                count += 1;
            }
        }
        count
    }

    pub async fn pause_all(&self) {
        let Some(sess) = self.session.read().await.clone() else {
            return;
        };
        let handles: Vec<TorrentHandle> = sess.with_torrents(|iter| {
            let mut out = Vec::new();
            for (_, h) in iter {
                out.push(h.clone());
            }
            out
        });
        for h in handles {
            let _ = sess.pause(&h).await;
        }
    }
}

async fn create_session(cfg: &TorrentEngineConfig) -> Result<Arc<Session>, String> {
    let _ = std::fs::create_dir_all(&cfg.default_output_dir);
    let _ = std::fs::create_dir_all(&cfg.persistence_dir);

    let trackers: HashSet<Url> = if cfg.auto_trackers {
        cfg.trackers
            .iter()
            .filter_map(|raw| Url::parse(raw.trim()).ok())
            .collect()
    } else {
        HashSet::new()
    };

    let socks_proxy = cfg
        .socks_proxy
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("socks5://") || s.starts_with("socks5h://"))
        .map(ToOwned::to_owned);

    let blocklist_url = cfg
        .blocklist_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let opts = SessionOptions {
        dht: if cfg.enable_dht {
            Some(DhtSessionConfig::default())
        } else {
            None
        },
        disable_local_service_discovery: !cfg.enable_lsd,
        fastresume: true,
        persistence: Some(SessionPersistenceConfig::Json {
            folder: Some(cfg.persistence_dir.clone()),
        }),
        listen: Some(ListenerOptions {
            mode: ListenerMode::TcpAndUtp,
            enable_upnp_port_forwarding: cfg.enable_upnp,
            ..Default::default()
        }),
        connect: Some(ConnectionOptions {
            proxy_url: socks_proxy,
            enable_tcp: true,
            peer_opts: None,
        }),
        ratelimits: LimitsConfig {
            download_bps: to_nonzero_u32(cfg.download_limit_bps),
            upload_bps: to_nonzero_u32(cfg.upload_limit_bps),
        },
        blocklist_url,
        trackers,
        peer_limit: cfg.peer_limit,
        client_name_and_version: Some("TDM-RS 0.1.0".to_string()),
        ..Default::default()
    };

    Session::new_with_opts(cfg.default_output_dir.clone(), opts)
        .await
        .map_err(|e| format!("初始化 BitTorrent Session 失敗：{e:#}"))
}

fn to_nonzero_u32(bps: Option<u64>) -> Option<NonZeroU32> {
    bps.and_then(|v| {
        let clamped = v.min(u32::MAX as u64) as u32;
        NonZeroU32::new(clamped)
    })
}

fn task_id_for_torrent(handle: &TorrentHandle) -> TaskId {
    TaskId(format!("bt-{}", handle.info_hash().as_string()))
}

fn find_torrent_by_task_id(sess: &Session, task_id: &TaskId) -> Option<TorrentHandle> {
    let target_hash = task_id.0.strip_prefix("bt-")?;
    sess.with_torrents(|iter| {
        for (_, h) in iter {
            if h.info_hash().as_string().eq_ignore_ascii_case(target_hash) {
                return Some(h.clone());
            }
        }
        None
    })
}

fn collect_snapshots(sess: &Session) -> Vec<ProgressSnapshot> {
    sess.with_torrents(|iter| {
        let mut out = Vec::new();
        for (_, h) in iter {
            out.push(snapshot_for_torrent(h));
        }
        out
    })
}

fn snapshot_for_torrent(handle: &TorrentHandle) -> ProgressSnapshot {
    let stats = handle.stats();
    let hash_str = handle.info_hash().as_string();
    let display_name = handle
        .name()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("magnet-{}", &hash_str[..hash_str.len().min(12)]));

    let status = if stats.finished {
        TaskStatus::Completed
    } else {
        match stats.state {
            TorrentStatsState::Initializing { paused: true } | TorrentStatsState::Paused => {
                TaskStatus::Paused
            }
            TorrentStatsState::Initializing { paused: false } => TaskStatus::Probing,
            TorrentStatsState::Live => TaskStatus::Downloading,
            TorrentStatsState::Error => TaskStatus::Failed,
        }
    };

    let (speed_bps, active_workers) = if let Some(ref live) = stats.live {
        let spd = live.download_speed.as_bytes();
        let peers = live.snapshot.peer_stats.live.min(u16::MAX as u32) as u16;
        (spd, peers)
    } else {
        (0, 0)
    };

    let total_bytes = (stats.total_bytes > 0).then_some(stats.total_bytes);
    let eta_secs = if status == TaskStatus::Downloading && speed_bps > 0 {
        total_bytes.map(|tot| tot.saturating_sub(stats.progress_bytes) / speed_bps)
    } else {
        None
    };

    let buckets = build_bt_buckets(stats.progress_bytes, stats.total_bytes, status, active_workers);

    ProgressSnapshot {
        task_id: task_id_for_torrent(handle),
        title: display_name.clone(),
        filename: display_name,
        status,
        downloaded_bytes: stats.progress_bytes,
        total_bytes,
        speed_bps,
        eta_secs,
        active_workers,
        buckets,
        output_path: Some(handle.output_folder().to_path_buf()),
        error_message: stats.error,
    }
}

/// Projects BitTorrent piece/byte completion into the unified 64-block visualization grid.
pub fn build_bt_buckets(
    progress_bytes: u64,
    total_bytes: u64,
    status: TaskStatus,
    active_peers: u16,
) -> Vec<u8> {
    if status == TaskStatus::Completed {
        return vec![BucketState::Done as u8; 64];
    }
    let mut out = vec![BucketState::Pending as u8; 64];
    if total_bytes == 0 {
        if status == TaskStatus::Downloading || status == TaskStatus::Probing {
            out[0] = BucketState::Active as u8;
        }
        return out;
    }

    let filled = (((progress_bytes.min(total_bytes) as u128) * 64) / (total_bytes as u128)) as usize;
    let filled = filled.min(64);
    for slot in out.iter_mut().take(filled) {
        *slot = BucketState::Done as u8;
    }
    if status == TaskStatus::Downloading && filled < 64 {
        let active_span = (active_peers as usize).clamp(1, 4).min(64 - filled);
        for slot in out.iter_mut().skip(filled).take(active_span) {
            *slot = BucketState::Active as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_magnet_infohash_and_torrent_urls() {
        assert!(is_torrent_or_magnet(
            "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862"
        ));
        assert!(is_torrent_or_magnet(
            "cab507494d02ebb1178b38f2e9d7be299c86b862"
        ));
        assert!(is_torrent_or_magnet(
            "https://releases.ubuntu.com/24.04/ubuntu.iso.torrent"
        ));
        assert!(is_torrent_or_magnet(r"C:\Downloads\sample.torrent"));
        assert!(!is_torrent_or_magnet("https://example.com/video.mp4"));
    }

    #[test]
    fn parses_and_deduplicates_tracker_lists() {
        let raw = "
            # comment line
            udp://tracker.opentrackr.org:1337/announce

            http://tracker.opentrackr.org:1337/announce
            udp://tracker.opentrackr.org:1337/announce
            not-a-url
        ";
        let list = parse_tracker_lines(raw);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], "udp://tracker.opentrackr.org:1337/announce");
        assert_eq!(list[1], "http://tracker.opentrackr.org:1337/announce");
    }

    #[test]
    fn builds_64_block_bt_buckets() {
        let b = build_bt_buckets(500, 1000, TaskStatus::Downloading, 3);
        assert_eq!(b.len(), 64);
        assert_eq!(b.iter().filter(|&&x| x == BucketState::Done as u8).count(), 32);
        assert_eq!(
            b.iter().filter(|&&x| x == BucketState::Active as u8).count(),
            3
        );
    }
}
