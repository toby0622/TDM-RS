use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use tdm_core::{
    ExtractContext, ExtractError, ExtractionResult, MediaSource, MediaStream, MediaType,
    SiteExtractor, StreamProtocol,
};
use tokio::sync::RwLock;
use url::Url;

use crate::http::{build_client, build_headers};
use crate::js_sandbox::{JsSandbox, extract_balanced_braces};

/// Extractor for YouTube watch/shorts URLs using `ytInitialPlayerResponse` + `boa_engine` deciphering.
pub struct YouTubeExtractor {
    sandbox: JsSandbox,
    player_js_cache: Arc<RwLock<HashMap<String, String>>>,
}

impl YouTubeExtractor {
    pub fn new(sandbox: JsSandbox) -> Self {
        Self {
            sandbox,
            player_js_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn fetch_player_js_cached(
        &self,
        client: &reqwest::Client,
        player_url: &Url,
        headers: &HashMap<String, String>,
    ) -> Option<String> {
        let key = player_url.as_str().to_string();
        if let Some(cached) = self.player_js_cache.read().await.get(&key).cloned() {
            return Some(cached);
        }
        let resp = client
            .get(player_url.clone())
            .headers(build_headers(headers))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let text = resp.text().await.ok()?;
        let mut guard = self.player_js_cache.write().await;
        if guard.len() >= 8 {
            guard.clear();
        }
        guard.insert(key, text.clone());
        Some(text)
    }
}

#[async_trait]
impl SiteExtractor for YouTubeExtractor {
    fn name(&self) -> &'static str {
        "youtube"
    }

    fn priority(&self) -> i32 {
        100
    }

    fn can_handle(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let lower = host.to_ascii_lowercase();
        lower == "youtu.be"
            || lower == "youtube.com"
            || lower.ends_with(".youtube.com")
    }

    async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError> {
        let client = build_client(ctx)?;
        let resp = client
            .get(url.clone())
            .headers(build_headers(&ctx.headers))
            .send()
            .await
            .map_err(|e| ExtractError::Network(format!("youtube watch fetch: {e}")))?;

        if !resp.status().is_success() {
            return Err(ExtractError::HttpStatus {
                status: resp.status().as_u16(),
                message: format!("youtube returned {}", resp.status()),
            });
        }

        let final_url = resp.url().clone();
        let html = resp
            .text()
            .await
            .map_err(|e| ExtractError::Network(format!("youtube html read: {e}")))?;

        let player_url = find_player_js_url(&final_url, &html);
        let player_js_text = if let Some(ref p_url) = player_url {
            self.fetch_player_js_cached(&client, p_url, &ctx.headers)
                .await
        } else {
            None
        };

        parse_youtube_player_html(
            &final_url,
            &html,
            player_url.as_ref().map(Url::as_str),
            player_js_text.as_deref(),
            &ctx.headers,
            &self.sandbox,
        )
        .await
    }
}

pub async fn parse_youtube_player_html(
    page_url: &Url,
    html: &str,
    player_key: Option<&str>,
    player_js: Option<&str>,
    headers: &HashMap<String, String>,
    sandbox: &JsSandbox,
) -> Result<ExtractionResult, ExtractError> {
    let player_json = extract_yt_initial_player_response(html)?;

    let status = player_json["playabilityStatus"]["status"]
        .as_str()
        .unwrap_or("OK");
    if status != "OK" {
        let reason = player_json["playabilityStatus"]["reason"]
            .as_str()
            .unwrap_or("video unplayable");
        return Err(ExtractError::AuthRequired(format!(
            "youtube playability {status}: {reason}"
        )));
    }

    let details = &player_json["videoDetails"];
    let title = details["title"]
        .as_str()
        .unwrap_or("youtube_video")
        .to_string();
    let duration = details["lengthSeconds"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok());
    let thumb = details["thumbnail"]["thumbnails"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|t| t["url"].as_str())
        .and_then(|u| Url::parse(u).ok());

    let streaming = &player_json["streamingData"];
    let mut raw_formats = Vec::new();
    if let Some(arr) = streaming["adaptiveFormats"].as_array() {
        raw_formats.extend(arr.iter());
    }
    if let Some(arr) = streaming["formats"].as_array() {
        raw_formats.extend(arr.iter());
    }

    let n_solver = player_js.and_then(extract_n_transform_snippet);
    let sig_solver = player_js.and_then(extract_sig_transform_snippet);
    let mut n_cache: HashMap<String, String> = HashMap::new();

    let mut streams = Vec::new();
    for fmt in raw_formats {
        let itag = fmt["itag"].as_u64().unwrap_or(0);
        let mime = fmt["mimeType"].as_str().unwrap_or("video/mp4");
        let (container, codecs) = parse_mime_type(mime);

        let raw_url = if let Some(u) = fmt["url"].as_str() {
            Url::parse(u).ok()
        } else if let Some(cipher) = fmt["signatureCipher"]
            .as_str()
            .or_else(|| fmt["cipher"].as_str())
        {
            decipher_signature_url(cipher, sig_solver.as_ref(), player_key, sandbox).await?
        } else {
            None
        };

        let Some(mut stream_url) = raw_url else {
            continue;
        };

        // Decipher `n` throttle-bypass parameter when present (memoized across formats).
        if let Some(ref solver) = n_solver
            && let Some(n_val) = query_param(&stream_url, "n")
        {
            if let Some(cached) = n_cache.get(&n_val) {
                replace_query_param(&mut stream_url, "n", cached);
            } else {
                let setup = solver.snippet.clone();
                let call = format!(
                    "{}({})",
                    solver.fn_name,
                    serde_json::to_string(&n_val).unwrap()
                );
                if let Ok(decoded_n) = sandbox
                    .eval_string(player_key.map(|k| format!("{k}:n")), setup, call)
                    .await
                {
                    n_cache.insert(n_val, decoded_n.clone());
                    replace_query_param(&mut stream_url, "n", &decoded_n);
                }
            }
        }

        let w = fmt["width"].as_u64().map(|x| x as u32);
        let h = fmt["height"].as_u64().map(|x| x as u32);
        let fps = fmt["fps"].as_f64().map(|x| x as f32);
        let bitrate = fmt["bitrate"].as_u64();
        let size = fmt["contentLength"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok());

        let media_type = if mime.starts_with("audio/") {
            MediaType::AudioOnly
        } else if fmt["audioQuality"].is_string() || fmt["audioChannels"].is_number() {
            MediaType::Muxed
        } else {
            MediaType::VideoOnly
        };

        let label = match (media_type, h, bitrate) {
            (MediaType::AudioOnly, _, Some(bw)) => {
                format!("YT Audio ({} kbps {container})", bw / 1000)
            }
            (MediaType::Muxed, Some(height), _) => {
                format!("YT Muxed {height}p ({container})")
            }
            (MediaType::VideoOnly, Some(height), _) => {
                format!(
                    "YT {height}p{} ({container})",
                    fps.map(|f| format!("@{f:.0}")).unwrap_or_default()
                )
            }
            _ => format!("YT itag {itag} ({container})"),
        };

        streams.push(MediaStream {
            id: format!("yt-{itag}"),
            label,
            url: stream_url.clone(),
            protocol: StreamProtocol::DirectHttp,
            media_type,
            container,
            resolution: w.zip(h),
            fps,
            bitrate_bps: bitrate,
            codecs,
            estimated_size: size,
            headers: headers.clone(),
            source: MediaSource::Direct {
                url: stream_url,
                expected_size: size,
                accept_ranges: Some(true),
            },
        });
    }

    if streams.is_empty() {
        return Err(ExtractError::NoStreamsFound);
    }

    streams.sort_by(|a, b| {
        b.resolution
            .map(|(w, h)| (w as u64) * (h as u64))
            .unwrap_or(0)
            .cmp(&a.resolution.map(|(w, h)| (w as u64) * (h as u64)).unwrap_or(0))
            .then_with(|| b.bitrate_bps.unwrap_or(0).cmp(&a.bitrate_bps.unwrap_or(0)))
    });

    Ok(ExtractionResult::Single {
        title: title.clone(),
        webpage_url: page_url.clone(),
        thumbnail_url: thumb,
        duration_secs: duration,
        suggested_filename: Some(format!("{title}.mp4")),
        streams,
    })
}

struct SlicedJsFn {
    fn_name: String,
    snippet: String,
}

fn extract_yt_initial_player_response(html: &str) -> Result<Value, ExtractError> {
    for marker in [
        "var ytInitialPlayerResponse = ",
        "ytInitialPlayerResponse = ",
    ] {
        if let Some(pos) = html.find(marker) {
            let rest = &html[pos + marker.len()..];
            if let Some(open) = rest.find('{')
                && let Some(slice) = extract_balanced_braces(rest, open)
                && let Ok(v) = serde_json::from_str::<Value>(slice)
            {
                return Ok(v);
            }
        }
    }
    Err(ExtractError::Parse(
        "ytInitialPlayerResponse not found in YouTube HTML".to_string(),
    ))
}

fn find_player_js_url(page_url: &Url, html: &str) -> Option<Url> {
    let re = Regex::new(r#""(?:jsUrl|PLAYER_JS_URL)"\s*:\s*"([^"]+/base\.js[^"]*)""#).unwrap();
    let cap = re.captures(html)?;
    let raw = cap[1].replace("\\/", "/");
    page_url.join(&raw).ok()
}

fn extract_sig_transform_snippet(player_js: &str) -> Option<SlicedJsFn> {
    // Pattern matching standard YouTube signature helper + cipher function (`function(a){a=a.split("")...return a.join("")}`).
    let fn_re = Regex::new(
        r#"(?s)(?:([a-zA-Z0-9_$]+)\s*=\s*function\s*\(([a-zA-Z0-9_$]+)\)\s*\{|\bfunction\s+([a-zA-Z0-9_$]+)\s*\(([a-zA-Z0-9_$]+)\)\s*\{)\s*[a-zA-Z0-9_$]+\s*=\s*[a-zA-Z0-9_$]+\.split\(""\)"#,
    )
    .unwrap();
    let cap = fn_re.captures(player_js)?;
    let fn_name = cap.get(1).or(cap.get(3))?.as_str().to_string();
    let m_start = cap.get(0)?.start();
    let brace_rel = player_js[m_start..].find('{')?;
    let body = extract_balanced_braces(player_js, m_start + brace_rel)?;
    let arg_name = cap.get(2).or(cap.get(4))?.as_str();

    // Find referenced helper object name (e.g. `helper.xy(a, 3)`).
    let helper_re = Regex::new(r#"([a-zA-Z0-9_$]{2,})\.[a-zA-Z0-9_$]+\("#).unwrap();
    let mut helper_def = String::new();
    if let Some(hcap) = helper_re.captures(body) {
        let helper_name = &hcap[1];
        let obj_pat = format!(r"(?s)var\s+{}\s*=\s*\{{", regex::escape(helper_name));
        if let Ok(obj_re) = Regex::new(&obj_pat)
            && let Some(om) = obj_re.find(player_js)
            && let Some(obj_brace) = player_js[om.start()..].find('{')
            && let Some(obj_body) = extract_balanced_braces(player_js, om.start() + obj_brace)
        {
            helper_def = format!("var {helper_name} = {obj_body};\n");
        }
    }

    let snippet = format!("{helper_def}function __tdm_sig({arg_name}) {body}");
    let _ = fn_name;
    Some(SlicedJsFn {
        fn_name: "__tdm_sig".to_string(),
        snippet,
    })
}

fn extract_n_transform_snippet(player_js: &str) -> Option<SlicedJsFn> {
    let re = Regex::new(
        r#"(?s)(?:([a-zA-Z0-9_$]+)\s*=\s*function\s*\(([a-zA-Z0-9_$]+)\)\s*\{|\bfunction\s+([a-zA-Z0-9_$]+)\s*\(([a-zA-Z0-9_$]+)\)\s*\{)\s*var\s+[a-zA-Z0-9_$]+\s*=\s*[a-zA-Z0-9_$]+\.split\(""\)"#,
    )
    .unwrap();
    let cap = re.captures(player_js)?;
    let arg_name = cap.get(2).or(cap.get(4))?.as_str();
    let m_start = cap.get(0)?.start();
    let brace_rel = player_js[m_start..].find('{')?;
    let body = extract_balanced_braces(player_js, m_start + brace_rel)?;
    Some(SlicedJsFn {
        fn_name: "__tdm_n".to_string(),
        snippet: format!("function __tdm_n({arg_name}) {body}"),
    })
}

async fn decipher_signature_url(
    cipher: &str,
    sig_solver: Option<&SlicedJsFn>,
    player_key: Option<&str>,
    sandbox: &JsSandbox,
) -> Result<Option<Url>, ExtractError> {
    let mut pairs: HashMap<String, String> = HashMap::new();
    for (k, v) in url::form_urlencoded::parse(cipher.as_bytes()) {
        pairs.insert(k.into_owned(), v.into_owned());
    }
    let Some(raw_url) = pairs.get("url") else {
        return Ok(None);
    };
    let Ok(mut url) = Url::parse(raw_url) else {
        return Ok(None);
    };

    if let Some(enc_sig) = pairs.get("s") {
        let Some(solver) = sig_solver else {
            return Err(ExtractError::Cipher(
                "signatureCipher present but player cipher function not extracted".to_string(),
            ));
        };
        let sp = pairs
            .get("sp")
            .map(String::as_str)
            .unwrap_or("signature");
        let call = format!(
            "{}({})",
            solver.fn_name,
            serde_json::to_string(enc_sig).unwrap()
        );
        let decoded = sandbox
            .eval_string(
                player_key.map(|k| format!("{k}:sig")),
                solver.snippet.clone(),
                call,
            )
            .await?;
        replace_query_param(&mut url, sp, &decoded);
    }

    Ok(Some(url))
}

fn parse_mime_type(mime: &str) -> (String, Option<String>) {
    let main = mime.split(';').next().unwrap_or("").trim();
    let container = match main {
        "video/mp4" => "mp4",
        "audio/mp4" => "m4a",
        "video/webm" | "audio/webm" => "webm",
        _ => "mp4",
    }
    .to_string();

    let codecs_re = Regex::new(r#"codecs="([^"]+)""#).unwrap();
    let codecs = codecs_re.captures(mime).map(|c| c[1].to_string());
    (container, codecs)
}

fn query_param(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn replace_query_param(url: &mut Url, key: &str, new_val: &str) {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != key)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    pairs.push((key.to_string(), new_val.to_string()));
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(&k, &v);
    }
    url.set_query(Some(&serializer.finish()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deciphers_recorded_youtube_signature_and_n_param_with_boa_engine() {
        let player_js = r#"
            var hlp = {
                sw: function(a, b) { var c = a[0]; a[0] = a[b % a.length]; a[b % a.length] = c; },
                rv: function(a) { a.reverse(); }
            };
            sigFn = function(a) {
                a = a.split("");
                hlp.sw(a, 1);
                hlp.rv(a);
                return a.join("");
            };
            nFn = function(x) {
                var arr = x.split("");
                arr.reverse();
                return arr.join("");
            };
        "#;

        let html = r#"<html><script>
            var ytInitialPlayerResponse = {
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"title": "YouTube Pure Rust", "lengthSeconds": "42"},
                "streamingData": {
                    "adaptiveFormats": [
                        {
                            "itag": 137,
                            "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                            "width": 1920,
                            "height": 1080,
                            "fps": 60,
                            "bitrate": 4000000,
                            "contentLength": "987654",
                            "signatureCipher": "s=ABCD&sp=sig&url=https%3A%2F%2Frr1.googlevideo.com%2Fvideoplayback%3Fn%3Dxyz"
                        },
                        {
                            "itag": 140,
                            "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                            "bitrate": 128000,
                            "url": "https://rr1.googlevideo.com/videoplayback?n=abc"
                        }
                    ]
                }
            };
        </script></html>"#;

        let sandbox = JsSandbox::new();
        let page_url = Url::parse("https://www.youtube.com/watch?v=dQw4w9WgXcQ").unwrap();
        let res = parse_youtube_player_html(
            &page_url,
            html,
            Some("player-test"),
            Some(player_js),
            &HashMap::new(),
            &sandbox,
        )
        .await
        .unwrap();

        let ExtractionResult::Single { title, streams, .. } = res else {
            panic!("expected single");
        };
        assert_eq!(title, "YouTube Pure Rust");
        assert_eq!(streams.len(), 2);

        // sig: "ABCD" -> swap(0,1) => "BACD" -> rev => "DCAB"
        assert_eq!(query_param(&streams[0].url, "sig").as_deref(), Some("DCAB"));
        // n: "xyz" -> rev => "zyx"
        assert_eq!(query_param(&streams[0].url, "n").as_deref(), Some("zyx"));
        assert_eq!(query_param(&streams[1].url, "n").as_deref(), Some("cba"));
    }
}
