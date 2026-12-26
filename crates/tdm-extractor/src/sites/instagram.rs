use std::collections::{HashMap, HashSet};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tdm_core::{
    ExtractContext, ExtractError, ExtractionResult, MediaSource, MediaStream, MediaType,
    PlaylistEntry, SiteExtractor, StreamProtocol,
};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::http::{DEFAULT_USER_AGENT, build_client, build_headers};

pub const IG_WEB_APP_ID: &str = "936619743392459";
const IG_ASBD_ID: &str = "129477";
const IG_LEGACY_TIMELINE_QUERY_HASH: &str = "69cba40317214236af40e7efa697781d";
const IG_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const RELAY_CACHE_TTL: Duration = Duration::from_secs(6 * 3600);
const MAX_CRAWL_PAGES: usize = 400; // up to ~4,800 posts per crawl

const RESERVED_IG_SEGMENTS: &[&str] = &[
    "p",
    "reel",
    "reels",
    "tv",
    "stories",
    "explore",
    "direct",
    "accounts",
    "challenge",
    "about",
    "legal",
    "developer",
    "graphql",
    "api",
    "static",
    "aclick",
    "sem",
    "directory",
    "topics",
    "web",
    "session",
    "oauth",
    "emails",
    "privacy",
    "safety",
    "press",
    "jobs",
    "archive",
    "your_activity",
    "settings",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstagramProfileTab {
    Posts,
    Reels,
    Tagged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstagramRoute {
    Profile {
        username: String,
        tab: InstagramProfileTab,
    },
    Post {
        shortcode: String,
        slide_index: Option<usize>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IgMediaFilter {
    #[default]
    All,
    Image,
    Video,
}

#[derive(Debug, Clone)]
pub struct IgCrawlOptions {
    pub url: Url,
    pub headers: HashMap<String, String>,
    pub proxy: Option<String>,
    pub filter: IgMediaFilter,
    pub max_posts: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IgCrawlProgress {
    pub username: String,
    pub pages_fetched: usize,
    pub posts_discovered: usize,
    pub total_posts: Option<usize>,
    pub files_yielded: usize,
}

#[derive(Debug, Clone)]
pub struct IgResolvedFile {
    pub url: Url,
    pub filename: String,
    pub shortcode: String,
    pub is_video: bool,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct IgSlideMedia {
    url: Url,
    is_video: bool,
    width: Option<u32>,
    height: Option<u32>,
    ext: String,
}

#[derive(Debug, Clone)]
struct IgPostMedia {
    shortcode: String,
    pk: Option<String>,
    username: Option<String>,
    coauthors: Vec<String>,
    taken_at: Option<u64>,
    caption: Option<String>,
    thumbnail_url: Option<Url>,
    slides: Vec<IgSlideMedia>,
    needs_video_hydration: bool,
}

#[derive(Debug, Clone, Default)]
struct CachedRelayOps {
    posts_doc_id: Option<String>,
    reels_doc_id: Option<String>,
    tagged_doc_id: Option<String>,
    pv_flags: HashMap<String, Value>,
    fetched_at: Option<Instant>,
}

#[derive(Debug, Default)]
struct IgHtmlBootstrap {
    lsd: Option<String>,
    fb_dtsg: Option<String>,
    csrf_token: Option<String>,
    app_id: Option<String>,
    user_id: Option<String>,
    total_posts: Option<usize>,
    end_cursor: Option<String>,
    has_next_page: Option<bool>,
    initial_posts: Vec<IgPostMedia>,
    bundle_urls: Vec<String>,
    pv_flags: HashMap<String, Value>,
}

static RELAY_OPS_CACHE: OnceLock<RwLock<CachedRelayOps>> = OnceLock::new();

fn relay_cache() -> &'static RwLock<CachedRelayOps> {
    RELAY_OPS_CACHE.get_or_init(|| RwLock::new(CachedRelayOps::default()))
}

/// Checks whether `url` points to an Instagram web page (`instagram.com`, `instagr.am`).
pub fn is_instagram_web_url(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    h == "instagram.com"
        || h.ends_with(".instagram.com")
        || h == "instagr.am"
        || h == "ddinstagram.com"
        || h.ends_with(".ddinstagram.com")
}

/// Checks whether `url` points to an Instagram / Meta CDN media asset (`cdninstagram.com` or `fbcdn.net` IG paths).
pub fn is_instagram_cdn_url(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    if h == "cdninstagram.com" || h.ends_with(".cdninstagram.com") {
        return true;
    }
    if h.ends_with(".fbcdn.net") {
        let path = url.path().to_ascii_lowercase();
        let query = url.query().unwrap_or_default().to_ascii_lowercase();
        if h.contains("instagram")
            || query.contains("ig_cache_key")
            || path.contains("/t51.")
            || path.contains("/t50.")
        {
            return true;
        }
    }
    false
}

/// Injects standard `Referer` and `User-Agent` headers required by Instagram web & CDN servers.
pub fn apply_instagram_headers(url: &Url, headers: &mut HashMap<String, String>) {
    if !is_instagram_web_url(url) && !is_instagram_cdn_url(url) {
        return;
    }
    if !headers.keys().any(|k| k.eq_ignore_ascii_case("referer")) {
        headers.insert(
            "Referer".to_string(),
            "https://www.instagram.com/".to_string(),
        );
    }
    if !headers.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
    }
}

/// Extracts a clean filename from an Instagram CDN URL (supporting optional `#tdm_fn=...` hint).
pub fn infer_instagram_filename(url: &Url) -> Option<String> {
    if let Some(frag) = url.fragment() {
        for part in frag.split('&') {
            if let Some(raw_fn) = part.strip_prefix("tdm_fn=")
                && let Ok(decoded) = urlencoding_decode(raw_fn)
            {
                let trimmed = decoded.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    let last = url.path_segments()?.next_back()?.trim();
    if last.is_empty() || !last.contains('.') || last.len() > 180 {
        return None;
    }
    Some(last.to_string())
}

fn urlencoding_decode(input: &str) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16).ok_or(())?;
            let lo = (bytes[i + 2] as char).to_digit(16).ok_or(())?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn is_valid_ig_username(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 30
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
        && !RESERVED_IG_SEGMENTS
            .iter()
            .any(|r| r.eq_ignore_ascii_case(s))
}

fn is_valid_shortcode(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Classifies an Instagram URL into either a User Profile (`/{username}/`) or Single Post/Reel (`/p/{code}/`).
pub fn parse_instagram_route(url: &Url) -> Option<InstagramRoute> {
    if !is_instagram_web_url(url) {
        return None;
    }

    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return None;
    }

    let slide_index = url
        .query_pairs()
        .find(|(k, _)| k == "img_index")
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .filter(|&n| n >= 1);

    let first = segs[0];
    let first_lower = first.to_ascii_lowercase();

    if matches!(first_lower.as_str(), "p" | "reel" | "reels" | "tv") {
        let code = segs.get(1).copied()?;
        if is_valid_shortcode(code) {
            return Some(InstagramRoute::Post {
                shortcode: code.to_string(),
                slide_index,
            });
        }
        return None;
    }

    if segs.len() >= 3 {
        let second_lower = segs[1].to_ascii_lowercase();
        if matches!(second_lower.as_str(), "p" | "reel" | "reels" | "tv")
            && is_valid_shortcode(segs[2])
        {
            return Some(InstagramRoute::Post {
                shortcode: segs[2].to_string(),
                slide_index,
            });
        }
    }

    if is_valid_ig_username(first) {
        let tab = match segs.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
            None => InstagramProfileTab::Posts,
            Some("reels") => InstagramProfileTab::Reels,
            Some("tagged") => InstagramProfileTab::Tagged,
            Some(_) => return None,
        };
        return Some(InstagramRoute::Profile {
            username: first.to_string(),
            tab,
        });
    }

    None
}

/// Converts a standard 11-character Instagram Base64url shortcode into its numeric `media_id`.
pub fn shortcode_to_media_id(shortcode: &str) -> Option<u128> {
    let trimmed = shortcode.trim();
    if trimmed.is_empty() {
        return None;
    }
    let prefix = if trimmed.len() > 11 {
        &trimmed[..11]
    } else {
        trimmed
    };
    let mut id: u128 = 0;
    for b in prefix.bytes() {
        let pos = IG_ALPHABET.iter().position(|&c| c == b)? as u128;
        id = id.checked_mul(64)?.checked_add(pos)?;
    }
    (id > 0).then_some(id)
}

fn header_ci<'a>(headers: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.trim().is_empty())
}

fn strip_internal_tdm_headers(headers: &HashMap<String, String>) -> HashMap<String, String> {
    headers
        .iter()
        .filter(|(k, _)| !k.to_ascii_lowercase().starts_with("x-tdm-ig-"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn extract_cookie_value(headers: &HashMap<String, String>, cookie_name: &str) -> Option<String> {
    let raw_cookie = header_ci(headers, "cookie")?;
    for part in raw_cookie.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == cookie_name
        {
            let val = v.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn build_ig_api_headers(
    ctx_headers: &HashMap<String, String>,
    referer: &str,
    app_id: Option<&str>,
    csrf_fallback: Option<&str>,
    lsd: Option<&str>,
) -> HashMap<String, String> {
    let mut out = strip_internal_tdm_headers(ctx_headers);
    if !out.keys().any(|k| k.eq_ignore_ascii_case("referer")) {
        out.insert("Referer".to_string(), referer.to_string());
    }
    if !out.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
        out.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
    }
    out.insert("Origin".to_string(), "https://www.instagram.com".to_string());
    out.insert(
        "X-IG-App-ID".to_string(),
        app_id.unwrap_or(IG_WEB_APP_ID).to_string(),
    );
    out.insert("X-ASBD-ID".to_string(), IG_ASBD_ID.to_string());
    out.insert("X-Requested-With".to_string(), "XMLHttpRequest".to_string());
    out.insert("Accept".to_string(), "*/*".to_string());
    out.insert("Sec-Fetch-Site".to_string(), "same-origin".to_string());
    out.insert("Sec-Fetch-Mode".to_string(), "cors".to_string());
    out.insert("Sec-Fetch-Dest".to_string(), "empty".to_string());

    if !out.keys().any(|k| k.eq_ignore_ascii_case("x-ig-www-claim")) {
        let claim = header_ci(ctx_headers, "x-tdm-ig-claim")
            .unwrap_or("0")
            .to_string();
        out.insert("X-IG-WWW-Claim".to_string(), claim);
    }

    if let Some(csrf) =
        extract_cookie_value(ctx_headers, "csrftoken").or_else(|| csrf_fallback.map(ToOwned::to_owned))
    {
        out.insert("X-CSRFToken".to_string(), csrf);
    }
    if let Some(lsd_tok) = lsd.filter(|s| !s.is_empty()) {
        out.insert("X-FB-LSD".to_string(), lsd_tok.to_string());
    }
    out
}

fn format_unix_ymd(ts_secs: u64) -> String {
    let z = (ts_secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}{m:02}{d:02}")
}

fn infer_ext_from_url(url: &Url, is_video: bool) -> String {
    if is_video {
        return "mp4".to_string();
    }
    if let Some(last) = url.path_segments().and_then(|mut s| s.next_back())
        && let Some((_, ext)) = last.rsplit_once('.')
    {
        let lower = ext.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "heic" | "mp4"
        ) {
            return if lower == "jpeg" {
                "jpg".to_string()
            } else {
                lower
            };
        }
    }
    "jpg".to_string()
}

fn strip_for_loop_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("for (;;);")
        .map(str::trim)
        .unwrap_or(trimmed)
}

// ---- Dynamic Relay Bundle & SSR Bootstrap Discovery (`gallery-dl` technique in Pure Rust) ----

/// Parses Instagram's SSR profile HTML for `lsd`, `fb_dtsg`, `csrf_token`, initial posts, cursor, and JS bundle URLs.
fn parse_ig_html_bootstrap(html: &str, target_username: &str) -> IgHtmlBootstrap {
    let mut boot = IgHtmlBootstrap::default();

    if let Ok(lsd_re) = Regex::new(r#""LSD"\s*,\s*\[\]\s*,\s*\{\s*"token"\s*:\s*"([^"]+)""#)
        && let Some(cap) = lsd_re.captures(html)
    {
        boot.lsd = Some(cap[1].to_string());
    }
    if boot.lsd.is_none()
        && let Ok(lsd_alt) = Regex::new(r#"name="lsd"\s+value="([^"]+)""#)
        && let Some(cap) = lsd_alt.captures(html)
    {
        boot.lsd = Some(cap[1].to_string());
    }

    if let Ok(dtsg_re) =
        Regex::new(r#""DTSGInit(?:ial)?Data"\s*,\s*\[\]\s*,\s*\{\s*"token"\s*:\s*"([^"]+)""#)
        && let Some(cap) = dtsg_re.captures(html)
    {
        boot.fb_dtsg = Some(cap[1].to_string());
    }

    if let Ok(csrf_re) = Regex::new(r#""csrf_token"\s*:\s*"([^"]+)""#)
        && let Some(cap) = csrf_re.captures(html)
    {
        boot.csrf_token = Some(cap[1].to_string());
    }

    if let Ok(app_re) = Regex::new(r#""X-IG-App-ID"\s*:\s*"(\d+)""#)
        && let Some(cap) = app_re.captures(html)
    {
        boot.app_id = Some(cap[1].to_string());
    }

    if let Ok(src_re) = Regex::new(r#"(https://[^"'\s>]+/rsrc\.php/[^"'\s>]+?\.js[^"'\s>]*)"#) {
        let mut seen = HashSet::new();
        for cap in src_re.captures_iter(html) {
            let clean = cap[1].replace("&amp;", "&");
            if seen.insert(clean.clone()) {
                boot.bundle_urls.push(clean);
            }
        }
    }

    if let Ok(script_re) = Regex::new(r#"(?is)<script[^>]*type="application/json"[^>]*>(.*?)</script>"#)
    {
        let mut seen_codes = HashSet::new();
        for cap in script_re.captures_iter(html) {
            let body = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            if body.len() > 8 * 1024 * 1024 {
                continue;
            }
            if !(body.contains("image_versions2")
                || body.contains("video_versions")
                || body.contains("edge_owner_to_timeline_media")
                || body.contains("xdt_api__v1__feed__")
                || body.contains("__relay_internal__pv__")
                || body.contains(target_username))
            {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(body) {
                walk_bootstrap_json(&val, target_username, &mut boot, &mut seen_codes, 0);
            }
        }
    }

    boot
}

fn walk_bootstrap_json(
    val: &Value,
    target_username: &str,
    boot: &mut IgHtmlBootstrap,
    seen_codes: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 18 {
        return;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if k.starts_with("__relay_internal__pv__")
                    && (v.is_boolean() || v.is_number() || v.is_string())
                {
                    boot.pv_flags.insert(k.clone(), v.clone());
                }
            }

            if let Some(uname) = map.get("username").and_then(Value::as_str)
                && uname.eq_ignore_ascii_case(target_username)
            {
                if let Some(uid) = map
                    .get("pk")
                    .or_else(|| map.get("id"))
                    .and_then(|v| {
                        v.as_str()
                            .map(ToOwned::to_owned)
                            .or_else(|| v.as_u64().map(|n| n.to_string()))
                    })
                    && uid.chars().all(|c| c.is_ascii_digit())
                {
                    boot.user_id = Some(uid);
                }
                if let Some(cnt) = map
                    .get("edge_owner_to_timeline_media")
                    .and_then(|e| e.get("count"))
                    .or_else(|| map.get("media_count"))
                    .and_then(Value::as_u64)
                {
                    boot.total_posts = Some(cnt as usize);
                }
            }

            if let Some(conn) = map
                .get("xdt_api__v1__feed__user_timeline_graphql_connection")
                .or_else(|| map.get("edge_owner_to_timeline_media"))
            {
                if let Some(pi) = conn.get("page_info") {
                    if let Some(has_next) = pi.get("has_next_page").and_then(Value::as_bool) {
                        boot.has_next_page = Some(has_next);
                    }
                    if let Some(cur) = pi
                        .get("end_cursor")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        boot.end_cursor = Some(cur.to_string());
                    }
                }
            }

            if let Some(post) = parse_ig_media_node(val) {
                if post_matches_profile(&post, target_username, InstagramProfileTab::Posts)
                    && seen_codes.insert(post.shortcode.clone())
                {
                    boot.initial_posts.push(post);
                }
                // Stop recursing into carousel_media / edge_sidecar_to_children so child slides
                // are not parsed a second time as standalone 00000000 posts!
                return;
            }

            for child in map.values() {
                walk_bootstrap_json(child, target_username, boot, seen_codes, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk_bootstrap_json(item, target_username, boot, seen_codes, depth + 1);
            }
        }
        _ => {}
    }
}

/// Extracts Relay operation `doc_id`s and `__relay_internal__pv__*` provider flags from a compiled Instagram JS bundle.
fn extract_relay_ops_from_js_bundle(js: &str, out: &mut CachedRelayOps) {
    // Pattern 1: __d("PolarisProfilePostsTabContentQuery_connection_instagramRelayOperation",[],(function(...){e.exports="9310670392322965"}),null)
    if let Ok(re_op) = Regex::new(
        r#"__d\("([A-Za-z0-9_]*PolarisProfile(?:Posts|Reels|Tagged)[A-Za-z0-9_]*_instagramRelayOperation)"[^;]{0,200}?exports\s*=\s*"(\d{10,26})""#,
    ) {
        for cap in re_op.captures_iter(js) {
            assign_relay_op_id(&cap[1], &cap[2], out);
        }
    }

    // Pattern 2: Relay $Parameters object {id:"9310670392322965",metadata:{},name:"PolarisProfilePostsTabContentQuery_connection",...}
    if let Ok(re_param) = Regex::new(
        r#"id\s*:\s*"(\d{10,26})"\s*,\s*metadata\s*:\s*\{[^}]{0,120}\}\s*,\s*name\s*:\s*"(PolarisProfile(?:Posts|Reels|Tagged)[A-Za-z0-9_]*)""#,
    ) {
        for cap in re_param.captures_iter(js) {
            assign_relay_op_id(&cap[2], &cap[1], out);
        }
    }

    // Extract any __relay_internal__pv__* variable names near PolarisProfile queries
    if js.contains("PolarisProfilePosts")
        && let Ok(re_pv) = Regex::new(r#"__relay_internal__pv__[A-Za-z0-9_]+"#)
    {
        for m in re_pv.find_iter(js) {
            out.pv_flags
                .entry(m.as_str().to_string())
                .or_insert(Value::Bool(true));
        }
    }
}

fn assign_relay_op_id(op_name: &str, doc_id: &str, out: &mut CachedRelayOps) {
    let lower = op_name.to_ascii_lowercase();
    if lower.contains("posts") {
        // Prefer the paginated `*_connection` operation over initial non-connection query when both exist
        if lower.contains("connection") || out.posts_doc_id.is_none() {
            out.posts_doc_id = Some(doc_id.to_string());
        }
    } else if lower.contains("reels") {
        if lower.contains("connection") || out.reels_doc_id.is_none() {
            out.reels_doc_id = Some(doc_id.to_string());
        }
    } else if lower.contains("tagged")
        && (lower.contains("connection") || out.tagged_doc_id.is_none())
    {
        out.tagged_doc_id = Some(doc_id.to_string());
    }
}

async fn resolve_relay_ops(
    client: &reqwest::Client,
    bundle_urls: &[String],
    ctx_headers: &HashMap<String, String>,
    tab: InstagramProfileTab,
) -> CachedRelayOps {
    let mut snapshot = {
        let guard = relay_cache().read().unwrap();
        if let Some(t) = guard.fetched_at
            && t.elapsed() < RELAY_CACHE_TTL
        {
            guard.clone()
        } else {
            CachedRelayOps::default()
        }
    };

    // Accept instant live hints from browser extension MAIN-world `window.require(...)` if provided
    if let Some(hint_posts) = header_ci(ctx_headers, "x-tdm-ig-docid") {
        snapshot.posts_doc_id = Some(hint_posts.trim().to_string());
    }
    if let Some(hint_reels) = header_ci(ctx_headers, "x-tdm-ig-reels-docid")
        .or_else(|| header_ci(ctx_headers, "x-tdm-ig-reelsdocid"))
    {
        snapshot.reels_doc_id = Some(hint_reels.trim().to_string());
    }

    let needed_present = match tab {
        InstagramProfileTab::Posts => snapshot.posts_doc_id.is_some(),
        InstagramProfileTab::Reels => snapshot.reels_doc_id.is_some(),
        InstagramProfileTab::Tagged => snapshot.tagged_doc_id.is_some(),
    };
    if needed_present || bundle_urls.is_empty() {
        return snapshot;
    }

    let mut js_headers = HashMap::new();
    js_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
    js_headers.insert("Referer".to_string(), "https://www.instagram.com/".to_string());
    let req_headers = build_headers(&js_headers);

    let mut stream = futures_util::stream::iter(bundle_urls.iter().take(48).cloned())
        .map(|u| {
            let c = client.clone();
            let h = req_headers.clone();
            async move {
                let resp = c.get(&u).headers(h).send().await.ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                resp.text().await.ok()
            }
        })
        .buffer_unordered(8);

    while let Some(maybe_js) = stream.next().await {
        let Some(js) = maybe_js else {
            continue;
        };
        if js.contains("PolarisProfile") {
            extract_relay_ops_from_js_bundle(&js, &mut snapshot);
            let done = match tab {
                InstagramProfileTab::Posts => {
                    snapshot.posts_doc_id.is_some() && snapshot.reels_doc_id.is_some()
                }
                InstagramProfileTab::Reels => snapshot.reels_doc_id.is_some(),
                InstagramProfileTab::Tagged => snapshot.tagged_doc_id.is_some(),
            };
            if done {
                break;
            }
        }
    }

    if snapshot.posts_doc_id.is_some() || snapshot.reels_doc_id.is_some() {
        snapshot.fetched_at = Some(Instant::now());
        if let Ok(mut guard) = relay_cache().write() {
            *guard = snapshot.clone();
        }
    }

    snapshot
}

/// Self-healing extractor for missing Relay variable errors (e.g. `Variable "$__relay_internal__pv__..." of required type ... was not provided`).
fn parse_missing_graphql_variable(json_resp: &Value) -> Option<String> {
    let errors = json_resp.get("errors")?.as_array()?;
    let var_re = Regex::new(r#"\$([A-Za-z0-9_]+)"#).ok()?;
    for err in errors {
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("");
        if (msg.contains("was not provided") || msg.contains("missing_required_variable_value"))
            && let Some(cap) = var_re.captures(msg)
        {
            return Some(cap[1].to_string());
        }
    }
    None
}

fn post_matches_profile(post: &IgPostMedia, username: &str, tab: InstagramProfileTab) -> bool {
    if tab == InstagramProfileTab::Tagged {
        return true;
    }
    let Some(ref owner) = post.username else {
        return true;
    };
    if owner.eq_ignore_ascii_case(username) {
        return true;
    }
    post.coauthors
        .iter()
        .any(|c| c.eq_ignore_ascii_case(username))
}

fn extract_connection_posts_and_cursor(
    json: &Value,
    target_username: &str,
    tab: InstagramProfileTab,
) -> (Vec<IgPostMedia>, bool, Option<String>) {
    let mut posts = Vec::new();
    let mut seen = HashSet::new();

    let conn = json
        .pointer("/data/xdt_api__v1__feed__user_timeline_graphql_connection")
        .or_else(|| json.pointer("/data/xdt_api__v1__clips__user__connection_v2"))
        .or_else(|| json.pointer("/data/user/edge_owner_to_timeline_media"));

    let mut has_next = false;
    let mut end_cursor = None;

    if let Some(c) = conn {
        if let Some(edges) = c.get("edges").and_then(Value::as_array) {
            for edge in edges {
                let target = edge.get("node").unwrap_or(edge);
                if let Some(p) = parse_ig_media_node(target)
                    && post_matches_profile(&p, target_username, tab)
                    && seen.insert(p.shortcode.clone())
                {
                    posts.push(p);
                }
            }
        }
        if let Some(pi) = c.get("page_info") {
            has_next = pi.get("has_next_page").and_then(Value::as_bool).unwrap_or(false);
            end_cursor = pi
                .get("end_cursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
    } else {
        collect_all_media_nodes(json, target_username, tab, &mut posts, &mut seen, 0);
    }

    (posts, has_next, end_cursor)
}

fn collect_all_media_nodes(
    val: &Value,
    target_username: &str,
    tab: InstagramProfileTab,
    out: &mut Vec<IgPostMedia>,
    seen: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 14 {
        return;
    }
    match val {
        Value::Object(map) => {
            if let Some(p) = parse_ig_media_node(val)
                && post_matches_profile(&p, target_username, tab)
                && seen.insert(p.shortcode.clone())
            {
                out.push(p);
                return;
            }
            for v in map.values() {
                collect_all_media_nodes(v, target_username, tab, out, seen, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_all_media_nodes(item, target_username, tab, out, seen, depth + 1);
            }
        }
        _ => {}
    }
}

async fn hydrate_post_if_needed(
    client: &reqwest::Client,
    post: &mut IgPostMedia,
    api_headers: &HashMap<String, String>,
) {
    if !post.needs_video_hydration && !post.slides.is_empty() {
        return;
    }
    let media_id = post
        .pk
        .clone()
        .or_else(|| shortcode_to_media_id(&post.shortcode).map(|n| n.to_string()));
    let Some(mid) = media_id else {
        return;
    };
    let info_url = format!("https://www.instagram.com/api/v1/media/{mid}/info/");
    if let Ok(resp) = client
        .get(&info_url)
        .headers(build_headers(api_headers))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(json) = resp.json::<Value>().await
        && let Some(first) = json["items"].as_array().and_then(|a| a.first())
        && let Some(hydrated) = parse_ig_media_node(first)
        && !hydrated.slides.is_empty()
    {
        post.slides = hydrated.slides;
        post.needs_video_hydration = false;
        if post.taken_at.is_none() {
            post.taken_at = hydrated.taken_at;
        }
        if post.username.is_none() {
            post.username = hydrated.username;
        }
    }
}

fn expand_post_to_files(
    post: &IgPostMedia,
    fallback_username: &str,
    filter: IgMediaFilter,
    dl_headers: &HashMap<String, String>,
) -> Vec<IgResolvedFile> {
    let owner = post.username.as_deref().unwrap_or(fallback_username);
    let date_prefix = post
        .taken_at
        .map(format_unix_ymd)
        .unwrap_or_else(|| "00000000".to_string());
    let multi = post.slides.len() > 1;

    let mut out = Vec::new();
    for (idx, slide) in post.slides.iter().enumerate() {
        match filter {
            IgMediaFilter::Image if slide.is_video => continue,
            IgMediaFilter::Video if !slide.is_video => continue,
            _ => {}
        }
        let filename = if multi {
            format!(
                "{owner}_{date_prefix}_{}_{:02}.{}",
                post.shortcode,
                idx + 1,
                slide.ext
            )
        } else {
            format!("{owner}_{date_prefix}_{}.{}", post.shortcode, slide.ext)
        };
        out.push(IgResolvedFile {
            url: slide.url.clone(),
            filename,
            shortcode: post.shortcode.clone(),
            is_video: slide.is_video,
            headers: dl_headers.clone(),
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn flush_post_batch<F>(
    client: &reqwest::Client,
    api_headers: &HashMap<String, String>,
    clean_dl_headers: &HashMap<String, String>,
    username: &str,
    filter: IgMediaFilter,
    max_posts_cap: usize,
    seen_codes: &mut HashSet<String>,
    progress: &mut IgCrawlProgress,
    on_page: &mut F,
    batch: Vec<IgPostMedia>,
    page_increment: usize,
) -> bool
where
    F: FnMut(&IgCrawlProgress, Vec<IgResolvedFile>),
{
    let mut fresh = Vec::new();
    for mut p in batch {
        if progress.posts_discovered >= max_posts_cap {
            break;
        }
        if !seen_codes.insert(p.shortcode.clone()) {
            continue;
        }
        hydrate_post_if_needed(client, &mut p, api_headers).await;
        progress.posts_discovered += 1;
        fresh.push(p);
    }
    if page_increment > 0 {
        progress.pages_fetched += page_increment;
    }
    if !fresh.is_empty() {
        let mut page_files = Vec::new();
        for p in &fresh {
            page_files.extend(expand_post_to_files(p, username, filter, clean_dl_headers));
        }
        progress.files_yielded += page_files.len();
        on_page(progress, page_files);
        true
    } else {
        false
    }
}

/// Full Pure-Rust multi-engine Instagram profile crawler (modeled on `gallery-dl` + `instaloader`).
///
/// Streams discovered media files page-by-page via `on_page` without requiring any browser scrolling:
/// - **Engine 1**: Dynamic Relay `doc_id` bundle extraction + cursor pagination on `POST /graphql/query` (`PolarisProfilePostsTabContentQuery_connection` / Reels connection), with automatic missing-variable self-healing.
/// - **Engine 2**: REST v1 `/api/v1/users/web_profile_info/` + `/api/v1/feed/user/{user_id}/?count=12&max_id=...` (and `/api/v1/clips/user/` for Reels).
/// - **Engine 3**: Classic GraphQL `query_hash` cursor pagination + `/api/v1/media/{pk}/info/` video hydration.
pub async fn crawl_instagram_profile<F>(
    opts: IgCrawlOptions,
    cancel: CancellationToken,
    mut on_page: F,
) -> Result<IgCrawlProgress, ExtractError>
where
    F: FnMut(&IgCrawlProgress, Vec<IgResolvedFile>),
{
    let Some(route) = parse_instagram_route(&opts.url) else {
        return Err(ExtractError::UnsupportedUrl(format!(
            "不是有效的 Instagram 網址：{}",
            opts.url
        )));
    };

    let ctx = ExtractContext {
        headers: opts.headers.clone(),
        proxy: opts.proxy.clone(),
        page_title: None,
    };
    let client = build_client(&ctx)?;

    let mut clean_dl_headers = strip_internal_tdm_headers(&opts.headers);
    clean_dl_headers.retain(|k, _| {
        !k.eq_ignore_ascii_case("cookie")
            && !k.eq_ignore_ascii_case("x-ig-www-claim")
            && !k.eq_ignore_ascii_case("x-csrftoken")
    });
    apply_instagram_headers(&opts.url, &mut clean_dl_headers);

    // Single post shortcut if called on `/p/{code}/` or `/reel/{code}/`
    if let InstagramRoute::Post {
        shortcode,
        slide_index,
    } = route
    {
        let canonical = format!("https://www.instagram.com/p/{shortcode}/");
        let api_headers = build_ig_api_headers(&opts.headers, &canonical, None, None, None);
        let post = fetch_single_post_media(&client, &shortcode, &api_headers, &opts.headers)
            .await
            .ok_or_else(|| {
                ExtractError::AuthRequired(format!(
                    "無法解析 Instagram 貼文 ({shortcode})，請確認已登入 Instagram。"
                ))
            })?;
        let owner = post.username.clone().unwrap_or_else(|| "instagram".to_string());
        let mut files = expand_post_to_files(&post, &owner, opts.filter, &clean_dl_headers);
        if let Some(one_based) = slide_index
            && let Some(chosen) = files.get(one_based.saturating_sub(1)).cloned()
        {
            files = vec![chosen];
        }
        let prog = IgCrawlProgress {
            username: owner,
            pages_fetched: 1,
            posts_discovered: 1,
            total_posts: Some(1),
            files_yielded: files.len(),
        };
        if !files.is_empty() {
            on_page(&prog, files);
        }
        return Ok(prog);
    }

    let InstagramRoute::Profile { username, tab } = route else {
        unreachable!()
    };

    let profile_referer = format!("https://www.instagram.com/{username}/");
    let mut nav_headers = strip_internal_tdm_headers(&opts.headers);
    nav_headers.retain(|k, _| {
        !k.eq_ignore_ascii_case("x-ig-www-claim") && !k.eq_ignore_ascii_case("x-csrftoken")
    });
    apply_instagram_headers(&opts.url, &mut nav_headers);
    nav_headers.insert(
        "Accept".to_string(),
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
    );
    nav_headers.insert(
        "Accept-Language".to_string(),
        "zh-TW,zh;q=0.9,en-US;q=0.8,en;q=0.7".to_string(),
    );
    nav_headers.insert("Sec-Fetch-Site".to_string(), "none".to_string());
    nav_headers.insert("Sec-Fetch-Mode".to_string(), "navigate".to_string());
    nav_headers.insert("Sec-Fetch-Dest".to_string(), "document".to_string());
    nav_headers.insert("Sec-Fetch-User".to_string(), "?1".to_string());
    nav_headers.insert("Upgrade-Insecure-Requests".to_string(), "1".to_string());

    // Phase 0: Bootstrap HTML + SSR state + live tokens
    let mut boot = if let Ok(resp) = client
        .get(&profile_referer)
        .headers(build_headers(&nav_headers))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(html) = resp.text().await
    {
        parse_ig_html_bootstrap(&html, &username)
    } else {
        IgHtmlBootstrap::default()
    };

    if let Some(hint_lsd) = header_ci(&opts.headers, "x-tdm-ig-lsd") {
        boot.lsd = Some(hint_lsd.trim().to_string());
    }
    if let Some(hint_dtsg) = header_ci(&opts.headers, "x-tdm-ig-dtsg") {
        boot.fb_dtsg = Some(hint_dtsg.trim().to_string());
    }

    let api_headers = build_ig_api_headers(
        &opts.headers,
        &profile_referer,
        boot.app_id.as_deref(),
        boot.csrf_token.as_deref(),
        boot.lsd.as_deref(),
    );

    // Supplement with `web_profile_info` if user_id / total_posts / initial_posts are missing
    if boot.user_id.is_none() || boot.total_posts.is_none() || boot.initial_posts.is_empty() {
        let info_url =
            format!("https://www.instagram.com/api/v1/users/web_profile_info/?username={username}");
        if let Ok(resp) = client
            .get(&info_url)
            .headers(build_headers(&api_headers))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(json) = resp.json::<Value>().await
        {
            let user_obj = &json["data"]["user"];
            if boot.user_id.is_none()
                && let Some(uid) = user_obj["id"]
                    .as_str()
                    .or_else(|| user_obj["pk"].as_str())
            {
                boot.user_id = Some(uid.to_string());
            }
            if boot.total_posts.is_none()
                && let Some(cnt) = user_obj["edge_owner_to_timeline_media"]["count"].as_u64()
            {
                boot.total_posts = Some(cnt as usize);
            }
            let timeline = &user_obj["edge_owner_to_timeline_media"];
            if boot.end_cursor.is_none()
                && let Some(cur) = timeline["page_info"]["end_cursor"]
                    .as_str()
                    .filter(|s| !s.is_empty())
            {
                boot.end_cursor = Some(cur.to_string());
                boot.has_next_page = timeline["page_info"]["has_next_page"].as_bool();
            }
            if boot.initial_posts.is_empty()
                && let Some(edges) = timeline["edges"].as_array()
            {
                for edge in edges {
                    if let Some(p) = parse_ig_media_node(&edge["node"]) {
                        boot.initial_posts.push(p);
                    }
                }
            }
        }
    }

    let mut seen_codes: HashSet<String> = HashSet::new();
    let mut progress = IgCrawlProgress {
        username: username.clone(),
        pages_fetched: 0,
        posts_discovered: 0,
        total_posts: boot.total_posts,
        files_yielded: 0,
    };

    let max_posts_cap = opts.max_posts.unwrap_or(usize::MAX);

    // Emit initial SSR / web_profile_info posts right away (if Posts tab)
    if tab == InstagramProfileTab::Posts && !boot.initial_posts.is_empty() {
        let initial = std::mem::take(&mut boot.initial_posts);
        flush_post_batch(
            &client,
            &api_headers,
            &clean_dl_headers,
            &username,
            opts.filter,
            max_posts_cap,
            &mut seen_codes,
            &mut progress,
            &mut on_page,
            initial,
            1,
        )
        .await;
    }

    let reached_known_end = |prog: &IgCrawlProgress| -> bool {
        if prog.posts_discovered >= max_posts_cap {
            return true;
        }
        if tab == InstagramProfileTab::Posts
            && let Some(tot) = prog.total_posts
            && tot > 0
            && prog.posts_discovered >= tot
        {
            return true;
        }
        false
    };

    if cancel.is_cancelled() || reached_known_end(&progress) || boot.has_next_page == Some(false) {
        if progress.posts_discovered == 0 && boot.total_posts != Some(0) {
            return Err(auth_required_profile_err(&username, &opts.headers));
        }
        return Ok(progress);
    }

    // ---- Engine 1: Dynamic Relay `doc_id` GraphQL Cursor Pagination (`gallery-dl` primary method) ----
    let relay_ops = resolve_relay_ops(&client, &boot.bundle_urls, &opts.headers, tab).await;
    let active_doc_id = match tab {
        InstagramProfileTab::Posts => relay_ops.posts_doc_id.clone(),
        InstagramProfileTab::Reels => relay_ops.reels_doc_id.clone(),
        InstagramProfileTab::Tagged => relay_ops.tagged_doc_id.clone(),
    };

    let mut gql_exhausted_cleanly = false;

    if let Some(doc_id) = active_doc_id {
        let mut pv_flags: HashMap<String, Value> = HashMap::from([
            (
                "__relay_internal__pv__PolarisIsLoggedInrelayprovider".to_string(),
                Value::Bool(extract_cookie_value(&opts.headers, "sessionid").is_some()),
            ),
            (
                "__relay_internal__pv__PolarisShareSheetV3relayprovider".to_string(),
                Value::Bool(true),
            ),
            (
                "__relay_internal__pv__PolarisFeedShareMenurelayprovider".to_string(),
                Value::Bool(true),
            ),
            (
                "__relay_internal__pv__PolarisMultiCaptionCarouselEnabledrelayprovider".to_string(),
                Value::Bool(true),
            ),
        ]);
        for (k, v) in &relay_ops.pv_flags {
            pv_flags.entry(k.clone()).or_insert_with(|| v.clone());
        }
        for (k, v) in &boot.pv_flags {
            pv_flags.insert(k.clone(), v.clone());
        }

        let friendly_name = match tab {
            InstagramProfileTab::Posts => "PolarisProfilePostsTabContentQuery_connection",
            InstagramProfileTab::Reels => "PolarisProfileReelsTabContentQuery_connection",
            InstagramProfileTab::Tagged => "PolarisProfileTaggedTabContentQuery_connection",
        };

        // Start from SSR cursor if we already emitted Page 1, otherwise start from None (Page 1)
        let mut cursor: Option<String> = if progress.posts_discovered > 0 {
            boot.end_cursor.clone()
        } else {
            None
        };

        // Even if SSR had 12 posts without cursor, calling GraphQL from `after: None` gets Page 1 + valid `end_cursor`!
        for page_num in 0..MAX_CRAWL_PAGES {
            if cancel.is_cancelled() || reached_known_end(&progress) {
                break;
            }
            if tab == InstagramProfileTab::Reels && boot.user_id.is_none() {
                break;
            }

            let mut retry_missing_var = 0u8;
            let page_json: Option<Value> = loop {
                let mut vars = Map::new();
                vars.insert(
                    "after".to_string(),
                    cursor
                        .as_ref()
                        .map(|c| Value::String(c.clone()))
                        .unwrap_or(Value::Null),
                );
                vars.insert("before".to_string(), Value::Null);
                vars.insert("first".to_string(), json!(12));

                match tab {
                    InstagramProfileTab::Reels => {
                        vars.insert(
                            "data".to_string(),
                            json!({
                                "include_feed_video": true,
                                "page_size": 12,
                                "target_user_id": boot.user_id.as_deref().unwrap_or(""),
                            }),
                        );
                    }
                    InstagramProfileTab::Tagged => {
                        vars.insert("count".to_string(), json!(12));
                        if let Some(ref uid) = boot.user_id {
                            vars.insert("user_id".to_string(), Value::String(uid.clone()));
                        } else {
                            vars.insert("username".to_string(), Value::String(username.clone()));
                        }
                        for (k, v) in &pv_flags {
                            vars.insert(k.clone(), v.clone());
                        }
                    }
                    _ => {
                        vars.insert(
                            "data".to_string(),
                            json!({
                                "count": 12,
                                "include_reel_media_seen_timestamp": true,
                                "include_relationship_info": true,
                                "latest_besties_reel_media": true,
                                "latest_reel_media": true,
                            }),
                        );
                        vars.insert("username".to_string(), Value::String(username.clone()));
                        for (k, v) in &pv_flags {
                            vars.insert(k.clone(), v.clone());
                        }
                    }
                }

                let actor_id =
                    extract_cookie_value(&opts.headers, "ds_user_id").unwrap_or_else(|| "0".to_string());
                let encoded_body = {
                    let mut form = url::form_urlencoded::Serializer::new(String::new());
                    form.append_pair("av", &actor_id);
                    form.append_pair("__d", "www");
                    form.append_pair("__user", "0");
                    form.append_pair("__a", "1");
                    form.append_pair("fb_api_caller_class", "RelayModern");
                    form.append_pair("fb_api_req_friendly_name", friendly_name);
                    form.append_pair("variables", &Value::Object(vars).to_string());
                    form.append_pair("server_timestamps", "true");
                    form.append_pair("doc_id", &doc_id);
                    if let Some(ref lsd) = boot.lsd {
                        form.append_pair("lsd", lsd);
                    }
                    if let Some(ref dtsg) = boot.fb_dtsg {
                        form.append_pair("fb_dtsg", dtsg);
                    }
                    form.finish()
                };

                let mut gql_headers = api_headers.clone();
                gql_headers.insert(
                    "Content-Type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                );
                gql_headers.insert("X-FB-Friendly-Name".to_string(), friendly_name.to_string());

                let resp = client
                    .post("https://www.instagram.com/graphql/query")
                    .headers(build_headers(&gql_headers))
                    .body(encoded_body)
                    .send()
                    .await;

                let Ok(r) = resp else {
                    break None;
                };
                if r.status().as_u16() == 429 {
                    if retry_missing_var < 2 {
                        let backoff_ms = 2_800u64 * (retry_missing_var as u64 + 1);
                        tokio::select! {
                            _ = cancel.cancelled() => break None,
                            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                        }
                        retry_missing_var += 1;
                        continue;
                    }
                    break None;
                }
                if !r.status().is_success() {
                    break None;
                }
                let Ok(txt) = r.text().await else {
                    break None;
                };
                let Ok(parsed) = serde_json::from_str::<Value>(strip_for_loop_prefix(&txt)) else {
                    break None;
                };

                // Self-heal if Instagram added a new required Relay provider variable
                if retry_missing_var < 3
                    && let Some(missing_var) = parse_missing_graphql_variable(&parsed)
                {
                    pv_flags.insert(missing_var, Value::Bool(true));
                    retry_missing_var += 1;
                    continue;
                }
                break Some(parsed);
            };

            let Some(json) = page_json else {
                break;
            };

            let (page_posts, has_next, next_cursor) =
                extract_connection_posts_and_cursor(&json, &username, tab);

            if page_posts.is_empty() && !has_next {
                if page_num > 0 {
                    gql_exhausted_cleanly = true;
                }
                break;
            }

            flush_post_batch(
                &client,
                &api_headers,
                &clean_dl_headers,
                &username,
                opts.filter,
                max_posts_cap,
                &mut seen_codes,
                &mut progress,
                &mut on_page,
                page_posts,
                1,
            )
            .await;

            if !has_next || next_cursor.is_none() || next_cursor == cursor {
                gql_exhausted_cleanly = true;
                break;
            }
            cursor = next_cursor;

            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(620)) => {}
            }
        }
    }

    // ---- Engine 2: REST v1 Feed / Clips API (`count=12`, numeric user_id preferred) ----
    if !cancel.is_cancelled() && !gql_exhausted_cleanly && !reached_known_end(&progress) {
        if tab == InstagramProfileTab::Reels {
            if let Some(ref uid) = boot.user_id {
                let mut max_id: Option<String> = None;
                for _ in 0..MAX_CRAWL_PAGES {
                    if cancel.is_cancelled() || reached_known_end(&progress) {
                        break;
                    }
                    let clips_body = {
                        let mut form = url::form_urlencoded::Serializer::new(String::new());
                        form.append_pair("target_user_id", uid);
                        form.append_pair("page_size", "12");
                        form.append_pair("include_feed_video", "true");
                        if let Some(ref cur) = max_id {
                            form.append_pair("max_id", cur);
                        }
                        form.finish()
                    };
                    let mut post_h = api_headers.clone();
                    post_h.insert(
                        "Content-Type".to_string(),
                        "application/x-www-form-urlencoded".to_string(),
                    );
                    let Ok(resp) = client
                        .post("https://www.instagram.com/api/v1/clips/user/")
                        .headers(build_headers(&post_h))
                        .body(clips_body)
                        .send()
                        .await
                    else {
                        break;
                    };
                    if !resp.status().is_success() {
                        break;
                    }
                    let Ok(json) = resp.json::<Value>().await else {
                        break;
                    };
                    let mut batch = Vec::new();
                    if let Some(items) = json["items"].as_array() {
                        for raw in items {
                            let node = raw.get("media").unwrap_or(raw);
                            if let Some(p) = parse_ig_media_node(node) {
                                batch.push(p);
                            }
                        }
                    }
                    flush_post_batch(
                        &client,
                        &api_headers,
                        &clean_dl_headers,
                        &username,
                        opts.filter,
                        max_posts_cap,
                        &mut seen_codes,
                        &mut progress,
                        &mut on_page,
                        batch,
                        1,
                    )
                    .await;

                    let more = json["paging_info"]["more_available"]
                        .as_bool()
                        .unwrap_or(false);
                    let next = json["paging_info"]["max_id"]
                        .as_str()
                        .map(ToOwned::to_owned);
                    if !more || next.is_none() || next == max_id {
                        break;
                    }
                    max_id = next;
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(620)) => {}
                    }
                }
            }
        } else {
            let mut next_max_id: Option<String> = None;
            for _ in 0..MAX_CRAWL_PAGES {
                if cancel.is_cancelled() || reached_known_end(&progress) {
                    break;
                }
                let base = match &boot.user_id {
                    Some(uid) => format!("https://www.instagram.com/api/v1/feed/user/{uid}/?count=12"),
                    None => format!(
                        "https://www.instagram.com/api/v1/feed/user/{username}/username/?count=12"
                    ),
                };
                let feed_url = match &next_max_id {
                    Some(cur) => format!("{base}&max_id={cur}"),
                    None => base,
                };
                let Ok(resp) = client
                    .get(&feed_url)
                    .headers(build_headers(&api_headers))
                    .send()
                    .await
                else {
                    break;
                };
                if !resp.status().is_success() {
                    break;
                }
                let Ok(json) = resp.json::<Value>().await else {
                    break;
                };
                let mut batch = Vec::new();
                if let Some(items) = json["items"].as_array() {
                    for item in items {
                        if let Some(p) = parse_ig_media_node(item)
                            && post_matches_profile(&p, &username, tab)
                        {
                            batch.push(p);
                        }
                    }
                }
                flush_post_batch(
                    &client,
                    &api_headers,
                    &clean_dl_headers,
                    &username,
                    opts.filter,
                    max_posts_cap,
                    &mut seen_codes,
                    &mut progress,
                    &mut on_page,
                    batch,
                    1,
                )
                .await;

                let more = json["more_available"].as_bool().unwrap_or(false);
                let next = json["next_max_id"]
                    .as_str()
                    .map(ToOwned::to_owned)
                    .or_else(|| json["next_max_id"].as_u64().map(|n| n.to_string()));
                if !more || next.is_none() || next == next_max_id {
                    break;
                }
                next_max_id = next;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(620)) => {}
                }
            }
        }
    }

    // ---- Engine 3: Legacy GraphQL `query_hash` Cursor Pagination Fallback (`instaloader` fallback) ----
    if !cancel.is_cancelled()
        && !gql_exhausted_cleanly
        && !reached_known_end(&progress)
        && tab == InstagramProfileTab::Posts
        && let Some(ref uid) = boot.user_id
    {
        let mut cursor = boot.end_cursor.clone();
        for _ in 0..MAX_CRAWL_PAGES {
            if cancel.is_cancelled() || reached_known_end(&progress) {
                break;
            }
            let vars = json!({
                "id": uid,
                "first": 12,
                "after": cursor,
            });
            let Ok(mut q_url) = Url::parse("https://www.instagram.com/graphql/query/") else {
                break;
            };
            q_url
                .query_pairs_mut()
                .append_pair("query_hash", IG_LEGACY_TIMELINE_QUERY_HASH)
                .append_pair("variables", &vars.to_string());

            let Ok(resp) = client
                .get(q_url)
                .headers(build_headers(&api_headers))
                .send()
                .await
            else {
                break;
            };
            if !resp.status().is_success() {
                break;
            }
            let Ok(json) = resp.json::<Value>().await else {
                break;
            };
            let (page_posts, has_next, next_cursor) =
                extract_connection_posts_and_cursor(&json, &username, tab);
            if page_posts.is_empty() && !has_next {
                break;
            }
            flush_post_batch(
                &client,
                &api_headers,
                &clean_dl_headers,
                &username,
                opts.filter,
                max_posts_cap,
                &mut seen_codes,
                &mut progress,
                &mut on_page,
                page_posts,
                1,
            )
            .await;

            if !has_next || next_cursor.is_none() || next_cursor == cursor {
                break;
            }
            cursor = next_cursor;
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(650)) => {}
            }
        }
    }

    if progress.posts_discovered == 0 && boot.total_posts != Some(0) {
        return Err(auth_required_profile_err(&username, &opts.headers));
    }

    Ok(progress)
}

fn auth_required_profile_err(username: &str, headers: &HashMap<String, String>) -> ExtractError {
    if extract_cookie_value(headers, "sessionid").is_some() {
        ExtractError::AuthRequired(format!(
            "無法透過桌面端直接讀取 @{username}（可能為私人帳號，或瀏覽器使用了獨立代理伺服器）。請直接在 Chrome 開啟 instagram.com/{username}/ 點擊右下角「一鍵下載」按鈕，或檢查 TDM-RS「設定 → 代理伺服器」。"
        ))
    } else {
        ExtractError::AuthRequired(format!(
            "Instagram 個人主頁 (@{username}) 需要登入憑證。請在已登入 Instagram 的 Chrome 分頁點擊「一鍵下載」，或至 TDM-RS「設定」填入 Instagram Cookie。"
        ))
    }
}

pub struct InstagramExtractor;

#[async_trait]
impl SiteExtractor for InstagramExtractor {
    fn name(&self) -> &'static str {
        "instagram"
    }

    fn priority(&self) -> i32 {
        95
    }

    fn can_handle(&self, url: &Url) -> bool {
        is_instagram_web_url(url) || is_instagram_cdn_url(url)
    }

    async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError> {
        if is_instagram_cdn_url(url) {
            return extract_instagram_cdn_direct(url, ctx).await;
        }

        let Some(route) = parse_instagram_route(url) else {
            return Err(ExtractError::UnsupportedUrl(format!(
                "不支援的 Instagram 網址格式：{url}"
            )));
        };

        match route {
            InstagramRoute::Post {
                shortcode,
                slide_index,
            } => extract_single_post(url, &shortcode, slide_index, ctx).await,
            InstagramRoute::Profile { username, .. } => {
                extract_profile_for_picker(url, &username, ctx).await
            }
        }
    }
}

async fn extract_instagram_cdn_direct(
    url: &Url,
    ctx: &ExtractContext,
) -> Result<ExtractionResult, ExtractError> {
    let mut headers = strip_internal_tdm_headers(&ctx.headers);
    apply_instagram_headers(url, &mut headers);

    let mut clean_url = url.clone();
    clean_url.set_fragment(None);

    let filename = infer_instagram_filename(url)
        .or_else(|| ctx.page_title.clone())
        .unwrap_or_else(|| "instagram_media.mp4".to_string());

    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| e.len() <= 6 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| infer_ext_from_url(&clean_url, false));

    let is_video = matches!(ext.as_str(), "mp4" | "mov" | "webm");

    let client = build_client(ctx)?;
    let mut expected_size: Option<u64> = None;
    let mut accept_ranges: Option<bool> = None;

    if let Ok(resp) = client
        .get(clean_url.clone())
        .headers(build_headers(&headers))
        .header("Range", "bytes=0-0")
        .send()
        .await
        && (resp.status().is_success() || resp.status() == reqwest::StatusCode::PARTIAL_CONTENT)
    {
        if let Some(cr) = resp.headers().get(reqwest::header::CONTENT_RANGE)
            && let Ok(s) = cr.to_str()
            && let Some((_, total)) = s.rsplit_once('/')
            && let Ok(n) = total.trim().parse::<u64>()
        {
            expected_size = Some(n);
            accept_ranges = Some(true);
        } else if let Some(cl) = resp.headers().get(reqwest::header::CONTENT_LENGTH)
            && let Ok(s) = cl.to_str()
            && let Ok(n) = s.trim().parse::<u64>()
        {
            expected_size = Some(n);
        }
    }

    let stream = MediaStream {
        id: "ig-cdn-direct".to_string(),
        label: if is_video {
            "Instagram 原始影片 (MP4)".to_string()
        } else {
            format!("Instagram 原始圖片 ({})", ext.to_ascii_uppercase())
        },
        url: clean_url.clone(),
        protocol: StreamProtocol::DirectHttp,
        media_type: if is_video {
            MediaType::Muxed
        } else {
            MediaType::Unknown
        },
        container: ext,
        resolution: None,
        fps: None,
        bitrate_bps: None,
        codecs: None,
        estimated_size: expected_size,
        headers,
        source: MediaSource::Direct {
            url: clean_url,
            expected_size,
            accept_ranges,
        },
    };

    Ok(ExtractionResult::Single {
        title: format!("[Instagram] {filename}"),
        webpage_url: url.clone(),
        thumbnail_url: None,
        duration_secs: None,
        suggested_filename: Some(filename),
        streams: vec![stream],
    })
}

async fn fetch_single_post_media(
    client: &reqwest::Client,
    shortcode: &str,
    api_headers: &HashMap<String, String>,
    raw_headers: &HashMap<String, String>,
) -> Option<IgPostMedia> {
    let mut parsed_post: Option<IgPostMedia> = None;

    if let Some(media_id) = shortcode_to_media_id(shortcode) {
        let info_url = format!("https://www.instagram.com/api/v1/media/{media_id}/info/");
        if let Ok(resp) = client
            .get(&info_url)
            .headers(build_headers(api_headers))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(json) = resp.json::<Value>().await
            && let Some(first) = json["items"].as_array().and_then(|a| a.first())
        {
            parsed_post = parse_ig_media_node(first);
        }
    }

    if parsed_post.is_none() {
        let embed_url = format!("https://www.instagram.com/p/{shortcode}/embed/captioned/");
        let mut embed_headers = strip_internal_tdm_headers(raw_headers);
        embed_headers
            .entry("Referer".to_string())
            .or_insert_with(|| "https://www.instagram.com/".to_string());
        embed_headers
            .entry("User-Agent".to_string())
            .or_insert_with(|| DEFAULT_USER_AGENT.to_string());

        if let Ok(resp) = client
            .get(&embed_url)
            .headers(build_headers(&embed_headers))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(html) = resp.text().await
        {
            parsed_post = parse_embed_html(shortcode, &html);
        }
    }

    if parsed_post.is_none() {
        let canonical_post_url = format!("https://www.instagram.com/p/{shortcode}/");
        let mut html_headers = strip_internal_tdm_headers(raw_headers);
        if let Ok(u) = Url::parse(&canonical_post_url) {
            apply_instagram_headers(&u, &mut html_headers);
        }
        if let Ok(resp) = client
            .get(&canonical_post_url)
            .headers(build_headers(&html_headers))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(html) = resp.text().await
        {
            parsed_post = parse_ssr_scripts_for_post(&html, shortcode);
        }
    }

    parsed_post.filter(|p| !p.slides.is_empty())
}

async fn extract_single_post(
    page_url: &Url,
    shortcode: &str,
    slide_index: Option<usize>,
    ctx: &ExtractContext,
) -> Result<ExtractionResult, ExtractError> {
    let client = build_client(ctx)?;
    let canonical_post_url = format!("https://www.instagram.com/p/{shortcode}/");
    let api_headers = build_ig_api_headers(&ctx.headers, &canonical_post_url, None, None, None);

    let Some(post) =
        fetch_single_post_media(&client, shortcode, &api_headers, &ctx.headers).await
    else {
        return Err(ExtractError::AuthRequired(format!(
            "Instagram 貼文 ({shortcode}) 需要登入憑證才能解析高畫質媒體。請在已登入 Instagram 的瀏覽器開啟頁面，點擊右下角「TDM-RS · Instagram」面板直接下載。"
        )));
    };

    build_post_extraction_result(page_url, &post, slide_index, &ctx.headers)
}

/// Interactive preview probe used when a user pastes an Instagram profile URL into Desktop UI:
/// fetches the first batch quickly (~1–2s) for `StreamPickerModal`, where the user can also launch
/// the full background multi-page Rust crawler with one click.
async fn extract_profile_for_picker(
    page_url: &Url,
    username: &str,
    ctx: &ExtractContext,
) -> Result<ExtractionResult, ExtractError> {
    let mut collected: Vec<IgResolvedFile> = Vec::new();
    let cancel = CancellationToken::new();

    let progress = crawl_instagram_profile(
        IgCrawlOptions {
            url: page_url.clone(),
            headers: ctx.headers.clone(),
            proxy: ctx.proxy.clone(),
            filter: IgMediaFilter::All,
            // Fetch up to 36 initial posts quickly for interactive modal preview;
            // full unlimited pagination runs asynchronously via `start_instagram_profile_crawl`.
            max_posts: Some(36),
        },
        cancel,
        |_prog, files| {
            collected.extend(files);
        },
    )
    .await?;

    let mut entries = Vec::with_capacity(collected.len());
    for (idx, file) in collected.into_iter().enumerate() {
        let mut target = file.url.clone();
        target.set_fragment(Some(&format!("tdm_fn={}", file.filename)));
        let kind_tag = if file.is_video { "影片" } else { "圖片" };
        entries.push(PlaylistEntry {
            index: idx,
            title: format!("[{kind_tag}] {}", file.filename),
            url: target,
            duration_secs: None,
        });
    }

    let total_label = match progress.total_posts {
        Some(tot) => format!("共 {tot} 則貼文 · 預覽前 {} 個媒體檔", entries.len()),
        None => format!("已讀取 {} 個媒體項目", entries.len()),
    };

    Ok(ExtractionResult::Playlist {
        title: format!("Instagram @{username}（{total_label}）"),
        webpage_url: page_url.clone(),
        entries,
    })
}

fn build_post_extraction_result(
    page_url: &Url,
    post: &IgPostMedia,
    slide_index: Option<usize>,
    ctx_headers: &HashMap<String, String>,
) -> Result<ExtractionResult, ExtractError> {
    let owner = post.username.as_deref().unwrap_or("instagram");
    let date_prefix = post
        .taken_at
        .map(format_unix_ymd)
        .unwrap_or_else(|| "00000000".to_string());

    let mut dl_headers = strip_internal_tdm_headers(ctx_headers);
    apply_instagram_headers(page_url, &mut dl_headers);

    if post.slides.len() > 1 && slide_index.is_none() {
        let mut entries = Vec::with_capacity(post.slides.len());
        for (idx, slide) in post.slides.iter().enumerate() {
            let filename = format!(
                "{owner}_{date_prefix}_{}_{:02}.{}",
                post.shortcode,
                idx + 1,
                slide.ext
            );
            let mut target = slide.url.clone();
            target.set_fragment(Some(&format!("tdm_fn={filename}")));
            let kind_tag = if slide.is_video { "影片" } else { "圖片" };
            entries.push(PlaylistEntry {
                index: idx,
                title: format!(
                    "[{kind_tag} {}/{}] {filename}",
                    idx + 1,
                    post.slides.len()
                ),
                url: target,
                duration_secs: None,
            });
        }
        return Ok(ExtractionResult::Playlist {
            title: format!(
                "Instagram @{owner} 多媒體貼文 {}（{} 項）",
                post.shortcode,
                entries.len()
            ),
            webpage_url: page_url.clone(),
            entries,
        });
    }

    let chosen_idx = slide_index
        .and_then(|one_based| one_based.checked_sub(1))
        .unwrap_or(0)
        .min(post.slides.len().saturating_sub(1));
    let slide = &post.slides[chosen_idx];

    let filename = if post.slides.len() > 1 {
        format!(
            "{owner}_{date_prefix}_{}_{:02}.{}",
            post.shortcode,
            chosen_idx + 1,
            slide.ext
        )
    } else {
        format!("{owner}_{date_prefix}_{}.{}", post.shortcode, slide.ext)
    };

    let resolution = slide.width.zip(slide.height);
    let label = match (slide.is_video, resolution) {
        (true, Some((w, h))) => format!("Instagram 影片 ({w}×{h} MP4)"),
        (true, None) => "Instagram 影片 (MP4)".to_string(),
        (false, Some((w, h))) => format!("Instagram 原圖 ({w}×{h} {})", slide.ext.to_uppercase()),
        (false, None) => format!("Instagram 原圖 ({})", slide.ext.to_uppercase()),
    };

    let stream = MediaStream {
        id: format!("ig-{}-{}", post.shortcode, chosen_idx + 1),
        label,
        url: slide.url.clone(),
        protocol: StreamProtocol::DirectHttp,
        media_type: if slide.is_video {
            MediaType::Muxed
        } else {
            MediaType::Unknown
        },
        container: slide.ext.clone(),
        resolution,
        fps: None,
        bitrate_bps: None,
        codecs: None,
        estimated_size: None,
        headers: dl_headers,
        source: MediaSource::Direct {
            url: slide.url.clone(),
            expected_size: None,
            accept_ranges: Some(true),
        },
    };

    let title = post
        .caption
        .as_deref()
        .map(|c| {
            let line = c.lines().next().unwrap_or("").trim();
            let short: String = line.chars().take(42).collect();
            if short.is_empty() {
                format!("Instagram @{owner} · {}", post.shortcode)
            } else {
                format!("@{owner}: {short}")
            }
        })
        .unwrap_or_else(|| format!("Instagram @{owner} · {}", post.shortcode));

    Ok(ExtractionResult::Single {
        title,
        webpage_url: page_url.clone(),
        thumbnail_url: post.thumbnail_url.clone(),
        duration_secs: None,
        suggested_filename: Some(filename),
        streams: vec![stream],
    })
}

fn parse_ig_media_node(node: &Value) -> Option<IgPostMedia> {
    if !node.is_object() {
        return None;
    }

    let shortcode = node["code"]
        .as_str()
        .or_else(|| node["shortcode"].as_str())?
        .trim()
        .to_string();
    if !is_valid_shortcode(&shortcode) {
        return None;
    }

    let has_media_fields = matches!(node["media_type"].as_u64(), Some(1 | 2 | 8))
        || node.get("image_versions2").is_some()
        || node.get("video_versions").is_some()
        || node.get("carousel_media").is_some()
        || node.get("display_url").is_some()
        || node.get("edge_sidecar_to_children").is_some();
    if !has_media_fields {
        return None;
    }

    let pk = node["pk"]
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| node["pk"].as_u64().map(|n| n.to_string()))
        .or_else(|| {
            node["id"]
                .as_str()
                .and_then(|s| s.split('_').next())
                .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
                .map(ToOwned::to_owned)
        });

    let username = node["user"]["username"]
        .as_str()
        .or_else(|| node["owner"]["username"].as_str())
        .map(ToOwned::to_owned);

    let coauthors = node["coauthor_producers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|u| u["username"].as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let taken_at = node["taken_at"]
        .as_u64()
        .or_else(|| node["taken_at_timestamp"].as_u64());

    let caption = node["caption"]["text"]
        .as_str()
        .or_else(|| {
            node["edge_media_to_caption"]["edges"]
                .as_array()
                .and_then(|e| e.first())
                .and_then(|first| first["node"]["text"].as_str())
        })
        .map(ToOwned::to_owned);

    let thumbnail_url = node["display_url"]
        .as_str()
        .or_else(|| {
            node["image_versions2"]["candidates"]
                .as_array()
                .and_then(|c| c.first())
                .and_then(|first| first["url"].as_str())
        })
        .and_then(|u| Url::parse(u).ok());

    let mut slides = Vec::new();
    let mut needs_video_hydration = false;

    if let Some(carousel) = node["carousel_media"].as_array()
        && !carousel.is_empty()
    {
        for child in carousel {
            if let Some(slide) = extract_single_slide_from_node(child) {
                slides.push(slide);
            }
        }
    } else if let Some(edges) = node["edge_sidecar_to_children"]["edges"].as_array()
        && !edges.is_empty()
    {
        for edge in edges {
            let child = &edge["node"];
            if child["is_video"].as_bool() == Some(true) && child["video_url"].as_str().is_none() {
                needs_video_hydration = true;
            }
            if let Some(slide) = extract_single_slide_from_node(child) {
                slides.push(slide);
            }
        }
    } else {
        let is_video_flag = node["media_type"].as_u64() == Some(2)
            || node["is_video"].as_bool() == Some(true)
            || node["__typename"]
                .as_str()
                .map(|t| t.contains("Video"))
                .unwrap_or(false);
        if is_video_flag
            && node["video_versions"].as_array().is_none()
            && node["video_url"].as_str().is_none()
        {
            needs_video_hydration = true;
        }
        if let Some(slide) = extract_single_slide_from_node(node) {
            slides.push(slide);
        }
    }

    if slides.is_empty() && !needs_video_hydration {
        return None;
    }

    Some(IgPostMedia {
        shortcode,
        pk,
        username,
        coauthors,
        taken_at,
        caption,
        thumbnail_url,
        slides,
        needs_video_hydration,
    })
}

fn extract_single_slide_from_node(node: &Value) -> Option<IgSlideMedia> {
    if let Some(videos) = node["video_versions"].as_array()
        && !videos.is_empty()
    {
        let best = videos.iter().max_by_key(|v| {
            let w = v["width"].as_u64().unwrap_or(0);
            let h = v["height"].as_u64().unwrap_or(0);
            w * h
        })?;
        let url = Url::parse(best["url"].as_str()?).ok()?;
        let width = best["width"].as_u64().map(|x| x as u32);
        let height = best["height"].as_u64().map(|x| x as u32);
        return Some(IgSlideMedia {
            url,
            is_video: true,
            width,
            height,
            ext: "mp4".to_string(),
        });
    }

    if let Some(vurl_str) = node["video_url"].as_str()
        && let Ok(url) = Url::parse(vurl_str)
    {
        let width = node["dimensions"]["width"].as_u64().map(|x| x as u32);
        let height = node["dimensions"]["height"].as_u64().map(|x| x as u32);
        return Some(IgSlideMedia {
            url,
            is_video: true,
            width,
            height,
            ext: "mp4".to_string(),
        });
    }

    if let Some(cands) = node["image_versions2"]["candidates"].as_array()
        && !cands.is_empty()
    {
        let best = cands.iter().max_by_key(|c| {
            let w = c["width"].as_u64().unwrap_or(0);
            let h = c["height"].as_u64().unwrap_or(0);
            w * h
        })?;
        let url = Url::parse(best["url"].as_str()?).ok()?;
        let width = best["width"].as_u64().map(|x| x as u32);
        let height = best["height"].as_u64().map(|x| x as u32);
        let ext = infer_ext_from_url(&url, false);
        return Some(IgSlideMedia {
            url,
            is_video: false,
            width,
            height,
            ext,
        });
    }

    if let Some(resources) = node["display_resources"].as_array()
        && !resources.is_empty()
    {
        let best = resources.iter().max_by_key(|r| {
            let w = r["config_width"].as_u64().unwrap_or(0);
            let h = r["config_height"].as_u64().unwrap_or(0);
            w * h
        })?;
        if let Some(src) = best["src"].as_str()
            && let Ok(url) = Url::parse(src)
        {
            let width = best["config_width"].as_u64().map(|x| x as u32);
            let height = best["config_height"].as_u64().map(|x| x as u32);
            let ext = infer_ext_from_url(&url, false);
            return Some(IgSlideMedia {
                url,
                is_video: false,
                width,
                height,
                ext,
            });
        }
    }

    if let Some(disp) = node["display_url"].as_str()
        && let Ok(url) = Url::parse(disp)
    {
        let width = node["dimensions"]["width"].as_u64().map(|x| x as u32);
        let height = node["dimensions"]["height"].as_u64().map(|x| x as u32);
        let ext = infer_ext_from_url(&url, false);
        return Some(IgSlideMedia {
            url,
            is_video: false,
            width,
            height,
            ext,
        });
    }

    None
}

fn parse_embed_html(shortcode: &str, html: &str) -> Option<IgPostMedia> {
    let ctx_re = Regex::new(r#""contextJSON"\s*:\s*("(?:\\.|[^"\\])*")"#).ok()?;
    if let Some(cap) = ctx_re.captures(html)
        && let Ok(unescaped) = serde_json::from_str::<String>(&cap[1])
        && let Ok(ctx_val) = serde_json::from_str::<Value>(&unescaped)
    {
        let media = &ctx_val["gql_data"]["shortcode_media"];
        let media_alt = &ctx_val["gql_data"]["xdt_shortcode_media"];
        let target = if media.is_object() { media } else { media_alt };
        if let Some(parsed) = parse_ig_media_node(target)
            && !parsed.needs_video_hydration
        {
            return Some(parsed);
        }
    }

    let img_re = Regex::new(r#"class="EmbeddedMediaImage"[^>]*src="([^"]+)""#).ok()?;
    if let Some(cap) = img_re.captures(html) {
        let decoded_src = cap[1].replace("&amp;", "&");
        if let Ok(url) = Url::parse(&decoded_src) {
            let ext = infer_ext_from_url(&url, false);
            return Some(IgPostMedia {
                shortcode: shortcode.to_string(),
                pk: None,
                username: None,
                coauthors: Vec::new(),
                taken_at: None,
                caption: None,
                thumbnail_url: Some(url.clone()),
                slides: vec![IgSlideMedia {
                    url,
                    is_video: false,
                    width: None,
                    height: None,
                    ext,
                }],
                needs_video_hydration: false,
            });
        }
    }

    None
}

fn parse_ssr_scripts_for_post(html: &str, shortcode: &str) -> Option<IgPostMedia> {
    let script_re =
        Regex::new(r#"(?is)<script[^>]*type="application/json"[^>]*>(.*?)</script>"#).ok()?;
    for cap in script_re.captures_iter(html) {
        let body = cap.get(1)?.as_str();
        if !body.contains(shortcode) {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(body)
            && let Some(found) = find_media_in_json(&val, shortcode)
        {
            return Some(found);
        }
    }
    None
}

fn find_media_in_json(val: &Value, expected_code: &str) -> Option<IgPostMedia> {
    match val {
        Value::Object(map) => {
            let code_match = map
                .get("code")
                .or_else(|| map.get("shortcode"))
                .and_then(Value::as_str)
                .map(|c| c == expected_code)
                .unwrap_or(false);
            if code_match
                && let Some(parsed) = parse_ig_media_node(val)
                && !parsed.slides.is_empty()
            {
                return Some(parsed);
            }
            for child in map.values() {
                if let Some(found) = find_media_in_json(child, expected_code) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(found) = find_media_in_json(item, expected_code) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_profile_and_post_routes_accurately() {
        let u_profile = Url::parse("https://www.instagram.com/natgeo/").unwrap();
        assert_eq!(
            parse_instagram_route(&u_profile),
            Some(InstagramRoute::Profile {
                username: "natgeo".to_string(),
                tab: InstagramProfileTab::Posts,
            })
        );

        let u_reels_tab = Url::parse("https://www.instagram.com/natgeo/reels/").unwrap();
        assert_eq!(
            parse_instagram_route(&u_reels_tab),
            Some(InstagramRoute::Profile {
                username: "natgeo".to_string(),
                tab: InstagramProfileTab::Reels,
            })
        );

        let u_post = Url::parse("https://www.instagram.com/p/C9xYz_123Ab/?img_index=2").unwrap();
        assert_eq!(
            parse_instagram_route(&u_post),
            Some(InstagramRoute::Post {
                shortcode: "C9xYz_123Ab".to_string(),
                slide_index: Some(2),
            })
        );

        let u_scoped_reel =
            Url::parse("https://www.instagram.com/natgeo/reel/C9xYz_123Ab/").unwrap();
        assert_eq!(
            parse_instagram_route(&u_scoped_reel),
            Some(InstagramRoute::Post {
                shortcode: "C9xYz_123Ab".to_string(),
                slide_index: None,
            })
        );

        for sys in [
            "https://www.instagram.com/explore/",
            "https://www.instagram.com/accounts/login/",
            "https://www.instagram.com/direct/inbox/",
            "https://www.instagram.com/stories/natgeo/12345/",
        ] {
            let parsed = Url::parse(sys).unwrap();
            assert_eq!(parse_instagram_route(&parsed), None, "should reject {sys}");
        }
    }

    #[test]
    fn converts_shortcode_to_numeric_media_id() {
        assert_eq!(shortcode_to_media_id("B"), Some(1));
        assert_eq!(shortcode_to_media_id("BA"), Some(64));
        let id = shortcode_to_media_id("Cq123456789").unwrap();
        assert!(id > 1_000_000_000_000_000_000);
    }

    #[test]
    fn extracts_dynamic_relay_doc_ids_and_pv_flags_from_minified_bundle() {
        let js = r#"
        __d("PolarisProfilePostsQuery_instagramRelayOperation",[],(function(a,b,c,d,e,f){e.exports="7111111111111111"}),null);
        __d("PolarisProfilePostsTabContentQuery_connection_instagramRelayOperation",[],(function(a,b,c,d,e,f){e.exports="9310670392322965"}),null);
        __d("PolarisProfileReelsTabContentQuery_connection$Parameters",[],(function(a,b,c,d,e,f){var g={id:"8555555555555555",metadata:{},name:"PolarisProfileReelsTabContentQuery_connection",providedVariables:{__relay_internal__pv__PolarisNewFeatureFlagrelayprovider:true}};e.exports=g}),null);
        "#;

        let mut ops = CachedRelayOps::default();
        extract_relay_ops_from_js_bundle(js, &mut ops);
        assert_eq!(ops.posts_doc_id.as_deref(), Some("9310670392322965"));
        assert_eq!(ops.reels_doc_id.as_deref(), Some("8555555555555555"));
        assert_eq!(
            ops.pv_flags
                .get("__relay_internal__pv__PolarisNewFeatureFlagrelayprovider"),
            Some(&Value::Bool(true))
        );
    }

    #[test]
    fn parses_ssr_html_bootstrap_tokens_cursor_and_self_healing_errors() {
        let html = r#"
        <html><head>
        <script src="https://static.cdninstagram.com/rsrc.php/v4/ab/r/bundle1.js"></script>
        <script type="application/json" data-sjs>{"define":[["LSD",[],{"token":"lsd_abc123"},323],["DTSGInitialData",[],{"token":"dtsg_xyz789"},258]]}</script>
        <script type="application/json" data-sjs>{
          "require":[["ScheduledServerJS","handle",null,[{
            "__bbox":{
              "variables":{"__relay_internal__pv__PolarisCustomFlag":true},
              "result":{"data":{
                "user":{"id":"25025320","username":"natgeo","edge_owner_to_timeline_media":{"count":248}},
                "xdt_api__v1__feed__user_timeline_graphql_connection":{
                  "edges":[{"node":{"code":"C9PageOne01","media_type":1,"taken_at":1733097600,"user":{"username":"natgeo"},"image_versions2":{"candidates":[{"url":"https://scontent.cdninstagram.com/v/t51.2885-15/p1.jpg","width":1080,"height":1080}]}}}],
                  "page_info":{"has_next_page":true,"end_cursor":"CURSOR_PAGE_2"}
                }
              }}
            }
          }]]]
        }</script>
        </head></html>
        "#;

        let boot = parse_ig_html_bootstrap(html, "natgeo");
        assert_eq!(boot.lsd.as_deref(), Some("lsd_abc123"));
        assert_eq!(boot.fb_dtsg.as_deref(), Some("dtsg_xyz789"));
        assert_eq!(boot.user_id.as_deref(), Some("25025320"));
        assert_eq!(boot.total_posts, Some(248));
        assert_eq!(boot.has_next_page, Some(true));
        assert_eq!(boot.end_cursor.as_deref(), Some("CURSOR_PAGE_2"));
        assert_eq!(boot.initial_posts.len(), 1);
        assert_eq!(boot.bundle_urls.len(), 1);
        assert_eq!(
            boot.pv_flags.get("__relay_internal__pv__PolarisCustomFlag"),
            Some(&Value::Bool(true))
        );

        let gql_err = json!({
            "errors": [{
                "message": "Variable \"$__relay_internal__pv__PolarisBrandNewVar\" of required type \"Boolean!\" was not provided."
            }]
        });
        assert_eq!(
            parse_missing_graphql_variable(&gql_err).as_deref(),
            Some("__relay_internal__pv__PolarisBrandNewVar")
        );
    }

    #[test]
    fn parses_carousel_post_with_mixed_photo_and_video_slides() {
        let sample = json!({
            "code": "C8MixAlbum1",
            "taken_at": 1733097600u64,
            "user": { "username": "creator.tw" },
            "caption": { "text": "Album demo post" },
            "carousel_media": [
                {
                    "media_type": 1,
                    "image_versions2": {
                        "candidates": [
                            { "url": "https://scontent.cdninstagram.com/v/t51.2885-15/low.jpg", "width": 640, "height": 640 },
                            { "url": "https://scontent.cdninstagram.com/v/t51.2885-15/orig.jpg", "width": 1440, "height": 1800 }
                        ]
                    }
                },
                {
                    "media_type": 2,
                    "video_versions": [
                        { "url": "https://scontent.cdninstagram.com/v/t50.2886-16/720p.mp4", "width": 720, "height": 1280 },
                        { "url": "https://scontent.cdninstagram.com/v/t50.2886-16/1080p.mp4", "width": 1080, "height": 1920 }
                    ]
                }
            ]
        });

        let parsed = parse_ig_media_node(&sample).expect("should parse carousel");
        assert_eq!(parsed.shortcode, "C8MixAlbum1");
        assert_eq!(parsed.username.as_deref(), Some("creator.tw"));
        assert_eq!(parsed.slides.len(), 2);
        assert!(!parsed.slides[0].is_video);
        assert_eq!(parsed.slides[0].width, Some(1440));
        assert!(parsed.slides[1].is_video);
        assert_eq!(parsed.slides[1].height, Some(1920));

        let page_url = Url::parse("https://www.instagram.com/p/C8MixAlbum1/").unwrap();
        let playlist =
            build_post_extraction_result(&page_url, &parsed, None, &HashMap::new()).unwrap();
        let ExtractionResult::Playlist { entries, .. } = playlist else {
            panic!("expected Playlist for multi-slide carousel");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(
            infer_instagram_filename(&entries[0].url).as_deref(),
            Some("creator.tw_20241202_C8MixAlbum1_01.jpg")
        );
        assert_eq!(
            infer_instagram_filename(&entries[1].url).as_deref(),
            Some("creator.tw_20241202_C8MixAlbum1_02.mp4")
        );
    }

    #[test]
    fn detects_cdn_and_applies_anti_403_headers() {
        let cdn = Url::parse("https://scontent-tpe1-1.cdninstagram.com/v/t51.2885-15/468123_n.jpg?stp=dst-jpg#tdm_fn=demo_01.jpg").unwrap();
        assert!(is_instagram_cdn_url(&cdn));
        assert_eq!(infer_instagram_filename(&cdn).as_deref(), Some("demo_01.jpg"));

        let mut h = HashMap::new();
        apply_instagram_headers(&cdn, &mut h);
        assert_eq!(
            h.get("Referer").map(String::as_str),
            Some("https://www.instagram.com/")
        );
        assert!(h.get("User-Agent").is_some());
    }
}
