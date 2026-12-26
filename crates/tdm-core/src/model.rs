use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

static NEXT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Opaque string-backed identifier safe across Rust, `redb`, and JavaScript JSON (avoids u64 precision loss).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TaskId(pub String);

impl TaskId {
    /// Generates a process-unique lexicographically sortable task ID.
    pub fn new() -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let seq = NEXT_ID_SEQ.fetch_add(1, Ordering::Relaxed);
        Self(format!("tdm-{now_ms:013x}-{seq:04x}"))
    }
}

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Browser or user context forwarded to extractors.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtractContext {
    pub headers: HashMap<String, String>,
    pub proxy: Option<String>,
    pub page_title: Option<String>,
}

/// Transport protocol of an extracted stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamProtocol {
    DirectHttp,
    HlsM3u8,
    DashMpd,
}

/// Media track role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaType {
    VideoOnly,
    AudioOnly,
    Muxed,
    Unknown,
}

/// Supported stream segment encryption methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AesMethod {
    None,
    Aes128,
}

/// Encryption key metadata for HLS/segmented streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AesKeyInfo {
    pub method: AesMethod,
    pub key_uri: Url,
    pub iv: Option<[u8; 16]>,
}

/// Inclusive byte sub-range within a resource (`offset..offset + length`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

/// One downloadable media segment (HLS `.ts`/`.m4s` or DASH segment).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentSpec {
    pub index: u64,
    pub url: Url,
    pub byte_range: Option<ByteRange>,
    pub duration_secs: Option<f64>,
    pub aes_key: Option<AesKeyInfo>,
}

/// Underlying downloadable source representation consumed by `tdm-engine`.
///
/// Keeping parsed segments here ensures `tdm-engine` stays decoupled from `m3u8-rs` and `quick-xml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MediaSource {
    Direct {
        url: Url,
        expected_size: Option<u64>,
        accept_ranges: Option<bool>,
    },
    Segmented {
        init_segment: Option<SegmentSpec>,
        segments: Vec<SegmentSpec>,
        is_live: bool,
    },
}

/// Normalized media stream candidate with per-stream HTTP headers preserved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaStream {
    pub id: String,
    pub label: String,
    pub url: Url,
    pub protocol: StreamProtocol,
    pub media_type: MediaType,
    pub container: String,
    pub resolution: Option<(u32, u32)>,
    pub fps: Option<f32>,
    pub bitrate_bps: Option<u64>,
    pub codecs: Option<String>,
    pub estimated_size: Option<u64>,
    pub headers: HashMap<String, String>,
    pub source: MediaSource,
}

/// Entry inside a multi-video playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub index: usize,
    pub title: String,
    pub url: Url,
    pub duration_secs: Option<u64>,
}

/// Output produced by a `SiteExtractor` before stream selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExtractionResult {
    Single {
        title: String,
        webpage_url: Url,
        thumbnail_url: Option<Url>,
        duration_secs: Option<u64>,
        suggested_filename: Option<String>,
        streams: Vec<MediaStream>,
    },
    Playlist {
        title: String,
        webpage_url: Url,
        entries: Vec<PlaylistEntry>,
    },
}

/// Per-task runtime execution configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskConfig {
    pub output_dir: PathBuf,
    pub max_connections: u16,
    pub speed_limit_bps: Option<u64>,
    pub proxy: Option<String>,
    pub retry_limit: u32,
}

impl TaskConfig {
    pub fn clamped_connections(&self) -> usize {
        self.max_connections.clamp(1, 64) as usize
    }
}

/// Resolved execution plan handed off from extractor/UI to `tdm-engine`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DownloadPlan {
    SingleFile {
        title: String,
        filename: String,
        stream: MediaStream,
        config: TaskConfig,
    },
    SplitDash {
        title: String,
        filename: String,
        video: MediaStream,
        audio: MediaStream,
        target_container: String,
        config: TaskConfig,
    },
}

impl DownloadPlan {
    pub fn title(&self) -> &str {
        match self {
            Self::SingleFile { title, .. } | Self::SplitDash { title, .. } => title,
        }
    }

    pub fn filename(&self) -> &str {
        match self {
            Self::SingleFile { filename, .. } | Self::SplitDash { filename, .. } => filename,
        }
    }

    pub fn config(&self) -> &TaskConfig {
        match self {
            Self::SingleFile { config, .. } | Self::SplitDash { config, .. } => config,
        }
    }
}
