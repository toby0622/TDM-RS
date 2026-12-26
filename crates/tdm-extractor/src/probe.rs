use std::collections::HashMap;
use std::sync::OnceLock;

use async_trait::async_trait;
use regex::Regex;
use reqwest::header::CONTENT_DISPOSITION;
use tdm_core::{
    ExtractContext, ExtractError, ExtractionResult, MediaSource, MediaStream, MediaType,
    SiteExtractor, StreamProtocol,
};
use url::Url;

use crate::dash::parse_dash_xml;
use crate::hls::parse_hls_bytes;
use crate::http::{build_client, build_headers};

/// Fallback extractor handling direct HTTP files, `.m3u8`, `.mpd`, and HTML `<video>` pages.
pub struct GenericProbeExtractor;

#[async_trait]
impl SiteExtractor for GenericProbeExtractor {
    fn name(&self) -> &'static str {
        "generic_probe"
    }

    fn priority(&self) -> i32 {
        -100
    }

    fn can_handle(&self, url: &Url) -> bool {
        matches!(url.scheme(), "http" | "https")
    }

    async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError> {
        let client = build_client(ctx)?;
        let hdrs = build_headers(&ctx.headers);

        let path_lower = url.path().to_ascii_lowercase();
        if path_lower.ends_with(".m3u8") {
            return crate::hls::parse_hls_url(&client, url, &ctx.headers, ctx.page_title.as_deref())
                .await;
        }
        if path_lower.ends_with(".mpd") {
            return crate::dash::parse_dash_url(
                &client,
                url,
                &ctx.headers,
                ctx.page_title.as_deref(),
            )
            .await;
        }

        // Probe with HEAD first; fall back to GET if HEAD is blocked or omits metadata.
        let mut head_meta: Option<(Url, Option<u64>, Option<bool>, Option<String>, Option<String>)> = None;
        if let Ok(resp) = client.head(url.clone()).headers(hdrs.clone()).send().await
            && resp.status().is_success()
        {
            let final_url = resp.url().clone();
            let ctype = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
            let disp = resp
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_disposition_filename);
            let len = resp
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let ar_hdr = resp
                .headers()
                .get(reqwest::header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok());
            // Only mark `Some(false)` on explicit `Accept-Ranges: none`; if omitted, leave `None`
            // so `direct_runner` probes `Range: bytes=0-0` and enables multi-connection acceleration.
            let ar = if ar_hdr.is_some_and(|v| v.eq_ignore_ascii_case("bytes")) {
                Some(true)
            } else if ar_hdr.is_some_and(|v| v.eq_ignore_ascii_case("none")) {
                Some(false)
            } else {
                None
            };
            head_meta = Some((final_url, len, ar, ctype, disp));
        }

        if let Some((final_url, len, ar, ctype, disp)) = head_meta
            && !ctype.as_deref().is_some_and(|c| {
                c.contains("html")
                    || c.contains("mpegurl")
                    || c.contains("dash+xml")
                    || c.starts_with("text/")
            })
            && len.is_some()
        {
            return Ok(build_direct_result(
                final_url,
                len,
                ar,
                ctype.as_deref(),
                disp,
                ctx.page_title.as_deref(),
                &ctx.headers,
            ));
        }

        // Probe with `GET Range: bytes=0-0` first so GET-only presigned URLs (S3/R2/GCS) and large
        // binary downloads do not start streaming gigabytes during extraction.
        let mut range_hdrs = hdrs.clone();
        range_hdrs.insert(
            reqwest::header::RANGE,
            reqwest::header::HeaderValue::from_static("bytes=0-0"),
        );
        if let Ok(r_resp) = client.get(url.clone()).headers(range_hdrs).send().await
            && r_resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
        {
            let r_final = r_resp.url().clone();
            let r_ctype = r_resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
            let r_is_page_or_manifest = r_ctype.as_deref().is_some_and(|c| {
                c.contains("html")
                    || c.contains("mpegurl")
                    || c.contains("dash+xml")
                    || c.starts_with("text/")
                    || c.contains("xml")
            });
            if !r_is_page_or_manifest {
                let total_len = r_resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|cr| cr.rsplit_once('/'))
                    .and_then(|(_, tot)| tot.trim().parse::<u64>().ok());
                let r_disp = r_resp
                    .headers()
                    .get(CONTENT_DISPOSITION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_disposition_filename);
                return Ok(build_direct_result(
                    r_final,
                    total_len,
                    Some(true),
                    r_ctype.as_deref(),
                    r_disp,
                    ctx.page_title.as_deref(),
                    &ctx.headers,
                ));
            }
        }

        // Perform a GET request to read manifest/HTML or inspect non-ranged response headers.
        let resp = client
            .get(url.clone())
            .headers(hdrs)
            .send()
            .await
            .map_err(|e| ExtractError::Network(format!("probe GET failed: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            return Err(ExtractError::HttpStatus {
                status: status.as_u16(),
                message: format!("HTTP {status}"),
            });
        }

        let final_url = resp.url().clone();
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
        let disp = resp
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_disposition_filename);
        let len = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        let ar = resp
            .headers()
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));

        if let Some(ct) = ctype.as_deref() {
            if ct == "application/vnd.apple.mpegurl" || ct == "application/x-mpegurl" {
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|e| ExtractError::Network(format!("read m3u8: {e}")))?;
                return parse_hls_bytes(
                    &client,
                    &final_url,
                    &bytes,
                    &ctx.headers,
                    ctx.page_title.as_deref(),
                )
                .await;
            }
            if ct == "application/dash+xml" {
                let xml = resp
                    .text()
                    .await
                    .map_err(|e| ExtractError::Network(format!("read mpd: {e}")))?;
                return parse_dash_xml(
                    &final_url,
                    &xml,
                    &ctx.headers,
                    ctx.page_title.as_deref(),
                );
            }
            if ct.contains("html") {
                let html = resp
                    .text()
                    .await
                    .map_err(|e| ExtractError::Network(format!("read html: {e}")))?;
                return extract_from_html(
                    &client,
                    &final_url,
                    &html,
                    &ctx.headers,
                    ctx.page_title.as_deref(),
                )
                .await;
            }
        }

        Ok(build_direct_result(
            final_url,
            len,
            Some(ar),
            ctype.as_deref(),
            disp,
            ctx.page_title.as_deref(),
            &ctx.headers,
        ))
    }
}

async fn extract_from_html(
    client: &reqwest::Client,
    page_url: &Url,
    html: &str,
    headers: &HashMap<String, String>,
    fallback_title: Option<&str>,
) -> Result<ExtractionResult, ExtractError> {
    let title = extract_html_title(html)
        .or_else(|| fallback_title.map(ToString::to_string))
        .unwrap_or_else(|| "web_media".to_string());

    let mut page_headers = headers.clone();
    page_headers
        .entry("referer".to_string())
        .or_insert_with(|| page_url.to_string());

    // Look for embedded m3u8/mpd/mp4 links in video/source tags or inline scripts.
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    static MEDIA_URL_RE: OnceLock<Regex> = OnceLock::new();
    let tag_re = TAG_RE.get_or_init(|| {
        Regex::new(r#"(?is)<(?:video|source)[^>]+src\s*=\s*["']([^"']+)["']"#).unwrap()
    });
    let media_url_re = MEDIA_URL_RE.get_or_init(|| {
        Regex::new(r#"(https?://[^\s"'<>\\]+\.(?:m3u8|mpd|mp4|webm)(?:\?[^\s"'<>\\]*)?)"#).unwrap()
    });

    let mut candidates: Vec<Url> = Vec::new();
    for cap in tag_re.captures_iter(html) {
        if let Ok(u) = page_url.join(&cap[1])
            && !candidates.contains(&u)
        {
            candidates.push(u);
        }
    }
    for cap in media_url_re.captures_iter(html) {
        if let Ok(u) = Url::parse(&cap[1].replace("\\/", "/"))
            && !candidates.contains(&u)
        {
            candidates.push(u);
        }
    }

    if candidates.is_empty() {
        return Err(ExtractError::NoStreamsFound);
    }

    let mut streams = Vec::new();
    for (idx, cand) in candidates.into_iter().take(8).enumerate() {
        let lower = cand.path().to_ascii_lowercase();
        if lower.ends_with(".m3u8") {
            if let Ok(ExtractionResult::Single { streams: s, .. }) =
                crate::hls::parse_hls_url(client, &cand, &page_headers, Some(&title)).await
            {
                streams.extend(s);
            }
        } else if lower.ends_with(".mpd") {
            if let Ok(ExtractionResult::Single { streams: s, .. }) =
                crate::dash::parse_dash_url(client, &cand, &page_headers, Some(&title)).await
            {
                streams.extend(s);
            }
        } else {
            let ext = lower
                .rsplit('.')
                .next()
                .filter(|e| e.len() <= 5)
                .unwrap_or("mp4")
                .to_string();
            streams.push(MediaStream {
                id: format!("html-media-{idx}"),
                label: format!("HTML Media ({ext})"),
                url: cand.clone(),
                protocol: StreamProtocol::DirectHttp,
                media_type: MediaType::Muxed,
                container: ext,
                resolution: None,
                fps: None,
                bitrate_bps: None,
                codecs: None,
                estimated_size: None,
                headers: page_headers.clone(),
                source: MediaSource::Direct {
                    url: cand,
                    expected_size: None,
                    accept_ranges: None,
                },
            });
        }
    }

    if streams.is_empty() {
        return Err(ExtractError::NoStreamsFound);
    }

    Ok(ExtractionResult::Single {
        title: title.clone(),
        webpage_url: page_url.clone(),
        thumbnail_url: None,
        duration_secs: None,
        suggested_filename: Some(format!("{title}.mp4")),
        streams,
    })
}

fn build_direct_result(
    final_url: Url,
    expected_size: Option<u64>,
    accept_ranges: Option<bool>,
    ctype: Option<&str>,
    disposition_name: Option<String>,
    page_title: Option<&str>,
    headers: &HashMap<String, String>,
) -> ExtractionResult {
    let url_filename = final_url
        .path_segments()
        .and_then(|mut s| s.rfind(|seg| !seg.is_empty()))
        .map(|seg| percent_decode(seg).unwrap_or_else(|_| seg.to_string()));

    let filename = disposition_name
        .or(url_filename)
        .unwrap_or_else(|| "download.bin".to_string());

    let container = filename
        .rsplit('.')
        .next()
        .filter(|e| !e.is_empty() && e.len() <= 8)
        .map(|s| s.to_ascii_lowercase())
        .or_else(|| {
            ctype.and_then(|c| c.split('/').nth(1)).map(|s| {
                if s == "quicktime" { "mov" } else { s }.to_string()
            })
        })
        .unwrap_or_else(|| "bin".to_string());

    let media_type = match ctype {
        Some(c) if c.starts_with("video/") => MediaType::Muxed,
        Some(c) if c.starts_with("audio/") => MediaType::AudioOnly,
        _ => MediaType::Unknown,
    };

    let title = page_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| filename.clone());

    ExtractionResult::Single {
        title,
        webpage_url: final_url.clone(),
        thumbnail_url: None,
        duration_secs: None,
        suggested_filename: Some(filename.clone()),
        streams: vec![MediaStream {
            id: "direct-0".to_string(),
            label: format!("Direct HTTP ({container})"),
            url: final_url.clone(),
            protocol: StreamProtocol::DirectHttp,
            media_type,
            container,
            resolution: None,
            fps: None,
            bitrate_bps: None,
            codecs: None,
            estimated_size: expected_size,
            headers: headers.clone(),
            source: MediaSource::Direct {
                url: final_url,
                expected_size,
                accept_ranges,
            },
        }],
    }
}

fn parse_disposition_filename(header_val: &str) -> Option<String> {
    static UTF8_RE: OnceLock<Regex> = OnceLock::new();
    static BASIC_RE: OnceLock<Regex> = OnceLock::new();
    let utf8_re =
        UTF8_RE.get_or_init(|| Regex::new(r#"(?i)filename\*\s*=\s*UTF-8''([^;]+)"#).unwrap());
    if let Some(cap) = utf8_re.captures(header_val) {
        let raw = cap[1].trim().trim_matches('"');
        if let Ok(decoded) = percent_decode(raw) {
            return Some(decoded);
        }
        return Some(raw.to_string());
    }
    let basic_re =
        BASIC_RE.get_or_init(|| Regex::new(r#"(?i)filename\s*=\s*"?([^";]+)"?"#).unwrap());
    basic_re
        .captures(header_val)
        .map(|cap| cap[1].trim().to_string())
        .filter(|s| !s.is_empty())
}

fn percent_decode(input: &str) -> Result<String, std::string::FromUtf8Error> {
    let mut out = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out)
}

fn extract_html_title(html: &str) -> Option<String> {
    static TITLE_RE: OnceLock<Regex> = OnceLock::new();
    let re = TITLE_RE.get_or_init(|| Regex::new(r#"(?is)<title[^>]*>(.*?)</title>"#).unwrap());
    re.captures(html)
        .map(|c| c[1].trim().to_string())
        .filter(|s| !s.is_empty())
}
