use std::collections::HashMap;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Proxy};
use tdm_core::{ExtractContext, ExtractError};

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

pub fn build_client(ctx: &ExtractContext) -> Result<Client, ExtractError> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(10));

    if let Some(proxy_url) = &ctx.proxy
        && !proxy_url.trim().is_empty()
    {
        let p = Proxy::all(proxy_url.trim())
            .map_err(|e| ExtractError::Network(format!("invalid proxy URL: {e}")))?;
        builder = builder.proxy(p);
    }

    builder
        .build()
        .map_err(|e| ExtractError::Network(format!("failed to build HTTP client: {e}")))
}

pub fn build_headers(headers: &HashMap<String, String>) -> HeaderMap {
    let mut map = HeaderMap::new();
    let mut has_ua = false;

    for (k, v) in headers {
        let lower = k.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "host" | "content-length" | "connection") {
            continue;
        }
        if lower == "user-agent" {
            has_ua = true;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(v.trim()),
        ) {
            map.insert(name, val);
        }
    }

    if !has_ua {
        map.insert(
            reqwest::header::USER_AGENT,
            HeaderValue::from_static(DEFAULT_USER_AGENT),
        );
    }
    map
}
