use std::path::Path;

use async_trait::async_trait;
use url::Url;

use crate::error::{EngineError, ExtractError};
use crate::model::{ExtractContext, ExtractionResult};
use crate::state::ProgressSnapshot;

/// Contract implemented by all protocol/site extractors in `tdm-extractor`.
#[async_trait]
pub trait SiteExtractor: Send + Sync {
    fn name(&self) -> &'static str;

    /// Higher priority runs earlier; site-specific extractors should use > 0, generic probe <= 0.
    fn priority(&self) -> i32 {
        0
    }

    fn can_handle(&self, url: &Url) -> bool;

    async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError>;
}

/// Contract implemented by media muxers (e.g. `ffmpeg.exe` sidecar or pure-Rust muxer).
#[async_trait]
pub trait Muxer: Send + Sync {
    async fn is_available(&self) -> bool;

    async fn mux(
        &self,
        video_path: &Path,
        audio_path: &Path,
        output_path: &Path,
        container: &str,
    ) -> Result<(), EngineError>;
}

/// Push sink used by `tdm-engine` to emit throttled UI/CLI progress updates.
pub trait ProgressSink: Send + Sync {
    fn on_progress(&self, snapshot: ProgressSnapshot);
}
