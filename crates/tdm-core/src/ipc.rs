use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::model::TaskId;

/// Named pipe name used between `tdm-nmh.exe` and `tdm-gui.exe` on Windows.
pub const WINDOWS_NAMED_PIPE_PATH: &str = r"\\.\pipe\tdm_fast_ipc";

/// Native messaging host ID registered under HKCU NativeMessagingHosts.
pub const NATIVE_HOST_NAME: &str = "com.tdmfast.host";

/// A single sniffed media candidate captured by the browser extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SniffedMediaItem {
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub suggested_filename: Option<String>,
    pub page_title: Option<String>,
    pub mime_type: Option<String>,
    pub size_hint: Option<u64>,
    #[serde(default)]
    pub sub_dir: Option<String>,
}

/// Request sent from browser extension -> `tdm-nmh` -> `tdm-gui`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NmhRequest {
    Ping,
    EnqueueUrl {
        url: String,
        #[serde(default)]
        headers: HashMap<String, String>,
        suggested_filename: Option<String>,
        page_title: Option<String>,
        mime_type: Option<String>,
        #[serde(default)]
        auto_start: bool,
    },
    EnqueueBatch {
        items: Vec<SniffedMediaItem>,
        #[serde(default)]
        auto_start: bool,
    },
}

/// Response returned from `tdm-gui` -> `tdm-nmh` -> browser extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NmhResponse {
    Pong {
        version: String,
    },
    Accepted {
        task_ids: Vec<TaskId>,
        message: String,
    },
    Error {
        message: String,
    },
}
