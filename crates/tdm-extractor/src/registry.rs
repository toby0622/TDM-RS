use std::path::PathBuf;
use std::sync::Arc;

use tdm_core::{
    DownloadPlan, ExtractContext, ExtractError, ExtractionResult, MediaStream, MediaType,
    SiteExtractor, TaskConfig,
};
use url::Url;

use crate::js_sandbox::JsSandbox;
use crate::probe::GenericProbeExtractor;
use crate::sites::bilibili::BilibiliExtractor;
use crate::sites::cloud_drives::CloudDriveExtractor;
use crate::sites::hot_js::HotJsExtractor;
use crate::sites::instagram::InstagramExtractor;
use crate::sites::youtube::YouTubeExtractor;

/// Ordered registry of built-in and hot-loadable `SiteExtractor` implementations.
pub struct ExtractorRegistry {
    extractors: Vec<Arc<dyn SiteExtractor>>,
}

impl ExtractorRegistry {
    pub fn with_defaults(hot_js_dir: Option<PathBuf>) -> Self {
        let sandbox = JsSandbox::new();
        let js_dir = hot_js_dir.unwrap_or_else(HotJsExtractor::default_user_dir);

        let mut list: Vec<Arc<dyn SiteExtractor>> = vec![
            Arc::new(HotJsExtractor::new(js_dir, sandbox.clone())),
            Arc::new(InstagramExtractor),
            Arc::new(CloudDriveExtractor),
            Arc::new(BilibiliExtractor),
            Arc::new(YouTubeExtractor::new(sandbox)),
            Arc::new(GenericProbeExtractor),
        ];
        list.sort_by_key(|e| std::cmp::Reverse(e.priority()));
        Self { extractors: list }
    }

    pub fn register(&mut self, extractor: Arc<dyn SiteExtractor>) {
        self.extractors.push(extractor);
        self.extractors
            .sort_by_key(|e| std::cmp::Reverse(e.priority()));
    }

    pub async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError> {
        let mut last_err = ExtractError::UnsupportedUrl(url.to_string());
        for ext in &self.extractors {
            if !ext.can_handle(url) {
                continue;
            }
            match ext.extract(url, ctx).await {
                Ok(res) => return Ok(res),
                Err(ExtractError::UnsupportedUrl(msg)) => {
                    tracing::debug!("{}: skipped ({msg})", ext.name());
                    last_err = ExtractError::UnsupportedUrl(msg);
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err)
    }
}

/// Builds an optimal `DownloadPlan` by pairing best video + audio tracks when separated, or picking best muxed stream.
pub fn auto_select_best_plan(
    extracted: &ExtractionResult,
    config: TaskConfig,
    preferred_container: &str,
) -> Result<DownloadPlan, ExtractError> {
    let ExtractionResult::Single {
        title,
        suggested_filename,
        streams,
        ..
    } = extracted
    else {
        return Err(ExtractError::Parse(
            "cannot auto-select a single DownloadPlan from a Playlist".to_string(),
        ));
    };

    if streams.is_empty() {
        return Err(ExtractError::NoStreamsFound);
    }

    let best_video_only = streams
        .iter()
        .filter(|s| s.media_type == MediaType::VideoOnly)
        .max_by_key(|s| stream_rank(s));
    let best_audio_only = streams
        .iter()
        .filter(|s| s.media_type == MediaType::AudioOnly)
        .max_by_key(|s| s.bitrate_bps.unwrap_or(0));
    let best_muxed = streams
        .iter()
        .filter(|s| matches!(s.media_type, MediaType::Muxed | MediaType::Unknown))
        .max_by_key(|s| stream_rank(s));

    if let (Some(v), Some(a)) = (best_video_only, best_audio_only) {
        let use_split = best_muxed
            .map(|m| stream_rank(v) >= stream_rank(m))
            .unwrap_or(true);
        if use_split {
            let target_container = resolve_safe_mux_container(preferred_container, v, a);
            let filename = ensure_extension(
                suggested_filename.as_deref().unwrap_or(title),
                target_container,
            );
            return Ok(DownloadPlan::SplitDash {
                title: title.clone(),
                filename,
                video: v.clone(),
                audio: a.clone(),
                target_container: target_container.to_string(),
                config,
            });
        }
    }

    let chosen = best_muxed
        .or_else(|| streams.first())
        .ok_or(ExtractError::NoStreamsFound)?;
    let filename = ensure_extension(
        suggested_filename.as_deref().unwrap_or(title),
        &chosen.container,
    );

    Ok(DownloadPlan::SingleFile {
        title: title.clone(),
        filename,
        stream: chosen.clone(),
        config,
    })
}

/// Resolves a lossless `-c copy` compatible container for a `(video, audio)` pair.
///
/// Formally proven compatible across all codec pairs in `TdmFormal.MediaSelection`.
pub fn resolve_safe_mux_container<'a>(
    preferred: &'a str,
    video: &MediaStream,
    audio: &MediaStream,
) -> &'a str {
    let pref_lower = preferred.to_ascii_lowercase();
    if pref_lower == "mkv" {
        return preferred;
    }
    let v_codec = video.codecs.as_deref().unwrap_or("").to_ascii_lowercase();
    let a_codec = audio.codecs.as_deref().unwrap_or("").to_ascii_lowercase();
    let v_webm = video.container.eq_ignore_ascii_case("webm")
        || v_codec.starts_with("vp8")
        || v_codec.starts_with("vp9")
        || v_codec.starts_with("vp09");
    let a_webm = audio.container.eq_ignore_ascii_case("webm")
        || a_codec.contains("opus")
        || a_codec.contains("vorbis");
    let v_mp4_only = !v_webm && !v_codec.starts_with("av01");

    if pref_lower == "webm" {
        if !v_mp4_only && a_webm {
            return preferred;
        }
        return "mkv";
    }
    if pref_lower != "mp4" {
        return preferred;
    }
    if v_webm && a_webm {
        "webm"
    } else if v_webm || a_webm {
        // Matroska accepts arbitrary H.264/HEVC/AV1/VP9 + AAC/Opus lossless `-c copy` combinations.
        "mkv"
    } else {
        preferred
    }
}

fn stream_rank(s: &MediaStream) -> (u64, u64) {
    let pixels = s
        .resolution
        .map(|(w, h)| (w as u64) * (h as u64))
        .unwrap_or(0);
    (pixels, s.bitrate_bps.unwrap_or(0))
}

fn is_known_media_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4"
            | "mkv"
            | "webm"
            | "m4s"
            | "m4a"
            | "m4v"
            | "ts"
            | "mov"
            | "flv"
            | "avi"
            | "mp3"
            | "aac"
            | "ogg"
            | "opus"
            | "flac"
            | "wav"
            | "m3u8"
            | "mpd"
            | "bin"
    )
}

pub fn ensure_extension(name: &str, ext: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return format!("download.{ext}");
    }
    let clean_ext = ext.trim_start_matches('.');
    if clean_ext.is_empty() {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(&format!(".{}", clean_ext.to_ascii_lowercase())) {
        trimmed.to_string()
    } else if let Some((stem, existing_ext)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && is_known_media_extension(existing_ext)
    {
        format!("{stem}.{clean_ext}")
    } else {
        format!("{trimmed}.{clean_ext}")
    }
}
