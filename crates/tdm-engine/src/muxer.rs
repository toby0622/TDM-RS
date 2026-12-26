use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use tdm_core::{EngineError, Muxer};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// Muxer backed by an external `ffmpeg.exe` binary using lossless `-c copy`.
#[derive(Debug, Clone, Default)]
pub struct FfmpegMuxer {
    explicit_path: Arc<RwLock<Option<PathBuf>>>,
}

impl FfmpegMuxer {
    pub fn new(explicit_path: Option<PathBuf>) -> Self {
        Self {
            explicit_path: Arc::new(RwLock::new(explicit_path)),
        }
    }

    pub fn set_explicit_path(&self, path: Option<PathBuf>) {
        if let Ok(mut guard) = self.explicit_path.write() {
            *guard = path;
        }
    }

    pub fn resolve_binary(&self) -> Option<PathBuf> {
        if let Ok(guard) = self.explicit_path.read()
            && let Some(p) = guard.as_ref()
            && p.is_file()
        {
            return Some(p.clone());
        }

        let bin_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sidecar = dir.join(bin_name);
            if sidecar.is_file() {
                return Some(sidecar);
            }
            // Workspace dev fallback: target/{debug,release}/../../tools/ffmpeg/ffmpeg.exe
            if let Some(root) = dir.parent().and_then(|p| p.parent()) {
                let ws_tool = root.join("tools").join("ffmpeg").join(bin_name);
                if ws_tool.is_file() {
                    return Some(ws_tool);
                }
            }
        }

        let cwd_tool = PathBuf::from("tools").join("ffmpeg").join(bin_name);
        if cwd_tool.is_file() {
            return Some(cwd_tool);
        }

        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }
    /// Runs lossless FFmpeg muxing while honoring `cancel` and killing child processes on drop/cancel.
    pub async fn mux_cancellable(
        &self,
        video_path: &Path,
        audio_path: &Path,
        output_path: &Path,
        container: &str,
        cancel: &CancellationToken,
    ) -> Result<(), EngineError> {
        let ffmpeg = self.resolve_binary().ok_or_else(|| {
            EngineError::Muxer(
                "ffmpeg executable not found (place ffmpeg.exe next to tdm-gui.exe or add it to PATH)"
                    .to_string(),
            )
        })?;

        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut cmd = Command::new(&ffmpeg);
        cmd.arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-y")
            .arg("-i")
            .arg(video_path)
            .arg("-i")
            .arg(audio_path)
            .arg("-c")
            .arg("copy");

        if matches!(container.to_ascii_lowercase().as_str(), "mp4" | "m4a" | "mov") {
            cmd.arg("-movflags").arg("+faststart");
        }

        cmd.arg(output_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| EngineError::Muxer(format!("spawn ffmpeg: {e}")))?;

        // Drain stderr concurrently so ffmpeg never deadlocks on a full Windows 4 KiB pipe buffer.
        let stderr_task = child.stderr.take().map(|stderr| {
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut reader = stderr.take(64 * 1024);
                let mut buf = Vec::new();
                let _ = reader.read_to_end(&mut buf).await;
                String::from_utf8_lossy(&buf).into_owned()
            })
        });

        let status = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                if let Some(t) = stderr_task {
                    t.abort();
                }
                let _ = std::fs::remove_file(output_path);
                return Err(EngineError::Cancelled);
            }
            res = child.wait() => {
                res.map_err(|e| EngineError::Muxer(format!("wait ffmpeg: {e}")))?
            }
        };

        let err_buf = match stderr_task {
            Some(t) => t.await.unwrap_or_default(),
            None => String::new(),
        };

        if !status.success() {
            let _ = std::fs::remove_file(output_path);
            return Err(EngineError::Muxer(format!(
                "ffmpeg exited with {}: {}",
                status,
                err_buf.trim()
            )));
        }

        Ok(())
    }
}

#[async_trait]
impl Muxer for FfmpegMuxer {
    async fn is_available(&self) -> bool {
        self.resolve_binary().is_some()
    }

    async fn mux(
        &self,
        video_path: &Path,
        audio_path: &Path,
        output_path: &Path,
        container: &str,
    ) -> Result<(), EngineError> {
        let never = CancellationToken::new();
        self.mux_cancellable(video_path, audio_path, output_path, container, &never)
            .await
    }
}
