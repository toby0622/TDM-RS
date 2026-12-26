use std::collections::{BTreeMap, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use md5::{Digest, Md5};
use regex::Regex;
use serde_json::Value;
use tdm_core::{
    ExtractContext, ExtractError, ExtractionResult, MediaSource, MediaStream, MediaType,
    PlaylistEntry, SiteExtractor, StreamProtocol,
};
use url::Url;

use crate::http::{DEFAULT_USER_AGENT, build_client, build_headers};

const MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19,
    29, 28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4,
    22, 25, 54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

/// Extractor for Bilibili video URLs (`bilibili.com/video/BV...`, `av...`, `b23.tv/...`) with WBI signing.
pub struct BilibiliExtractor;

#[async_trait]
impl SiteExtractor for BilibiliExtractor {
    fn name(&self) -> &'static str {
        "bilibili"
    }

    fn priority(&self) -> i32 {
        100
    }

    fn can_handle(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let lower = host.to_ascii_lowercase();
        lower == "b23.tv"
            || lower == "bilibili.com"
            || lower.ends_with(".bilibili.com")
    }

    async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError> {
        let client = build_client(ctx)?;
        let mut req_headers = ctx.headers.clone();
        req_headers
            .entry("referer".to_string())
            .or_insert_with(|| "https://www.bilibili.com/".to_string());

        let resp = client
            .get(url.clone())
            .headers(build_headers(&req_headers))
            .send()
            .await
            .map_err(|e| ExtractError::Network(format!("bilibili page fetch: {e}")))?;

        if !resp.status().is_success() {
            return Err(ExtractError::HttpStatus {
                status: resp.status().as_u16(),
                message: format!("bilibili page returned {}", resp.status()),
            });
        }

        let final_url = resp.url().clone();
        let html = resp
            .text()
            .await
            .map_err(|e| ExtractError::Network(format!("bilibili html read: {e}")))?;

        // 1. Parse embedded playinfo + initial state first (fastest, works directly on SSR page).
        if let Ok(res) = parse_bilibili_html(&final_url, &html, &req_headers) {
            return Ok(res);
        }

        // 2. Fallback: fetch WBI keys from /x/web-interface/nav and query /x/player/wbi/playurl.
        let (bvid, cid, title, duration, thumb) = parse_initial_state_ids(&final_url, &html)?;
        let (img_key, sub_key) = fetch_wbi_keys(&client, &req_headers).await?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let params = BTreeMap::from([
            ("bvid".to_string(), bvid),
            ("cid".to_string(), cid.to_string()),
            ("qn".to_string(), "127".to_string()),
            ("fnval".to_string(), "4048".to_string()),
            ("fourk".to_string(), "1".to_string()),
            ("wts".to_string(), ts.to_string()),
        ]);
        let signed_query = sign_wbi_params(&params, &img_key, &sub_key);
        let api_url = format!("https://api.bilibili.com/x/player/wbi/playurl?{signed_query}");

        let api_resp = client
            .get(&api_url)
            .headers(build_headers(&req_headers))
            .send()
            .await
            .map_err(|e| ExtractError::Network(format!("bilibili wbi playurl: {e}")))?;
        let json: Value = api_resp
            .json()
            .await
            .map_err(|e| ExtractError::Parse(format!("bilibili playurl json: {e}")))?;

        let api_code = json.get("code").and_then(Value::as_i64).unwrap_or(0);
        if api_code != 0 {
            let api_msg = json
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("未知錯誤");
            return Err(ExtractError::Parse(format!(
                "Bilibili API 回傳錯誤 ({api_code}): {api_msg}"
            )));
        }

        let data = json
            .get("data")
            .ok_or_else(|| ExtractError::Parse("bilibili playurl missing data".to_string()))?;
        let streams = parse_playinfo_data(data, &req_headers)?;

        Ok(ExtractionResult::Single {
            title: title.clone(),
            webpage_url: final_url,
            thumbnail_url: thumb.and_then(|u| Url::parse(&u).ok()),
            duration_secs: duration,
            suggested_filename: Some(format!("{title}.mp4")),
            streams,
        })
    }
}

/// Computes `mixin_key` from Bilibili WBI `img_key` + `sub_key`.
pub fn build_wbi_mixin_key(img_key: &str, sub_key: &str) -> String {
    let raw: Vec<char> = format!("{img_key}{sub_key}").chars().collect();
    MIXIN_KEY_ENC_TAB
        .iter()
        .filter_map(|&idx| raw.get(idx).copied())
        .take(32)
        .collect()
}

/// Signs Bilibili WBI parameters (`wts` + sorted query + `w_rid`).
pub fn sign_wbi_params(params: &BTreeMap<String, String>, img_key: &str, sub_key: &str) -> String {
    let mixin_key = build_wbi_mixin_key(img_key, sub_key);
    let mut query_parts = Vec::with_capacity(params.len());
    for (k, v) in params {
        let filtered: String = v
            .chars()
            .filter(|c| !matches!(c, '!' | '\'' | '(' | ')' | '*'))
            .collect();
        query_parts.push(format!("{}={}", encode_uri_component(k), encode_uri_component(&filtered)));
    }
    let query = query_parts.join("&");
    let mut hasher = Md5::new();
    hasher.update(format!("{query}{mixin_key}").as_bytes());
    let w_rid = hex::encode(hasher.finalize());
    format!("{query}&w_rid={w_rid}")
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn fetch_wbi_keys(
    client: &reqwest::Client,
    headers: &HashMap<String, String>,
) -> Result<(String, String), ExtractError> {
    let resp = client
        .get("https://api.bilibili.com/x/web-interface/nav")
        .headers(build_headers(headers))
        .send()
        .await
        .map_err(|e| ExtractError::Network(format!("bilibili nav: {e}")))?;

    let json: Value = resp
        .json()
        .await
        .map_err(|e| ExtractError::Parse(format!("bilibili nav json: {e}")))?;

    let wbi = &json["data"]["wbi_img"];
    let extract_stem = |u: &str| -> Option<String> {
        let last = u.rsplit('/').next()?;
        Some(last.split('.').next()?.to_string())
    };
    let img_key = wbi["img_url"]
        .as_str()
        .and_then(extract_stem)
        .ok_or_else(|| ExtractError::Parse("missing wbi img_url".to_string()))?;
    let sub_key = wbi["sub_url"]
        .as_str()
        .and_then(extract_stem)
        .ok_or_else(|| ExtractError::Parse("missing wbi sub_url".to_string()))?;
    Ok((img_key, sub_key))
}

pub fn parse_bilibili_html(
    page_url: &Url,
    html: &str,
    headers: &HashMap<String, String>,
) -> Result<ExtractionResult, ExtractError> {
    let (_bvid, _cid, title, duration, thumb) = parse_initial_state_ids(page_url, html)?;

    // Check multi-part playlist when URL doesn't select a specific `?p=N` query key.
    let has_explicit_part = page_url.query_pairs().any(|(k, _)| k == "p");
    if !has_explicit_part
        && let Some(pages) = parse_initial_pages(page_url, html)
        && pages.len() > 1
    {
        return Ok(ExtractionResult::Playlist {
            title,
            webpage_url: page_url.clone(),
            entries: pages,
        });
    }

    let playinfo = extract_json_var(html, "window.__playinfo__=")?;
    let data = playinfo
        .get("data")
        .or_else(|| playinfo.get("result"))
        .ok_or_else(|| ExtractError::Parse("bilibili __playinfo__ missing data".to_string()))?;

    let streams = parse_playinfo_data(data, headers)?;
    Ok(ExtractionResult::Single {
        title: title.clone(),
        webpage_url: page_url.clone(),
        thumbnail_url: thumb.and_then(|u| Url::parse(&u).ok()),
        duration_secs: duration,
        suggested_filename: Some(format!("{title}.mp4")),
        streams,
    })
}

fn parse_initial_state_ids(
    page_url: &Url,
    html: &str,
) -> Result<(String, u64, String, Option<u64>, Option<String>), ExtractError> {
    let state = extract_json_var(html, "window.__INITIAL_STATE__=")?;
    let vdata = &state["videoData"];
    let bvid = vdata["bvid"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mut cid = vdata["cid"].as_u64().unwrap_or(0);
    let mut title = vdata["title"]
        .as_str()
        .unwrap_or("bilibili_video")
        .to_string();
    let mut duration = vdata["duration"].as_u64();
    let thumb = vdata["pic"].as_str().map(ToString::to_string);

    if let Some(p_num) = page_url
        .query_pairs()
        .find(|(k, _)| k == "p")
        .and_then(|(_, v)| v.parse::<u64>().ok())
        && let Some(pages) = vdata["pages"].as_array()
        && let Some(page) = pages
            .iter()
            .find(|p| p["page"].as_u64() == Some(p_num))
            .or_else(|| pages.get(p_num.saturating_sub(1) as usize))
    {
        if let Some(p_cid) = page["cid"].as_u64() {
            cid = p_cid;
        }
        if let Some(part_name) = page["part"].as_str()
            && !part_name.trim().is_empty()
            && pages.len() > 1
        {
            title = format!("{title} - P{p_num} {part_name}");
        }
        if let Some(p_dur) = page["duration"].as_u64() {
            duration = Some(p_dur);
        }
    }

    if bvid.is_empty() && cid == 0 {
        return Err(ExtractError::Parse("missing bvid/cid in __INITIAL_STATE__".to_string()));
    }
    Ok((bvid, cid, title, duration, thumb))
}

fn parse_initial_pages(page_url: &Url, html: &str) -> Option<Vec<PlaylistEntry>> {
    let state = extract_json_var(html, "window.__INITIAL_STATE__=").ok()?;
    let pages = state["videoData"]["pages"].as_array()?;
    let mut entries = Vec::new();
    for (idx, p) in pages.iter().enumerate() {
        let part_num = p["page"].as_u64().unwrap_or((idx + 1) as u64);
        let part_title = p["part"].as_str().unwrap_or("Part").to_string();
        let dur = p["duration"].as_u64();
        let mut entry_url = page_url.clone();
        entry_url.set_query(Some(&format!("p={part_num}")));
        entries.push(PlaylistEntry {
            index: idx,
            title: part_title,
            url: entry_url,
            duration_secs: dur,
        });
    }
    Some(entries)
}

fn parse_playinfo_data(
    data: &Value,
    ctx_headers: &HashMap<String, String>,
) -> Result<Vec<MediaStream>, ExtractError> {
    let mut cdn_headers = ctx_headers.clone();
    cdn_headers.insert(
        "referer".to_string(),
        "https://www.bilibili.com/".to_string(),
    );
    cdn_headers
        .entry("user-agent".to_string())
        .or_insert_with(|| DEFAULT_USER_AGENT.to_string());

    let mut streams = Vec::new();

    if let Some(dash) = data.get("dash") {
        if let Some(videos) = dash.get("video").and_then(|v| v.as_array()) {
            for (idx, v) in videos.iter().enumerate() {
                let Some(url_str) = v["baseUrl"]
                    .as_str()
                    .or_else(|| v["base_url"].as_str())
                else {
                    continue;
                };
                let Ok(url) = Url::parse(url_str) else {
                    continue;
                };
                let w = v["width"].as_u64().map(|x| x as u32);
                let h = v["height"].as_u64().map(|x| x as u32);
                let bw = v["bandwidth"].as_u64();
                let codecs = v["codecs"].as_str().map(ToString::to_string);
                let fps = v["frameRate"]
                    .as_str()
                    .and_then(|s| s.parse::<f32>().ok());
                let qn = v["id"].as_u64().unwrap_or(0);

                streams.push(MediaStream {
                    id: format!("bili-v-{qn}-{idx}"),
                    label: format!(
                        "Video {}p {}",
                        h.unwrap_or(0),
                        codecs.as_deref().unwrap_or("")
                    )
                    .trim()
                    .to_string(),
                    url: url.clone(),
                    protocol: StreamProtocol::DashMpd,
                    media_type: MediaType::VideoOnly,
                    container: "m4s".to_string(),
                    resolution: w.zip(h),
                    fps,
                    bitrate_bps: bw,
                    codecs,
                    estimated_size: None,
                    headers: cdn_headers.clone(),
                    source: MediaSource::Direct {
                        url,
                        expected_size: None,
                        accept_ranges: Some(true),
                    },
                });
            }
        }

        if let Some(audios) = dash.get("audio").and_then(|a| a.as_array()) {
            for (idx, a) in audios.iter().enumerate() {
                let Some(url_str) = a["baseUrl"]
                    .as_str()
                    .or_else(|| a["base_url"].as_str())
                else {
                    continue;
                };
                let Ok(url) = Url::parse(url_str) else {
                    continue;
                };
                let bw = a["bandwidth"].as_u64();
                let codecs = a["codecs"].as_str().map(ToString::to_string);
                streams.push(MediaStream {
                    id: format!("bili-a-{idx}"),
                    label: format!("Audio ({} kbps)", bw.unwrap_or(0) / 1000),
                    url: url.clone(),
                    protocol: StreamProtocol::DashMpd,
                    media_type: MediaType::AudioOnly,
                    container: "m4a".to_string(),
                    resolution: None,
                    fps: None,
                    bitrate_bps: bw,
                    codecs,
                    estimated_size: None,
                    headers: cdn_headers.clone(),
                    source: MediaSource::Direct {
                        url,
                        expected_size: None,
                        accept_ranges: Some(true),
                    },
                });
            }
        }
    }

    if streams.is_empty()
        && let Some(durl) = data.get("durl").and_then(|d| d.as_array())
        && let Some(first) = durl.first()
        && let Some(url_str) = first["url"].as_str()
        && let Ok(url) = Url::parse(url_str)
    {
        let size = first["size"].as_u64();
        streams.push(MediaStream {
            id: "bili-durl-0".to_string(),
            label: "Muxed MP4".to_string(),
            url: url.clone(),
            protocol: StreamProtocol::DirectHttp,
            media_type: MediaType::Muxed,
            container: "mp4".to_string(),
            resolution: None,
            fps: None,
            bitrate_bps: None,
            codecs: None,
            estimated_size: size,
            headers: cdn_headers,
            source: MediaSource::Direct {
                url,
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

    Ok(streams)
}

fn extract_json_var(html: &str, marker: &str) -> Result<Value, ExtractError> {
    let idx = html
        .find(marker)
        .ok_or_else(|| ExtractError::Parse(format!("marker {marker} not found")))?;
    let rest = &html[idx + marker.len()..];
    let open = rest
        .find('{')
        .ok_or_else(|| ExtractError::Parse(format!("missing JSON object after {marker}")))?;
    let slice = crate::js_sandbox::extract_balanced_braces(rest, open)
        .ok_or_else(|| ExtractError::Parse(format!("unbalanced JSON after {marker}")))?;
    let _ = Regex::new;
    serde_json::from_str(slice)
        .map_err(|e| ExtractError::Parse(format!("invalid JSON for {marker}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wbi_signing_matches_known_reference_algorithm() {
        // Known BAC reference vector for WBI key permutation + MD5 signature.
        let img = "7cd084941338484aae1ad9425b84077c";
        let sub = "4932caff0ff746eab6f01bf08b70ac45";
        assert_eq!(
            build_wbi_mixin_key(img, sub),
            "ea1db124af3c7062474693fa704f4ff8"
        );

        let params = BTreeMap::from([
            ("bar".to_string(), "514".to_string()),
            ("baz".to_string(), "1919810".to_string()),
            ("foo".to_string(), "114".to_string()),
            ("wts".to_string(), "1702204169".to_string()),
        ]);
        let signed = sign_wbi_params(&params, img, sub);
        assert_eq!(
            signed,
            "bar=514&baz=1919810&foo=114&wts=1702204169&w_rid=6149fdadf571698ca7e6a567265cd0ee"
        );
    }

    #[test]
    fn parses_recorded_bilibili_ssr_html_dash_tracks() {
        let html = r#"
        <html><head><script>
        window.__INITIAL_STATE__={"videoData":{"bvid":"BV1xx411c7mD","cid":12345,"title":"Rust Engine Demo","duration":180,"pic":"https://i0.hdslb.com/bfs/archive/test.jpg","pages":[{"page":1,"part":"P1","duration":180}]}};
        window.__playinfo__={"code":0,"data":{"dash":{"video":[{"id":80,"baseUrl":"https://upos.bilivideo.com/v1080.m4s","bandwidth":3200000,"width":1920,"height":1080,"frameRate":"60","codecs":"avc1.640032"}],"audio":[{"id":30280,"baseUrl":"https://upos.bilivideo.com/a192.m4s","bandwidth":192000,"codecs":"mp4a.40.2"}]}}};
        </script></head></html>"#;

        let url = Url::parse("https://www.bilibili.com/video/BV1xx411c7mD").unwrap();
        let res = parse_bilibili_html(&url, html, &HashMap::new()).unwrap();
        let ExtractionResult::Single { title, streams, .. } = res else {
            panic!("expected single");
        };
        assert_eq!(title, "Rust Engine Demo");
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].media_type, MediaType::VideoOnly);
        assert_eq!(
            streams[0].headers.get("referer").map(String::as_str),
            Some("https://www.bilibili.com/")
        );
        assert_eq!(streams[1].media_type, MediaType::AudioOnly);
    }

    #[test]
    fn resolves_specific_cid_for_multipart_p_query() {
        let html = r#"<html><script>
        window.__INITIAL_STATE__={"videoData":{"bvid":"BV1test","cid":111,"title":"Series","duration":200,"pages":[{"page":1,"cid":111,"part":"Intro","duration":100},{"page":2,"cid":222,"part":"DeepDive","duration":120}]}};
        </script></html>"#;
        let url = Url::parse("https://www.bilibili.com/video/BV1test?p=2").unwrap();
        let (bvid, cid, title, dur, _) = parse_initial_state_ids(&url, html).unwrap();
        assert_eq!(bvid, "BV1test");
        assert_eq!(cid, 222);
        assert_eq!(title, "Series - P2 DeepDive");
        assert_eq!(dur, Some(120));
    }
}
