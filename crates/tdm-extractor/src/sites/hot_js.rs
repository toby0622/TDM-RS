use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::Deserialize;
use tdm_core::{
    ExtractContext, ExtractError, ExtractionResult, MediaSource, MediaStream, MediaType,
    SiteExtractor, StreamProtocol,
};
use url::Url;

use crate::http::{build_client, build_headers};
use crate::js_sandbox::JsSandbox;

/// Hot-loadable JavaScript extractor loading `*.js` plugins from `%APPDATA%\tdm-fast\extractors\`.
///
/// Each plugin script defines:
/// - `function canHandle(url) { return boolean; }`
/// - `function extract(url, html) { return { title, streams: [{ url, label, media_type, container, headers }] }; }`
pub struct HotJsExtractor {
    dir: PathBuf,
    sandbox: JsSandbox,
}

#[derive(Deserialize)]
struct JsPluginOutput {
    title: Option<String>,
    suggested_filename: Option<String>,
    streams: Vec<JsPluginStream>,
}

#[derive(Deserialize)]
struct JsPluginStream {
    url: String,
    label: Option<String>,
    media_type: Option<String>,
    container: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
}

impl HotJsExtractor {
    pub fn default_user_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("tdm-fast")
            .join("extractors")
    }

    pub fn new(dir: PathBuf, sandbox: JsSandbox) -> Self {
        Self { dir, sandbox }
    }

    fn list_scripts(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("js"))
            .collect();
        files.sort();
        files
    }

    async fn find_matching_script(&self, url: &Url) -> Option<(PathBuf, String, String)> {
        let url_json = serde_json::to_string(url.as_str()).ok()?;
        let dir = self.dir.clone();
        let scripts: Vec<(PathBuf, String, String)> = tokio::task::spawn_blocking(move || {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return Vec::new();
            };
            let mut paths: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("js"))
                .collect();
            paths.sort();
            paths
                .into_iter()
                .filter_map(|p| {
                    let meta_ts = std::fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let code = std::fs::read_to_string(&p).ok()?;
                    let key = format!("hotjs:{}:{meta_ts}:{}", p.display(), code.len());
                    Some((p, code, key))
                })
                .collect()
        })
        .await
        .ok()?;

        for (path, code, cache_key) in scripts {
            let call = format!("Boolean(typeof canHandle === 'function' && canHandle({url_json}))");
            if let Ok(res) = self
                .sandbox
                .eval_string(Some(cache_key.clone()), code.clone(), call)
                .await
                && res == "true"
            {
                return Some((path, code, cache_key));
            }
        }
        None
    }
}

#[async_trait]
impl SiteExtractor for HotJsExtractor {
    fn name(&self) -> &'static str {
        "hot_js_plugins"
    }

    fn priority(&self) -> i32 {
        200
    }

    fn can_handle(&self, url: &Url) -> bool {
        matches!(url.scheme(), "http" | "https") && !self.list_scripts().is_empty()
    }

    async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError> {
        let Some((script_path, code, _cache_key)) = self.find_matching_script(url).await else {
            return Err(ExtractError::UnsupportedUrl(format!(
                "no hot JS plugin matched {url}"
            )));
        };

        let client = build_client(ctx)?;
        let resp = client
            .get(url.clone())
            .headers(build_headers(&ctx.headers))
            .send()
            .await
            .map_err(|e| ExtractError::Network(format!("hot_js page fetch: {e}")))?;
        if !resp.status().is_success() {
            return Err(ExtractError::HttpStatus {
                status: resp.status().as_u16(),
                message: format!("hot_js page returned {}", resp.status()),
            });
        }
        let final_url = resp.url().clone();
        let html = resp
            .text()
            .await
            .map_err(|e| ExtractError::Network(format!("hot_js body read: {e}")))?;

        self.eval_plugin_on_html(&script_path, &code, &final_url, &html, &ctx.headers)
            .await
    }
}

impl HotJsExtractor {
    pub async fn eval_plugin_on_html(
        &self,
        _script_path: &Path,
        code: &str,
        page_url: &Url,
        html: &str,
        base_headers: &HashMap<String, String>,
    ) -> Result<ExtractionResult, ExtractError> {
        let url_json = serde_json::to_string(page_url.as_str()).unwrap();
        let html_json = serde_json::to_string(html).unwrap();
        let call = format!("JSON.stringify(extract({url_json}, {html_json}))");

        let raw_json = self
            .sandbox
            .eval_string(None, code.to_string(), call)
            .await?;

        let parsed: JsPluginOutput = serde_json::from_str(&raw_json)
            .map_err(|e| ExtractError::JsSandbox(format!("invalid JS plugin output JSON: {e}")))?;

        let title = parsed.title.unwrap_or_else(|| "hot_js_media".to_string());
        let mut streams = Vec::new();

        for (idx, s) in parsed.streams.into_iter().enumerate() {
            let Ok(stream_url) = Url::parse(&s.url) else {
                continue;
            };
            if !matches!(stream_url.scheme(), "http" | "https") {
                continue;
            }
            let mut merged_headers = base_headers.clone();
            merged_headers.extend(s.headers);
            let media_type = match s.media_type.as_deref() {
                Some("video_only") => MediaType::VideoOnly,
                Some("audio_only") => MediaType::AudioOnly,
                Some("muxed") => MediaType::Muxed,
                _ => MediaType::Unknown,
            };
            let container = s.container.unwrap_or_else(|| "mp4".to_string());
            streams.push(MediaStream {
                id: format!("hotjs-{idx}"),
                label: s.label.unwrap_or_else(|| format!("Plugin Stream #{idx}")),
                url: stream_url.clone(),
                protocol: StreamProtocol::DirectHttp,
                media_type,
                container,
                resolution: None,
                fps: None,
                bitrate_bps: None,
                codecs: None,
                estimated_size: None,
                headers: merged_headers,
                source: MediaSource::Direct {
                    url: stream_url,
                    expected_size: None,
                    accept_ranges: None,
                },
            });
        }

        if streams.is_empty() {
            return Err(ExtractError::NoStreamsFound);
        }

        Ok(ExtractionResult::Single {
            title: title.clone(),
            webpage_url: page_url.clone(),
            thumbnail_url: None,
            duration_secs: None,
            suggested_filename: parsed
                .suggested_filename
                .or_else(|| Some(format!("{title}.mp4"))),
            streams,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hot_js_plugin_loads_from_disk_and_extracts_streams() {
        let dir = std::env::temp_dir().join(format!("tdm-hotjs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let script = r#"
            function canHandle(url) { return url.indexOf("custom-video.test/") !== -1; }
            function extract(url, html) {
                var m = /data-src="([^"]+)"/.exec(html);
                return {
                    title: "Hot Reloaded Demo",
                    streams: [{
                        url: m ? m[1] : "",
                        label: "1080p Custom",
                        media_type: "muxed",
                        container: "mp4",
                        headers: { "referer": url }
                    }]
                };
            }
        "#;
        let script_path = dir.join("custom.js");
        std::fs::write(&script_path, script).unwrap();

        let sandbox = JsSandbox::new();
        let ext = HotJsExtractor::new(dir.clone(), sandbox);
        let url = Url::parse("https://custom-video.test/watch/1").unwrap();
        assert!(ext.can_handle(&url));
        assert!(ext.find_matching_script(&url).await.is_some());

        let html = r#"<div data-src="https://cdn.custom-video.test/movie.mp4"></div>"#;
        let res = ext
            .eval_plugin_on_html(&script_path, script, &url, html, &HashMap::new())
            .await
            .unwrap();

        let ExtractionResult::Single { title, streams, .. } = res else {
            panic!("expected single");
        };
        assert_eq!(title, "Hot Reloaded Demo");
        assert_eq!(streams[0].url.as_str(), "https://cdn.custom-video.test/movie.mp4");
        assert_eq!(
            streams[0].headers.get("referer").map(String::as_str),
            Some("https://custom-video.test/watch/1")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
