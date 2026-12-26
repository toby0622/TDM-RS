use std::collections::HashMap;

use m3u8_rs::{AlternativeMediaType, KeyMethod, MediaPlaylist, Playlist};
use reqwest::Client;
use tdm_core::{
    AesKeyInfo, AesMethod, ByteRange, ExtractError, ExtractionResult, MediaSource, MediaStream,
    MediaType, SegmentSpec, StreamProtocol,
};
use url::Url;

use crate::http::build_headers;

pub async fn parse_hls_url(
    client: &Client,
    url: &Url,
    headers: &HashMap<String, String>,
    page_title: Option<&str>,
) -> Result<ExtractionResult, ExtractError> {
    let hdrs = build_headers(headers);
    let resp = client
        .get(url.clone())
        .headers(hdrs.clone())
        .send()
        .await
        .map_err(|e| ExtractError::Network(format!("fetch m3u8: {e}")))?;

    if !resp.status().is_success() {
        return Err(ExtractError::HttpStatus {
            status: resp.status().as_u16(),
            message: format!("m3u8 returned {}", resp.status()),
        });
    }

    let final_url = resp.url().clone();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ExtractError::Network(format!("read m3u8 body: {e}")))?;

    parse_hls_bytes(client, &final_url, &bytes, headers, page_title).await
}

pub async fn parse_hls_bytes(
    client: &Client,
    base_url: &Url,
    bytes: &[u8],
    headers: &HashMap<String, String>,
    page_title: Option<&str>,
) -> Result<ExtractionResult, ExtractError> {
    let (_, playlist) = m3u8_rs::parse_playlist(bytes)
        .map_err(|e| ExtractError::Parse(format!("invalid m3u8 playlist: {e}")))?;

    let mut streams = Vec::new();
    match playlist {
        Playlist::MasterPlaylist(master) => {
            let mut last_err: Option<ExtractError> = None;
            // 1. Collect alternative audio tracks declared by #EXT-X-MEDIA:TYPE=AUDIO.
            for (idx, alt) in master.alternatives.iter().enumerate() {
                if alt.media_type == AlternativeMediaType::Audio
                    && let Some(uri) = &alt.uri
                    && let Ok(audio_url) = base_url.join(uri)
                {
                    let media_pl = match fetch_media_playlist(client, &audio_url, headers).await {
                        Ok(pl) => pl,
                        Err(e) => {
                            tracing::debug!("HLS alt audio {audio_url} skipped: {e}");
                            last_err = Some(e);
                            continue;
                        }
                    };
                    let source = match build_media_source(&audio_url, &media_pl) {
                        Ok(s) => s,
                        Err(e) => {
                            last_err = Some(e);
                            continue;
                        }
                    };
                    streams.push(MediaStream {
                        id: format!("hls-audio-{idx}"),
                        label: format!("Audio · {} ({})", alt.name, alt.group_id),
                        url: audio_url,
                        protocol: StreamProtocol::HlsM3u8,
                        media_type: MediaType::AudioOnly,
                        container: infer_container(&media_pl),
                        resolution: None,
                        fps: None,
                        bitrate_bps: None,
                        codecs: None,
                        estimated_size: None,
                        headers: headers.clone(),
                        source,
                    });
                }
            }

            // 2. Collect video/muxed variants (skip I-frame trick-play streams).
            let has_alt_audio = streams.iter().any(|s| s.media_type == MediaType::AudioOnly);
            for (idx, v) in master.variants.iter().enumerate() {
                if v.is_i_frame {
                    continue;
                }
                let variant_url = match base_url.join(&v.uri) {
                    Ok(u) => u,
                    Err(e) => {
                        last_err = Some(ExtractError::Parse(format!("bad variant URI: {e}")));
                        continue;
                    }
                };
                let media_pl = match fetch_media_playlist(client, &variant_url, headers).await {
                    Ok(pl) => pl,
                    Err(e) => {
                        tracing::debug!("HLS variant {variant_url} skipped: {e}");
                        last_err = Some(e);
                        continue;
                    }
                };
                let source = match build_media_source(&variant_url, &media_pl) {
                    Ok(s) => s,
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                };
                let res = v
                    .resolution
                    .map(|r| (r.width as u32, r.height as u32));
                let media_type = if v.audio.is_some() && has_alt_audio {
                    MediaType::VideoOnly
                } else {
                    MediaType::Muxed
                };

                let res_label = res
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_else(|| format!("{}kbps", v.bandwidth / 1000));

                streams.push(MediaStream {
                    id: format!("hls-variant-{idx}"),
                    label: format!("HLS · {res_label} ({} kbps)", v.bandwidth / 1000),
                    url: variant_url,
                    protocol: StreamProtocol::HlsM3u8,
                    media_type,
                    container: infer_container(&media_pl),
                    resolution: res,
                    fps: v.frame_rate.map(|f| f as f32),
                    bitrate_bps: Some(v.bandwidth),
                    codecs: v.codecs.clone(),
                    estimated_size: None,
                    headers: headers.clone(),
                    source,
                });
            }
            if streams.is_empty()
                && let Some(err) = last_err
            {
                return Err(err);
            }
        }
        Playlist::MediaPlaylist(media_pl) => {
            let source = build_media_source(base_url, &media_pl)?;
            streams.push(MediaStream {
                id: "hls-media-0".to_string(),
                label: format!("HLS Stream ({} segments)", media_pl.segments.len()),
                url: base_url.clone(),
                protocol: StreamProtocol::HlsM3u8,
                media_type: MediaType::Muxed,
                container: infer_container(&media_pl),
                resolution: None,
                fps: None,
                bitrate_bps: None,
                codecs: None,
                estimated_size: None,
                headers: headers.clone(),
                source,
            });
        }
    }

    if streams.is_empty() {
        return Err(ExtractError::NoStreamsFound);
    }

    // Sort highest resolution/bitrate first within same media type (u64 prevents u32 w*h overflow).
    streams.sort_by(|a, b| {
        b.resolution
            .map(|(w, h)| (w as u64) * (h as u64))
            .unwrap_or(0)
            .cmp(&a.resolution.map(|(w, h)| (w as u64) * (h as u64)).unwrap_or(0))
            .then_with(|| b.bitrate_bps.unwrap_or(0).cmp(&a.bitrate_bps.unwrap_or(0)))
    });

    let title = page_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| infer_title_from_url(base_url));

    Ok(ExtractionResult::Single {
        title: title.clone(),
        webpage_url: base_url.clone(),
        thumbnail_url: None,
        duration_secs: None,
        suggested_filename: Some(format!("{title}.mp4")),
        streams,
    })
}

async fn fetch_media_playlist(
    client: &Client,
    url: &Url,
    headers: &HashMap<String, String>,
) -> Result<MediaPlaylist, ExtractError> {
    let resp = client
        .get(url.clone())
        .headers(build_headers(headers))
        .send()
        .await
        .map_err(|e| ExtractError::Network(format!("fetch media playlist: {e}")))?;

    if !resp.status().is_success() {
        return Err(ExtractError::HttpStatus {
            status: resp.status().as_u16(),
            message: format!("media playlist returned {}", resp.status()),
        });
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ExtractError::Network(format!("read media playlist: {e}")))?;

    let (_, pl) = m3u8_rs::parse_media_playlist(&bytes)
        .map_err(|e| ExtractError::Parse(format!("invalid media playlist: {e}")))?;
    Ok(pl)
}

fn build_media_source(base_url: &Url, pl: &MediaPlaylist) -> Result<MediaSource, ExtractError> {
    let mut active_key: Option<AesKeyInfo> = None;
    let mut init_segment: Option<SegmentSpec> = None;
    let mut segments = Vec::with_capacity(pl.segments.len());
    let mut last_byterange_uri: Option<Url> = None;
    let mut next_byterange_offset = 0u64;

    for (i, seg) in pl.segments.iter().enumerate() {
        let seq_index = pl.media_sequence + i as u64;

        if let Some(k) = &seg.key {
            match k.method {
                KeyMethod::None => active_key = None,
                KeyMethod::AES128 => {
                    let uri_str = k.uri.as_deref().ok_or_else(|| {
                        ExtractError::Parse("EXT-X-KEY AES-128 missing URI".to_string())
                    })?;
                    let key_uri = base_url
                        .join(uri_str)
                        .map_err(|e| ExtractError::Parse(format!("bad key URI: {e}")))?;
                    let iv = k.iv.as_deref().and_then(parse_hex_iv);
                    active_key = Some(AesKeyInfo {
                        method: AesMethod::Aes128,
                        key_uri,
                        iv,
                    });
                }
                _ => {
                    return Err(ExtractError::Cipher(format!(
                        "unsupported HLS key method: {}",
                        k.method
                    )));
                }
            }
        }

        if init_segment.is_none()
            && let Some(map) = &seg.map
        {
            let init_url = base_url
                .join(&map.uri)
                .map_err(|e| ExtractError::Parse(format!("bad EXT-X-MAP URI: {e}")))?;
            let byte_range = map.byte_range.as_ref().map(|br| ByteRange {
                offset: br.offset.unwrap_or(0),
                length: br.length,
            });
            init_segment = Some(SegmentSpec {
                index: 0,
                url: init_url,
                byte_range,
                duration_secs: None,
                aes_key: None,
            });
        }

        let seg_url = base_url
            .join(&seg.uri)
            .map_err(|e| ExtractError::Parse(format!("bad segment URI: {e}")))?;

        let byte_range = seg.byte_range.as_ref().map(|br| {
            let offset = match br.offset {
                Some(explicit) => explicit,
                None if last_byterange_uri.as_ref() == Some(&seg_url) => next_byterange_offset,
                None => 0,
            };
            last_byterange_uri = Some(seg_url.clone());
            next_byterange_offset = offset.saturating_add(br.length);
            ByteRange {
                offset,
                length: br.length,
            }
        });

        segments.push(SegmentSpec {
            index: seq_index,
            url: seg_url,
            byte_range,
            duration_secs: Some(seg.duration as f64),
            aes_key: active_key.clone(),
        });
    }

    Ok(MediaSource::Segmented {
        init_segment,
        segments,
        is_live: !pl.end_list,
    })
}

fn parse_hex_iv(raw: &str) -> Option<[u8; 16]> {
    let trimmed = raw
        .trim()
        .strip_prefix("0x")
        .or_else(|| raw.trim().strip_prefix("0X"))
        .unwrap_or(raw.trim());
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let normalized = trimmed.trim_start_matches('0');
    if normalized.len() > 32 {
        return None;
    }
    let padded = format!("{normalized:0>32}");
    let bytes = hex::decode(padded).ok()?;
    bytes.try_into().ok()
}

fn infer_container(pl: &MediaPlaylist) -> String {
    if pl.segments.iter().any(|s| s.map.is_some()) {
        return "mp4".to_string();
    }
    if let Some(first) = pl.segments.first() {
        let lower = first.uri.split('?').next().unwrap_or("").to_ascii_lowercase();
        if lower.ends_with(".m4s") || lower.ends_with(".mp4") {
            return "mp4".to_string();
        }
        if lower.ends_with(".aac") {
            return "aac".to_string();
        }
    }
    "ts".to_string()
}

fn infer_title_from_url(url: &Url) -> String {
    url.path_segments()
        .and_then(|mut s| s.rfind(|seg| !seg.is_empty()))
        .and_then(|s| s.strip_suffix(".m3u8").or(Some(s)))
        .filter(|s| !s.is_empty())
        .unwrap_or("hls_stream")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn parses_media_playlist_with_sticky_aes128_and_map() {
        let m3u8 = br#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:4
#EXT-X-MEDIA-SEQUENCE:10
#EXT-X-KEY:METHOD=AES-128,URI="key.bin",IV=0x0102030405060708090a0b0c0d0e0f10
#EXT-X-MAP:URI="init.mp4"
#EXTINF:4.0,
seg0.m4s
#EXTINF:4.0,
seg1.m4s
#EXT-X-ENDLIST
"#;
        let base = Url::parse("https://cdn.example.com/live/video.m3u8").unwrap();
        let client = Client::new();
        let res = parse_hls_bytes(&client, &base, m3u8, &HashMap::new(), Some("Test HLS"))
            .await
            .unwrap();

        let ExtractionResult::Single { streams, .. } = res else {
            panic!("expected single");
        };
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].container, "mp4");
        let MediaSource::Segmented {
            init_segment,
            segments,
            is_live,
        } = &streams[0].source
        else {
            panic!("expected segmented");
        };
        assert!(!is_live);
        assert_eq!(
            init_segment.as_ref().unwrap().url.as_str(),
            "https://cdn.example.com/live/init.mp4"
        );
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].index, 10);
        assert_eq!(segments[1].index, 11);
        assert!(segments[1].aes_key.is_some());
    }
}
