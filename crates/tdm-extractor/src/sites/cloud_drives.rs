use std::collections::HashMap;

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use tdm_core::{
    ExtractContext, ExtractError, ExtractionResult, MediaSource, MediaStream, MediaType,
    SiteExtractor, StreamProtocol,
};
use url::Url;

use crate::http::{build_client, build_headers};

/// Known Chinese cloud drive providers supported via direct-link resolution,
/// anti-403 header injection, TDM-RS browser extension bridge, and Aria2 JSON-RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudDriveProvider {
    Baidu,
    Aliyun,
    Quark,
    Uc,
    Pan123,
    Tianyi,
    ChinaMobile,
    Xunlei,
    Guangya,
    Lanzou,
}

impl CloudDriveProvider {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Baidu => "百度網盤",
            Self::Aliyun => "阿里雲盤",
            Self::Quark => "夸克網盤",
            Self::Uc => "UC 網盤",
            Self::Pan123 => "123 雲盤",
            Self::Tianyi => "天翼雲盤",
            Self::ChinaMobile => "中國移動雲盤",
            Self::Xunlei => "迅雷雲盤",
            Self::Guangya => "光鴨雲盤",
            Self::Lanzou => "藍奏雲",
        }
    }
}

/// Strict DNS label-boundary suffix matcher (`host == domain || host.ends_with(".<domain>")`).
/// Prevents lookalike host spoofing such as `evilbaidu.com` (proven in `TdmFormal.Security`).
#[inline]
fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

/// Identifies a Chinese cloud drive provider from either a web page URL or CDN download URL.
pub fn detect_cloud_provider(url: &Url) -> Option<CloudDriveProvider> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host_matches_domain(&host, "baidupcs.com")
        || (host_matches_domain(&host, "baidu.com")
            && (host.starts_with("pan.")
                || host.starts_with("yun.")
                || host.contains(".pan.")
                || host.contains(".yun.")
                || host.contains(".pcs.")
                || host.starts_with("pcs.")))
    {
        return Some(CloudDriveProvider::Baidu);
    }
    if host_matches_domain(&host, "aliyundrive.com")
        || host_matches_domain(&host, "alipan.com")
        || host_matches_domain(&host, "aliyundrive.net")
        || host_matches_domain(&host, "alicloudccp.com")
        || host_matches_domain(&host, "aliyundrive.cloud")
    {
        return Some(CloudDriveProvider::Aliyun);
    }
    if host_matches_domain(&host, "quark.cn") {
        return Some(CloudDriveProvider::Quark);
    }
    if host_matches_domain(&host, "drive.uc.cn")
        || host_matches_domain(&host, "pc-api.uc.cn")
        || (host_matches_domain(&host, "uc.cn") && host.contains("ucpan"))
    {
        return Some(CloudDriveProvider::Uc);
    }
    if host_matches_domain(&host, "123pan.com")
        || host_matches_domain(&host, "123pan.cn")
        || host_matches_domain(&host, "123684.com")
        || host_matches_domain(&host, "123865.com")
        || host_matches_domain(&host, "123952.com")
        || host_matches_domain(&host, "123912.com")
        || host_matches_domain(&host, "cjjd19.com")
    {
        return Some(CloudDriveProvider::Pan123);
    }
    if host_matches_domain(&host, "cloud.189.cn")
        || host_matches_domain(&host, "ctyunxs.cn")
        || host_matches_domain(&host, "189.cn")
    {
        return Some(CloudDriveProvider::Tianyi);
    }
    if host_matches_domain(&host, "yun.139.com")
        || host_matches_domain(&host, "caiyun.139.com")
        || host_matches_domain(&host, "cmecloud.cn")
    {
        return Some(CloudDriveProvider::ChinaMobile);
    }
    if host_matches_domain(&host, "pan.xunlei.com")
        || host_matches_domain(&host, "vip-lixian.xunlei.com")
    {
        return Some(CloudDriveProvider::Xunlei);
    }
    if host_matches_domain(&host, "guangyapan.com")
        || host_matches_domain(&host, "guangyacdn.com")
    {
        return Some(CloudDriveProvider::Guangya);
    }
    if host_matches_domain(&host, "woozooo.com")
        || host
            .rsplit('.')
            .nth(1)
            .is_some_and(|sld| sld.starts_with("lanzou"))
            && host.ends_with(".com")
    {
        return Some(CloudDriveProvider::Lanzou);
    }
    None
}

fn has_header_ci(headers: &HashMap<String, String>, key: &str) -> bool {
    headers.keys().any(|k| k.eq_ignore_ascii_case(key))
}

fn insert_default_header(headers: &mut HashMap<String, String>, key: &str, val: &str) {
    if !has_header_ci(headers, key) {
        headers.insert(key.to_string(), val.to_string());
    }
}

/// Injects provider-specific anti-403 `User-Agent` and `Referer` headers for Chinese cloud drive CDNs
/// when the caller did not already supply provider-specific values.
pub fn apply_cloud_drive_headers(url: &Url, headers: &mut HashMap<String, String>) {
    let Some(provider) = detect_cloud_provider(url) else {
        return;
    };

    match provider {
        CloudDriveProvider::Baidu => {
            // Baidu PCS rejects >50MB direct links with HTTP 403 unless UA is "pan.baidu.com" / "netdisk;..."
            let replace_ua = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
                .map(|(_, v)| {
                    let lower = v.to_ascii_lowercase();
                    !lower.contains("pan.baidu.com") && !lower.contains("netdisk")
                })
                .unwrap_or(true);
            if replace_ua {
                headers.retain(|k, _| !k.eq_ignore_ascii_case("user-agent"));
                headers.insert("User-Agent".to_string(), "pan.baidu.com".to_string());
            }
            insert_default_header(headers, "Referer", "https://pan.baidu.com/");
        }
        CloudDriveProvider::Aliyun => {
            insert_default_header(headers, "Referer", "https://www.alipan.com/");
        }
        CloudDriveProvider::Quark => {
            insert_default_header(
                headers,
                "User-Agent",
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 QuarkPC/6.9.7.761 QuarkCloudDrivePC/6.9.7.761 quark-cloud-drive/2.5.40",
            );
            insert_default_header(headers, "Referer", "https://pan.quark.cn/");
        }
        CloudDriveProvider::Uc => {
            insert_default_header(
                headers,
                "User-Agent",
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) uc-cloud-drive/1.8.8 Chrome/100.0.4896.160 Electron/18.3.5.16-b62cf9c50d Safari/537.36 Channel/ucpan_other_ch",
            );
            insert_default_header(headers, "Referer", "https://drive.uc.cn/");
        }
        CloudDriveProvider::Pan123 => {
            insert_default_header(
                headers,
                "User-Agent",
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) 123pan/3.2.3 Chrome/108.0.5359.215 Electron/22.3.27 Safari/537.36 WebView/1.0",
            );
            insert_default_header(headers, "Referer", "https://www.123pan.com/");
        }
        CloudDriveProvider::Tianyi => {
            insert_default_header(headers, "Referer", "https://cloud.189.cn/");
        }
        CloudDriveProvider::ChinaMobile => {
            insert_default_header(headers, "Referer", "https://yun.139.com/");
        }
        CloudDriveProvider::Xunlei => {
            insert_default_header(headers, "Referer", "https://pan.xunlei.com/");
        }
        CloudDriveProvider::Guangya => {
            insert_default_header(headers, "Referer", "https://www.guangyapan.com/");
        }
        CloudDriveProvider::Lanzou => {
            insert_default_header(headers, "Referer", "https://pan.lanzouo.com/");
            insert_default_header(headers, "Accept-Language", "zh-CN,zh;q=0.9");
        }
    }
}

/// Attempts to infer a clean filename from cloud CDN query parameters (`fin`, `filename`, `response-content-disposition`) or URL path.
pub fn infer_cloud_filename(url: &Url) -> Option<String> {
    for (k, v) in url.query_pairs() {
        let kl = k.to_ascii_lowercase();
        if matches!(kl.as_str(), "fin" | "filename" | "fn" | "name") && !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
        if kl == "response-content-disposition"
            && let Some(pos) = v.to_ascii_lowercase().find("filename=")
        {
            let tail = &v[pos + 9..];
            let end = tail.find(';').unwrap_or(tail.len());
            let clean = tail[..end].trim().trim_matches('"').trim_matches('\'');
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }

    url.path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|seg| seg.contains('.') && seg.len() <= 200)
        .map(ToOwned::to_owned)
}

fn is_direct_cdn_url(url: &Url, provider: CloudDriveProvider) -> bool {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = url.path().to_ascii_lowercase();
    match provider {
        CloudDriveProvider::Baidu => {
            host.ends_with("baidupcs.com") || path.contains("/file/") || path.contains("dlink")
        }
        CloudDriveProvider::Aliyun => {
            host.ends_with("aliyundrive.net")
                || host.ends_with("alicloudccp.com")
                || host.ends_with("aliyundrive.cloud")
                || path.contains("/download")
        }
        CloudDriveProvider::Quark => host.contains("dl-") || path.contains("/download"),
        CloudDriveProvider::Uc => host.contains("dl-") || path.contains("/download"),
        CloudDriveProvider::Pan123 => {
            host.ends_with("cjjd19.com") || path.contains("/download") || path.contains("/v2/")
        }
        CloudDriveProvider::Tianyi => {
            host.ends_with("ctyunxs.cn") || path.contains("/download")
        }
        CloudDriveProvider::ChinaMobile => {
            host.ends_with("cmecloud.cn") || path.contains("/download")
        }
        CloudDriveProvider::Xunlei => host.ends_with("vip-lixian.xunlei.com"),
        CloudDriveProvider::Guangya => host.ends_with("guangyacdn.com"),
        CloudDriveProvider::Lanzou => host.ends_with("woozooo.com") || path.contains("/file/"),
    }
}

/// Parses a 123pan share URL (`https://www.123pan.com/s/<shareKey>` with optional `?pwd=` or `#pwd=`).
pub fn parse_123pan_share(url: &Url) -> Option<(String, String)> {
    let segs: Vec<&str> = url.path_segments()?.collect();
    if segs.len() >= 2 && segs[0].eq_ignore_ascii_case("s") && !segs[1].is_empty() {
        let key = segs[1]
            .trim_end_matches(".html")
            .trim()
            .to_string();
        let mut pwd = String::new();
        for (k, v) in url.query_pairs() {
            if matches!(k.to_ascii_lowercase().as_str(), "pwd" | "code" | "pass") {
                pwd = v.into_owned();
            }
        }
        if pwd.is_empty()
            && let Some(frag) = url.fragment()
        {
            if let Some(rest) = frag.strip_prefix("pwd=") {
                pwd = rest.to_string();
            } else if frag.len() <= 8 && frag.chars().all(|c| c.is_ascii_alphanumeric()) {
                pwd = frag.to_string();
            }
        }
        return Some((key, pwd));
    }
    None
}

pub struct CloudDriveExtractor;

#[async_trait]
impl SiteExtractor for CloudDriveExtractor {
    fn name(&self) -> &'static str {
        "cloud-drives"
    }

    fn priority(&self) -> i32 {
        80
    }

    fn can_handle(&self, url: &Url) -> bool {
        detect_cloud_provider(url).is_some()
    }

    async fn extract(
        &self,
        url: &Url,
        ctx: &ExtractContext,
    ) -> Result<ExtractionResult, ExtractError> {
        let Some(provider) = detect_cloud_provider(url) else {
            return Err(ExtractError::UnsupportedUrl(url.to_string()));
        };

        // 1. Direct CDN download link -> apply anti-403 headers and return immediately!
        if is_direct_cdn_url(url, provider) {
            return extract_direct_cloud_cdn(url, provider, ctx).await;
        }

        // 2. Public share link extractors in pure Rust:
        if provider == CloudDriveProvider::Pan123
            && let Some((share_key, share_pwd)) = parse_123pan_share(url)
        {
            return extract_123pan_share(url, &share_key, &share_pwd, ctx).await;
        }

        if provider == CloudDriveProvider::Lanzou {
            return extract_lanzou_share(url, ctx).await;
        }

        // 3. Login-gated web app page (Baidu, Aliyun, Quark, UC, Tianyi, China Mobile, Xunlei, Guangya):
        // Guide the user to send directly from their logged-in browser via TDM-RS built-in extension.
        Err(ExtractError::AuthRequired(format!(
            "{}網頁連結需使用已登入瀏覽器憑證解析。請在已登入的瀏覽器分頁點擊右下角「TDM-RS 直鏈」面板（透過內建擴充套件）一鍵推送，即可自動帶入 Cookie 與防 403 標頭進行 64 執行緒高速下載。",
            provider.display_name()
        )))
    }
}

async fn extract_direct_cloud_cdn(
    url: &Url,
    provider: CloudDriveProvider,
    ctx: &ExtractContext,
) -> Result<ExtractionResult, ExtractError> {
    let mut headers = ctx.headers.clone();
    apply_cloud_drive_headers(url, &mut headers);

    let client = build_client(ctx)?;
    let mut expected_size: Option<u64> = None;
    let mut accept_ranges: Option<bool> = None;
    let mut final_url = url.clone();
    let mut header_filename: Option<String> = None;

    if let Ok(resp) = client
        .get(url.clone())
        .headers(build_headers(&headers))
        .header("Range", "bytes=0-0")
        .send()
        .await
        && (resp.status().is_success() || resp.status() == reqwest::StatusCode::PARTIAL_CONTENT)
    {
        final_url = resp.url().clone();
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
        if let Some(cd) = resp.headers().get(reqwest::header::CONTENT_DISPOSITION)
            && let Ok(s) = cd.to_str()
            && let Some(pos) = s.to_ascii_lowercase().find("filename=")
        {
            let tail = &s[pos + 9..];
            let end = tail.find(';').unwrap_or(tail.len());
            let clean = tail[..end].trim().trim_matches('"').trim_matches('\'');
            if !clean.is_empty() {
                header_filename = Some(clean.to_string());
            }
        }
    }

    let filename = header_filename
        .or_else(|| ctx.page_title.clone())
        .or_else(|| infer_cloud_filename(&final_url))
        .or_else(|| infer_cloud_filename(url))
        .unwrap_or_else(|| format!("{}_download.bin", provider.display_name()));

    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| e.len() <= 8)
        .unwrap_or_else(|| "bin".to_string());

    let stream = MediaStream {
        id: format!("cloud-{}", provider.display_name()),
        label: format!("{} 直鏈（已套用防 403 標頭）", provider.display_name()),
        url: final_url.clone(),
        protocol: StreamProtocol::DirectHttp,
        media_type: MediaType::Unknown,
        container: ext,
        resolution: None,
        fps: None,
        bitrate_bps: None,
        codecs: None,
        estimated_size: expected_size,
        headers,
        source: MediaSource::Direct {
            url: final_url,
            expected_size,
            accept_ranges,
        },
    };

    Ok(ExtractionResult::Single {
        title: filename.clone(),
        webpage_url: url.clone(),
        thumbnail_url: None,
        duration_secs: None,
        suggested_filename: Some(filename),
        streams: vec![stream],
    })
}

async fn extract_123pan_share(
    url: &Url,
    share_key: &str,
    share_pwd: &str,
    ctx: &ExtractContext,
) -> Result<ExtractionResult, ExtractError> {
    let mut headers = ctx.headers.clone();
    apply_cloud_drive_headers(url, &mut headers);
    headers.insert("Platform".to_string(), "web".to_string());
    headers.insert("App-Version".to_string(), "3".to_string());

    let client = build_client(ctx)?;
    let mut list_url = Url::parse("https://www.123pan.com/b/api/share/get")
        .map_err(|e| ExtractError::Parse(e.to_string()))?;
    list_url
        .query_pairs_mut()
        .append_pair("limit", "100")
        .append_pair("next", "1")
        .append_pair("orderBy", "file_name")
        .append_pair("orderDirection", "asc")
        .append_pair("shareKey", share_key)
        .append_pair("SharePwd", share_pwd)
        .append_pair("ParentFileId", "0");
    let list_resp: Value = client
        .get(list_url)
        .headers(build_headers(&headers))
        .send()
        .await
        .map_err(|e| ExtractError::Network(e.to_string()))?
        .json()
        .await
        .map_err(|e| ExtractError::Parse(format!("123雲盤回應解析失敗：{e}")))?;

    let code = list_resp["code"].as_i64().unwrap_or(-1);
    if code != 0 {
        let msg = list_resp["message"].as_str().unwrap_or("需要提取碼或分享已失效");
        return Err(ExtractError::AuthRequired(format!(
            "123 雲盤分享解析失敗 ({code}): {msg}（若需提取碼請在網址後方加上 ?pwd=提取碼，或於登入瀏覽器點擊右下角「TDM-RS 直鏈」面板推送）"
        )));
    }

    let items = list_resp["data"]["InfoList"]
        .as_array()
        .ok_or_else(|| ExtractError::NoStreamsFound)?;

    let mut streams = Vec::new();
    let mut first_name: Option<String> = None;

    for item in items.iter().filter(|i| i["Type"].as_i64() == Some(0)).take(12) {
        let file_id = item["FileId"].as_i64().unwrap_or(0);
        let file_name = item["FileName"].as_str().unwrap_or("123pan_file").to_string();
        let size = item["Size"].as_u64();
        let s3_key = item["S3KeyFlag"].as_str().unwrap_or("");
        let etag = item["Etag"].as_str().unwrap_or("");

        let dl_body = serde_json::json!({
            "ShareKey": share_key,
            "FileID": file_id,
            "S3keyFlag": s3_key,
            "Size": size.unwrap_or(0),
            "Etag": etag,
        });

        let dl_resp: Value = match client
            .post("https://www.123pan.com/b/api/share/download/info")
            .headers(build_headers(&headers))
            .json(&dl_body)
            .send()
            .await
        {
            Ok(r) => match r.json().await {
                Ok(v) => v,
                Err(_) => continue,
            },
            Err(_) => continue,
        };

        let Some(dl_url_str) = dl_resp["data"]["DownloadURL"].as_str() else {
            continue;
        };
        let Ok(dl_url) = Url::parse(dl_url_str) else {
            continue;
        };

        if first_name.is_none() {
            first_name = Some(file_name.clone());
        }
        let ext = file_name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .filter(|e| e.len() <= 8)
            .unwrap_or_else(|| "bin".to_string());

        let mut dl_headers = headers.clone();
        apply_cloud_drive_headers(&dl_url, &mut dl_headers);

        streams.push(MediaStream {
            id: format!("123pan-{file_id}"),
            label: file_name.clone(),
            url: dl_url.clone(),
            protocol: StreamProtocol::DirectHttp,
            media_type: MediaType::Unknown,
            container: ext,
            resolution: None,
            fps: None,
            bitrate_bps: None,
            codecs: None,
            estimated_size: size,
            headers: dl_headers,
            source: MediaSource::Direct {
                url: dl_url,
                expected_size: size,
                accept_ranges: Some(true),
            },
        });
    }

    if streams.is_empty() {
        return Err(ExtractError::AuthRequired(
            "123 雲盤此分享未能直接取得直鏈（可能為資料夾或需要登入驗證），請於瀏覽器點擊右下角「TDM-RS 直鏈」面板推送。".to_string(),
        ));
    }

    if streams.len() > 1 {
        let entries = streams
            .into_iter()
            .enumerate()
            .map(|(idx, s)| tdm_core::PlaylistEntry {
                index: idx,
                title: s.label,
                url: s.url,
                duration_secs: None,
            })
            .collect();
        return Ok(ExtractionResult::Playlist {
            title: format!("123 雲盤分享 ({share_key})"),
            webpage_url: url.clone(),
            entries,
        });
    }

    let title = first_name.unwrap_or_else(|| format!("123pan_{share_key}"));
    Ok(ExtractionResult::Single {
        title: title.clone(),
        webpage_url: url.clone(),
        thumbnail_url: None,
        duration_secs: None,
        suggested_filename: Some(title),
        streams,
    })
}

async fn extract_lanzou_share(
    url: &Url,
    ctx: &ExtractContext,
) -> Result<ExtractionResult, ExtractError> {
    let mut headers = ctx.headers.clone();
    apply_cloud_drive_headers(url, &mut headers);

    let client = build_client(ctx)?;
    let page_html = client
        .get(url.clone())
        .headers(build_headers(&headers))
        .send()
        .await
        .map_err(|e| ExtractError::Network(e.to_string()))?
        .text()
        .await
        .map_err(|e| ExtractError::Network(e.to_string()))?;

    let title_re = Regex::new(r"(?is)<title>(.*?)</title>").unwrap();
    let title = title_re
        .captures(&page_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().replace(" - 蓝奏云", "").trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "lanzou_file".to_string());

    // Resolve inner iframe (/fn?...) if present
    let iframe_re = Regex::new(r#"<iframe[^>]+src="(/fn\?[^"]+)""#).unwrap();
    let (ajax_html, referer_url) = if let Some(cap) = iframe_re.captures(&page_html) {
        let fn_url = url
            .join(&cap[1])
            .map_err(|e| ExtractError::Parse(e.to_string()))?;
        let mut h2 = headers.clone();
        h2.insert("Referer".to_string(), url.to_string());
        let inner = client
            .get(fn_url.clone())
            .headers(build_headers(&h2))
            .send()
            .await
            .map_err(|e| ExtractError::Network(e.to_string()))?
            .text()
            .await
            .map_err(|e| ExtractError::Network(e.to_string()))?;
        (inner, fn_url)
    } else {
        (page_html, url.clone())
    };

    let sign_re = Regex::new(r#"'sign'\s*:\s*'([^']+)'|"sign"\s*:\s*"([^"]+)""#).unwrap();
    let ajax_re = Regex::new(r#"url\s*:\s*'(/ajaxm\.php[^']*)'"#).unwrap();

    let sign = sign_re
        .captures(&ajax_html)
        .and_then(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| {
            ExtractError::AuthRequired(
                "藍奏雲頁面需要密碼或驗證，請於網址加上密碼或在瀏覽器開啟後透過擴充套件推送。"
                    .to_string(),
            )
        })?;

    let ajax_path = ajax_re
        .captures(&ajax_html)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| "/ajaxm.php".to_string());
    let ajax_url = referer_url
        .join(&ajax_path)
        .map_err(|e| ExtractError::Parse(e.to_string()))?;

    let mut post_headers = headers.clone();
    post_headers.insert("Referer".to_string(), referer_url.to_string());
    post_headers.insert("X-Requested-With".to_string(), "XMLHttpRequest".to_string());

    let form_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("action", "downprocess")
        .append_pair("signs", "")
        .append_pair("sign", sign.as_str())
        .finish();
    post_headers.insert(
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    );
    let resp_json: Value = client
        .post(ajax_url)
        .headers(build_headers(&post_headers))
        .body(form_body)
        .send()
        .await
        .map_err(|e| ExtractError::Network(e.to_string()))?
        .json()
        .await
        .map_err(|e| ExtractError::Parse(format!("藍奏雲 API 回應解析失敗：{e}")))?;

    let dom = resp_json["dom"].as_str().unwrap_or("").trim_end_matches('/');
    let file_part = resp_json["url"].as_str().unwrap_or("").trim_start_matches('/');
    if dom.is_empty() || file_part.is_empty() {
        return Err(ExtractError::NoStreamsFound);
    }
    let dl_url = Url::parse(&format!("{dom}/file/{file_part}"))
        .map_err(|e| ExtractError::Parse(e.to_string()))?;
    if !matches!(dl_url.scheme(), "http" | "https") {
        return Err(ExtractError::Parse("invalid Lanzou redirect scheme".to_string()));
    }

    let ext = title
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| e.len() <= 8)
        .unwrap_or_else(|| "zip".to_string());

    let stream = MediaStream {
        id: "lanzou-direct".to_string(),
        label: "藍奏雲直鏈".to_string(),
        url: dl_url.clone(),
        protocol: StreamProtocol::DirectHttp,
        media_type: MediaType::Unknown,
        container: ext,
        resolution: None,
        fps: None,
        bitrate_bps: None,
        codecs: None,
        estimated_size: None,
        headers,
        source: MediaSource::Direct {
            url: dl_url,
            expected_size: None,
            accept_ranges: Some(true),
        },
    };

    Ok(ExtractionResult::Single {
        title: title.clone(),
        webpage_url: url.clone(),
        thumbnail_url: None,
        duration_secs: None,
        suggested_filename: Some(title),
        streams: vec![stream],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_major_chinese_cloud_drives() {
        let cases = [
            ("https://d.pcs.baidu.com/file/abc", CloudDriveProvider::Baidu),
            ("https://pan.baidu.com/s/1abc", CloudDriveProvider::Baidu),
            ("https://www.alipan.com/s/abc", CloudDriveProvider::Aliyun),
            ("https://bj29.cn-beijing.data.alicloudccp.com/file", CloudDriveProvider::Aliyun),
            ("https://pan.quark.cn/s/abc", CloudDriveProvider::Quark),
            ("https://drive.uc.cn/s/abc", CloudDriveProvider::Uc),
            ("https://www.123pan.com/s/abCd-1234", CloudDriveProvider::Pan123),
            ("https://cloud.189.cn/web/share?code=abc", CloudDriveProvider::Tianyi),
            ("https://yun.139.com/shareweb/#/w/i/abc", CloudDriveProvider::ChinaMobile),
            ("https://pan.xunlei.com/s/abc", CloudDriveProvider::Xunlei),
            ("https://www.guangyapan.com/s/abc", CloudDriveProvider::Guangya),
            ("https://wwi.lanzoup.com/i1234abcd", CloudDriveProvider::Lanzou),
        ];
        for (raw, expected) in cases {
            let u = Url::parse(raw).unwrap();
            assert_eq!(detect_cloud_provider(&u), Some(expected), "failed for {raw}");
        }
    }

    #[test]
    fn injects_anti_403_headers_for_baidu_aliyun_and_quark() {
        let baidu = Url::parse("https://d.pcs.baidu.com/file/xyz?fin=demo.zip").unwrap();
        let mut h = HashMap::new();
        h.insert("User-Agent".to_string(), "Mozilla/5.0".to_string());
        apply_cloud_drive_headers(&baidu, &mut h);
        assert_eq!(h.get("User-Agent").map(String::as_str), Some("pan.baidu.com"));
        assert_eq!(infer_cloud_filename(&baidu).as_deref(), Some("demo.zip"));

        let ali = Url::parse("https://bj29.cn-beijing.data.alicloudccp.com/x").unwrap();
        let mut h_ali = HashMap::new();
        apply_cloud_drive_headers(&ali, &mut h_ali);
        assert_eq!(
            h_ali.get("Referer").map(String::as_str),
            Some("https://www.alipan.com/")
        );

        let quark = Url::parse("https://dl-pc.quark.cn/download/x").unwrap();
        let mut h_q = HashMap::new();
        apply_cloud_drive_headers(&quark, &mut h_q);
        assert!(h_q.get("User-Agent").unwrap().contains("QuarkPC"));
    }

    #[test]
    fn rejects_lookalike_cloud_drive_domains() {
        for evil in [
            "https://evilbaidu.com/pan.file",
            "https://myalipan.com/s/abc",
            "https://fakequark.cn/s/abc",
            "https://not123pan.com/s/abc",
            "https://notwoozooo.com/file/1",
        ] {
            let u = Url::parse(evil).unwrap();
            assert_eq!(detect_cloud_provider(&u), None, "false positive on {evil}");
        }
    }

    #[test]
    fn parses_123pan_share_key_and_password() {
        let u = Url::parse("https://www.123684.com/s/AbCd-1234?pwd=9x8y").unwrap();
        assert_eq!(
            parse_123pan_share(&u),
            Some(("AbCd-1234".to_string(), "9x8y".to_string()))
        );
    }
}
