use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::{DownloadPlan, TaskId};

/// Lifecycle state of a download task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskStatus {
    Queued,
    Probing,
    Downloading,
    Muxing,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Compact cell status for the 64-bucket heatmap visualization.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BucketState {
    Pending = 0,
    Active = 1,
    Done = 2,
    Retrying = 3,
}

impl From<u8> for BucketState {
    fn from(value: u8) -> Self {
        match value {
            1 => Self::Active,
            2 => Self::Done,
            3 => Self::Retrying,
            _ => Self::Pending,
        }
    }
}

/// High-frequency progress snapshot streamed to `tdm-gui`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressSnapshot {
    pub task_id: TaskId,
    pub title: String,
    pub filename: String,
    pub status: TaskStatus,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub active_workers: u16,
    /// Fixed 64-entry summary of chunk/segment completion states (`BucketState as u8`).
    pub buckets: Vec<u8>,
    pub output_path: Option<PathBuf>,
    pub error_message: Option<String>,
}

/// Persistent task metadata stored in `redb`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: TaskId,
    pub plan: DownloadPlan,
    pub status: TaskStatus,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub output_path: PathBuf,
    pub error_message: Option<String>,
}
