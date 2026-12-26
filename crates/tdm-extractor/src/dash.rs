use std::collections::HashMap;

use quick_xml::{Reader, XmlVersion};
use quick_xml::events::{BytesStart, Event};
use reqwest::Client;
use tdm_core::{
    ByteRange, ExtractError, ExtractionResult, MediaSource, MediaStream, MediaType, SegmentSpec,
    StreamProtocol,
};
use url::Url;

use crate::http::build_headers;

#[derive(Debug, Clone, Default)]
struct SegmentTemplateInfo {
    initialization: Option<String>,
    media: Option<String>,
    timescale: u64,
    duration: Option<u64>,
    start_number: u64,
    timeline: Vec<(Option<u64>, u64, i64)>, // (t, d, r)
}

#[derive(Debug, Clone, Default)]
struct SegmentListInfo {
    initialization: Option<String>,
    segments: Vec<(String, Option<ByteRange>)>,
}

#[derive(Debug, Clone, Default)]
struct AdaptationContext {
    content_type: Option<String>,
    mime_type: Option<String>,
    codecs: Option<String>,
    lang: Option<String>,
    base_urls: Vec<String>,
    seg_template: Option<SegmentTemplateInfo>,
    seg_list: Option<SegmentListInfo>,
    has_drm: bool,
}

#[derive(Debug, Clone, Default)]
struct RepresentationCtx {
    id: String,
    bandwidth: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f32>,
    mime_type: Option<String>,
    codecs: Option<String>,
    base_urls: Vec<String>,
    seg_template: Option<SegmentTemplateInfo>,
    seg_list: Option<SegmentListInfo>,
    init_range: Option<ByteRange>,
    has_drm: bool,
}

pub async fn parse_dash_url(
    client: &Client,
    url: &Url,
    headers: &HashMap<String, String>,
    page_title: Option<&str>,
) -> Result<ExtractionResult, ExtractError> {
    let resp = client
        .get(url.clone())
        .headers(build_headers(headers))
        .send()
        .await
        .map_err(|e| ExtractError::Network(format!("fetch mpd: {e}")))?;

    if !resp.status().is_success() {
        return Err(ExtractError::HttpStatus {
            status: resp.status().as_u16(),
            message: format!("MPD returned {}", resp.status()),
        });
    }

    let final_url = resp.url().clone();
    let xml = resp
        .text()
        .await
        .map_err(|e| ExtractError::Network(format!("read mpd: {e}")))?;

    parse_dash_xml(&final_url, &xml, headers, page_title)
}

pub fn parse_dash_xml(
    manifest_url: &Url,
    xml: &str,
    headers: &HashMap<String, String>,
    page_title: Option<&str>,
) -> Result<ExtractionResult, ExtractError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut mpd_duration_secs: Option<f64> = None;
    let mut period_duration_secs: Option<f64> = None;
    let mut is_dynamic_mpd = false;
    let mut saw_drm_protection = false;
    let mut mpd_base_urls: Vec<String> = Vec::new();
    let mut period_base_urls: Vec<String> = Vec::new();
    let mut adapt: Option<AdaptationContext> = None;
    let mut rep: Option<RepresentationCtx> = None;
    let mut in_timeline = false;
    let mut in_seg_list = false;
    let mut in_seg_template = false;
    let mut in_seg_base = false;
    let mut in_base_url = false;
    let mut base_url_target = BaseUrlTarget::Mpd;

    let mut streams: Vec<MediaStream> = Vec::new();

    #[derive(Clone, Copy)]
    enum BaseUrlTarget {
        Mpd,
        Period,
        Adaptation,
        Representation,
    }

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_slice() {
                    b"MPD" => {
                        if let Some(dur) = attr(&e, b"mediaPresentationDuration") {
                            mpd_duration_secs = parse_iso8601_duration(&dur);
                        }
                        if let Some(t) = attr(&e, b"type")
                            && t.eq_ignore_ascii_case("dynamic")
                        {
                            is_dynamic_mpd = true;
                        }
                    }
                    b"Period" => {
                        period_base_urls.clear();
                        period_duration_secs = attr(&e, b"duration")
                            .and_then(|d| parse_iso8601_duration(&d));
                        base_url_target = BaseUrlTarget::Period;
                    }
                    b"ContentProtection" => {
                        if is_drm_content_protection(&e) {
                            saw_drm_protection = true;
                            if let Some(r) = rep.as_mut() {
                                r.has_drm = true;
                            } else if let Some(a) = adapt.as_mut() {
                                a.has_drm = true;
                            }
                        }
                    }
                    b"AdaptationSet" => {
                        adapt = Some(AdaptationContext {
                            content_type: attr(&e, b"contentType"),
                            mime_type: attr(&e, b"mimeType"),
                            codecs: attr(&e, b"codecs"),
                            lang: attr(&e, b"lang"),
                            ..Default::default()
                        });
                        base_url_target = BaseUrlTarget::Adaptation;
                    }
                    b"Representation" => {
                        rep = Some(RepresentationCtx {
                            id: attr(&e, b"id").unwrap_or_else(|| format!("rep-{}", streams.len())),
                            bandwidth: attr(&e, b"bandwidth").and_then(|s| s.parse().ok()),
                            width: attr(&e, b"width").and_then(|s| s.parse().ok()),
                            height: attr(&e, b"height").and_then(|s| s.parse().ok()),
                            fps: attr(&e, b"frameRate").and_then(|s| parse_fps(&s)),
                            mime_type: attr(&e, b"mimeType"),
                            codecs: attr(&e, b"codecs"),
                            ..Default::default()
                        });
                        base_url_target = BaseUrlTarget::Representation;
                    }
                    b"BaseURL" => {
                        in_base_url = true;
                    }
                    b"SegmentTemplate" => {
                        in_seg_template = true;
                        let st = parse_seg_template_attrs(&e);
                        if let Some(r) = rep.as_mut() {
                            r.seg_template = Some(st);
                        } else if let Some(a) = adapt.as_mut() {
                            a.seg_template = Some(st);
                        }
                    }
                    b"SegmentTimeline" => {
                        in_timeline = true;
                    }
                    b"SegmentList" => {
                        in_seg_list = true;
                        let sl = SegmentListInfo::default();
                        if let Some(r) = rep.as_mut() {
                            r.seg_list = Some(sl);
                        } else if let Some(a) = adapt.as_mut() {
                            a.seg_list = Some(sl);
                        }
                    }
                    b"SegmentBase" => {
                        in_seg_base = true;
                    }
                    b"Initialization" => {
                        handle_initialization(&e, rep.as_mut(), adapt.as_mut(), in_seg_list, in_seg_base);
                    }
                    b"SegmentURL" if in_seg_list => {
                        handle_segment_url(&e, rep.as_mut(), adapt.as_mut());
                    }
                    b"S" if in_timeline => {
                        handle_timeline_s(&e, rep.as_mut(), adapt.as_mut());
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_slice() {
                    b"ContentProtection" => {
                        if is_drm_content_protection(&e) {
                            saw_drm_protection = true;
                            if let Some(r) = rep.as_mut() {
                                r.has_drm = true;
                            } else if let Some(a) = adapt.as_mut() {
                                a.has_drm = true;
                            }
                        }
                    }
                    b"SegmentTemplate" => {
                        let st = parse_seg_template_attrs(&e);
                        if let Some(r) = rep.as_mut() {
                            r.seg_template = Some(st);
                        } else if let Some(a) = adapt.as_mut() {
                            a.seg_template = Some(st);
                        }
                    }
                    b"Initialization" => {
                        handle_initialization(&e, rep.as_mut(), adapt.as_mut(), in_seg_list, in_seg_base);
                    }
                    b"SegmentURL" if in_seg_list => {
                        handle_segment_url(&e, rep.as_mut(), adapt.as_mut());
                    }
                    b"S" if in_timeline => {
                        handle_timeline_s(&e, rep.as_mut(), adapt.as_mut());
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(e)) if in_base_url => {
                let text = e.xml_content(XmlVersion::Implicit1_0).trim().to_string();
                if !text.is_empty() {
                    match base_url_target {
                        BaseUrlTarget::Mpd => mpd_base_urls.push(text),
                        BaseUrlTarget::Period => period_base_urls.push(text),
                        BaseUrlTarget::Adaptation => {
                            if let Some(a) = adapt.as_mut() {
                                a.base_urls.push(text);
                            }
                        }
                        BaseUrlTarget::Representation => {
                            if let Some(r) = rep.as_mut() {
                                r.base_urls.push(text);
                            }
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_slice() {
                    b"BaseURL" => in_base_url = false,
                    b"SegmentTimeline" => in_timeline = false,
                    b"SegmentTemplate" => in_seg_template = false,
                    b"SegmentList" => in_seg_list = false,
                    b"SegmentBase" => in_seg_base = false,
                    b"Representation" => {
                        if let (Some(r), Some(a)) = (rep.take(), adapt.as_ref())
                            && let Some(stream) = finalize_representation(
                                manifest_url,
                                &mpd_base_urls,
                                &period_base_urls,
                                a,
                                r,
                                period_duration_secs.or(mpd_duration_secs),
                                is_dynamic_mpd,
                                headers,
                            )?
                        {
                            streams.push(stream);
                        }
                        base_url_target = BaseUrlTarget::Adaptation;
                    }
                    b"AdaptationSet" => {
                        adapt = None;
                        base_url_target = BaseUrlTarget::Period;
                    }
                    b"Period" => {
                        base_url_target = BaseUrlTarget::Mpd;
                    }
                    _ => {}
                }
                let _ = in_seg_template;
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ExtractError::Parse(format!("invalid MPD XML: {e}")));
            }
            _ => {}
        }
    }

    if streams.is_empty() {
        if saw_drm_protection {
            return Err(ExtractError::Parse(
                "此 DASH 串流受 DRM（Widevine / PlayReady / CENC）加密保護，無法下載".to_string(),
            ));
        }
        return Err(ExtractError::NoStreamsFound);
    }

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
        .unwrap_or_else(|| "dash_stream".to_string());

    Ok(ExtractionResult::Single {
        title: title.clone(),
        webpage_url: manifest_url.clone(),
        thumbnail_url: None,
        duration_secs: mpd_duration_secs.map(|d| d.round() as u64),
        suggested_filename: Some(format!("{title}.mp4")),
        streams,
    })
}

fn is_drm_content_protection(e: &BytesStart<'_>) -> bool {
    let scheme = attr(e, b"schemeIdUri")
        .unwrap_or_default()
        .to_ascii_lowercase();
    // Standard MPEG-DASH CENC / Widevine / PlayReady / FairPlay / ClearKey DRM scheme URIs.
    scheme.contains("mp4protection")
        || scheme.contains("edef8ba9-79d6-4ace-a3c8-27dcd51d21ed") // Widevine
        || scheme.contains("9a04f079-9840-4286-ab92-e65be0885f95") // PlayReady
        || scheme.contains("94ce86fb-07ff-4f43-adb8-93d2fa968ca2") // FairPlay
        || scheme.contains("e2719d58-a985-b3c9-781a-b030af78d30e") // ClearKey
        || scheme.contains("urn:uuid:")
}

#[allow(clippy::too_many_arguments)]
fn finalize_representation(
    manifest_url: &Url,
    mpd_bases: &[String],
    period_bases: &[String],
    adapt: &AdaptationContext,
    rep: RepresentationCtx,
    mpd_duration_secs: Option<f64>,
    is_dynamic: bool,
    headers: &HashMap<String, String>,
) -> Result<Option<MediaStream>, ExtractError> {
    if adapt.has_drm || rep.has_drm {
        return Ok(None);
    }

    // Use only the first BaseURL per hierarchy level (sibling BaseURLs are alternate CDN mirrors).
    let mut base = manifest_url.clone();
    for b in [
        mpd_bases.first(),
        period_bases.first(),
        adapt.base_urls.first(),
        rep.base_urls.first(),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(joined) = base.join(b) {
            base = joined;
        }
    }

    let mime = rep
        .mime_type
        .as_deref()
        .or(adapt.mime_type.as_deref())
        .unwrap_or("video/mp4");
    let ctype = adapt.content_type.as_deref().unwrap_or("");
    // Skip subtitle/text tracks so they do not masquerade as muxed video streams.
    if ctype.eq_ignore_ascii_case("text")
        || mime.starts_with("text/")
        || mime.contains("ttml")
        || mime.contains("vtt")
    {
        return Ok(None);
    }
    let media_type = if ctype.eq_ignore_ascii_case("audio") || mime.starts_with("audio/") {
        MediaType::AudioOnly
    } else if ctype.eq_ignore_ascii_case("video") || mime.starts_with("video/") {
        MediaType::VideoOnly
    } else {
        MediaType::Unknown
    };

    let codecs = rep.codecs.clone().or_else(|| adapt.codecs.clone());
    let container = if mime.contains("webm") {
        "webm".to_string()
    } else if media_type == MediaType::AudioOnly {
        "m4a".to_string()
    } else {
        "mp4".to_string()
    };

    let merged_tmpl = merge_seg_templates(adapt.seg_template.as_ref(), rep.seg_template.as_ref());
    let source = if let Some(tmpl) = merged_tmpl.as_ref() {
        let src = build_template_source(
            &base,
            tmpl,
            &rep.id,
            rep.bandwidth,
            mpd_duration_secs,
            is_dynamic,
        )?;
        if matches!(&src, MediaSource::Segmented { segments, init_segment: None, .. } if segments.is_empty())
        {
            return Ok(None);
        }
        src
    } else if let Some(list) = rep.seg_list.as_ref().or(adapt.seg_list.as_ref()) {
        build_list_source(&base, list)?
    } else {
        let _ = rep.init_range;
        MediaSource::Direct {
            url: base.clone(),
            expected_size: None,
            accept_ranges: Some(true),
        }
    };

    let label = match (media_type, rep.width, rep.height, rep.bandwidth) {
        (MediaType::VideoOnly, Some(w), Some(h), Some(bw)) => {
            format!("DASH {w}x{h} ({} kbps)", bw / 1000)
        }
        (MediaType::AudioOnly, _, _, Some(bw)) => {
            let lang = adapt.lang.as_deref().unwrap_or("default");
            format!("DASH Audio {lang} ({} kbps)", bw / 1000)
        }
        _ => format!("DASH {}", rep.id),
    };

    Ok(Some(MediaStream {
        id: rep.id,
        label,
        url: base,
        protocol: StreamProtocol::DashMpd,
        media_type,
        container,
        resolution: rep.width.zip(rep.height),
        fps: rep.fps,
        bitrate_bps: rep.bandwidth,
        codecs,
        estimated_size: None,
        headers: headers.clone(),
        source,
    }))
}

const MAX_DASH_SEGMENTS: usize = 20_000;

fn merge_seg_templates(
    parent: Option<&SegmentTemplateInfo>,
    child: Option<&SegmentTemplateInfo>,
) -> Option<SegmentTemplateInfo> {
    match (parent, child) {
        (None, None) => None,
        (Some(p), None) => Some(p.clone()),
        (None, Some(c)) => Some(c.clone()),
        (Some(p), Some(c)) => Some(SegmentTemplateInfo {
            initialization: c.initialization.clone().or_else(|| p.initialization.clone()),
            media: c.media.clone().or_else(|| p.media.clone()),
            timescale: if c.timescale > 1 { c.timescale } else { p.timescale },
            duration: c.duration.or(p.duration),
            start_number: if c.start_number != 1 { c.start_number } else { p.start_number },
            timeline: if c.timeline.is_empty() {
                p.timeline.clone()
            } else {
                c.timeline.clone()
            },
        }),
    }
}

fn build_template_source(
    base: &Url,
    tmpl: &SegmentTemplateInfo,
    rep_id: &str,
    bandwidth: Option<u64>,
    mpd_duration_secs: Option<f64>,
    is_dynamic: bool,
) -> Result<MediaSource, ExtractError> {
    let init_segment = if let Some(init_pat) = &tmpl.initialization {
        let expanded = expand_dash_vars(init_pat, rep_id, bandwidth, None, None);
        let init_url = base
            .join(&expanded)
            .map_err(|e| ExtractError::Parse(format!("bad DASH init URL: {e}")))?;
        Some(SegmentSpec {
            index: 0,
            url: init_url,
            byte_range: None,
            duration_secs: None,
            aes_key: None,
        })
    } else {
        None
    };

    let media_pat = tmpl
        .media
        .as_deref()
        .ok_or_else(|| ExtractError::Parse("SegmentTemplate missing media attribute".to_string()))?;

    let mut segments = Vec::new();
    let timescale = tmpl.timescale.max(1);
    if !tmpl.timeline.is_empty() {
        let mut cur_t = 0u64;
        let mut cur_num = tmpl.start_number;
        let period_end_ticks = mpd_duration_secs.map(|s| (s * timescale as f64).ceil() as u64);

        for (entry_idx, &(t_opt, d, r)) in tmpl.timeline.iter().enumerate() {
            let remaining_budget = MAX_DASH_SEGMENTS.saturating_sub(segments.len());
            if remaining_budget == 0 {
                break;
            }
            if let Some(t) = t_opt {
                cur_t = t;
            }
            let raw_repeats: u64 = if r >= 0 {
                (r as u64).saturating_add(1)
            } else {
                // ISO 23009-1: r="-1" repeats until the next S@t or end of the Period.
                let next_t = tmpl
                    .timeline
                    .get(entry_idx + 1)
                    .and_then(|(nt, _, _)| *nt)
                    .or(period_end_ticks);
                match next_t {
                    Some(end_t) if end_t > cur_t && d > 0 => {
                        end_t.saturating_sub(cur_t).div_ceil(d).max(1)
                    }
                    _ => 1,
                }
            };
            // Cap total expanded segments (proven OOM-free in `TdmFormal.MediaSelection.expandTimeline_bounded`).
            let repeats = raw_repeats.min(remaining_budget as u64);

            for _ in 0..repeats {
                let expanded =
                    expand_dash_vars(media_pat, rep_id, bandwidth, Some(cur_num), Some(cur_t));
                let seg_url = base
                    .join(&expanded)
                    .map_err(|e| ExtractError::Parse(format!("bad DASH segment URL: {e}")))?;
                segments.push(SegmentSpec {
                    index: cur_num,
                    url: seg_url,
                    byte_range: None,
                    duration_secs: Some(d as f64 / timescale as f64),
                    aes_key: None,
                });
                cur_t = cur_t.saturating_add(d);
                cur_num = cur_num.saturating_add(1);
            }
        }
    } else if let (Some(dur), Some(total_s)) = (tmpl.duration, mpd_duration_secs) {
        let seg_secs = dur as f64 / timescale as f64;
        let count = ((total_s / seg_secs.max(0.001)).ceil().max(1.0) as u64)
            .min(MAX_DASH_SEGMENTS as u64);
        for i in 0..count {
            let num = tmpl.start_number + i;
            let expanded = expand_dash_vars(media_pat, rep_id, bandwidth, Some(num), None);
            let seg_url = base
                .join(&expanded)
                .map_err(|e| ExtractError::Parse(format!("bad DASH segment URL: {e}")))?;
            segments.push(SegmentSpec {
                index: num,
                url: seg_url,
                byte_range: None,
                duration_secs: Some(seg_secs),
                aes_key: None,
            });
        }
    }

    Ok(MediaSource::Segmented {
        init_segment,
        segments,
        is_live: is_dynamic,
    })
}

fn build_list_source(base: &Url, list: &SegmentListInfo) -> Result<MediaSource, ExtractError> {
    let init_segment = if let Some(init) = &list.initialization {
        Some(SegmentSpec {
            index: 0,
            url: base
                .join(init)
                .map_err(|e| ExtractError::Parse(format!("bad SegmentList init: {e}")))?,
            byte_range: None,
            duration_secs: None,
            aes_key: None,
        })
    } else {
        None
    };

    let mut segments = Vec::with_capacity(list.segments.len());
    for (idx, (uri, br)) in list.segments.iter().enumerate() {
        segments.push(SegmentSpec {
            index: idx as u64,
            url: base
                .join(uri)
                .map_err(|e| ExtractError::Parse(format!("bad SegmentURL: {e}")))?,
            byte_range: *br,
            duration_secs: None,
            aes_key: None,
        });
    }

    Ok(MediaSource::Segmented {
        init_segment,
        segments,
        is_live: false,
    })
}

/// Expands ISO 23009-1 SegmentTemplate identifiers including printf format tags
/// (e.g. `$Number%05d$`, `$Time%08d$`, `$Bandwidth%06d$`) and `$$` literal escaping.
fn expand_dash_vars(
    pattern: &str,
    rep_id: &str,
    bandwidth: Option<u64>,
    number: Option<u64>,
    time: Option<u64>,
) -> String {
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if let Some(rel_end) = pattern[i + 1..].find('$') {
                let token = &pattern[i + 1..i + 1 + rel_end];
                if token.is_empty() {
                    // `$$` -> literal `$`
                    out.push('$');
                    i += 2;
                    continue;
                }
                let (ident, fmt) = match token.split_once('%') {
                    Some((k, f)) => (k, Some(f)),
                    None => (token, None),
                };
                let replacement = match ident {
                    "RepresentationID" => Some(rep_id.to_string()),
                    "Bandwidth" => bandwidth.map(|v| format_dash_num(v, fmt)),
                    "Number" => number.map(|v| format_dash_num(v, fmt)),
                    "Time" => time.map(|v| format_dash_num(v, fmt)),
                    _ => None,
                };
                if let Some(val) = replacement {
                    out.push_str(&val);
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        let ch = pattern[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn format_dash_num(val: u64, fmt: Option<&str>) -> String {
    let Some(f) = fmt else {
        return val.to_string();
    };
    let f = f.trim();
    let kind = f.chars().last().unwrap_or('d');
    let width_str = &f[..f.len().saturating_sub(kind.len_utf8())];
    let zero_pad = width_str.starts_with('0');
    let width = width_str
        .trim_start_matches('0')
        .parse::<usize>()
        .unwrap_or(0)
        .min(32);
    let rendered = match kind {
        'x' => format!("{val:x}"),
        'X' => format!("{val:X}"),
        _ => val.to_string(),
    };
    if width > rendered.len() {
        let pad_ch = if zero_pad { '0' } else { ' ' };
        let mut s = String::with_capacity(width);
        for _ in 0..(width - rendered.len()) {
            s.push(pad_ch);
        }
        s.push_str(&rendered);
        s
    } else {
        rendered
    }
}

fn parse_seg_template_attrs(e: &BytesStart<'_>) -> SegmentTemplateInfo {
    SegmentTemplateInfo {
        initialization: attr(e, b"initialization"),
        media: attr(e, b"media"),
        timescale: attr(e, b"timescale")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1),
        duration: attr(e, b"duration").and_then(|s| s.parse().ok()),
        start_number: attr(e, b"startNumber")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1),
        timeline: Vec::new(),
    }
}

fn handle_initialization(
    e: &BytesStart<'_>,
    rep: Option<&mut RepresentationCtx>,
    adapt: Option<&mut AdaptationContext>,
    in_list: bool,
    in_base: bool,
) {
    let src = attr(e, b"sourceURL");
    let range = attr(e, b"range").and_then(|r| parse_byte_range(&r));

    if in_list && let Some(s) = src {
        if let Some(r) = rep
            && let Some(sl) = r.seg_list.as_mut()
        {
            sl.initialization = Some(s);
        } else if let Some(a) = adapt
            && let Some(sl) = a.seg_list.as_mut()
        {
            sl.initialization = Some(s);
        }
    } else if in_base
        && let Some(r) = rep
    {
        r.init_range = range;
    }
}

fn handle_segment_url(
    e: &BytesStart<'_>,
    rep: Option<&mut RepresentationCtx>,
    adapt: Option<&mut AdaptationContext>,
) {
    let Some(media) = attr(e, b"media") else {
        return;
    };
    let br = attr(e, b"mediaRange").and_then(|s| parse_byte_range(&s));
    if let Some(r) = rep
        && let Some(sl) = r.seg_list.as_mut()
    {
        sl.segments.push((media, br));
    } else if let Some(a) = adapt
        && let Some(sl) = a.seg_list.as_mut()
    {
        sl.segments.push((media, br));
    }
}

fn handle_timeline_s(
    e: &BytesStart<'_>,
    rep: Option<&mut RepresentationCtx>,
    adapt: Option<&mut AdaptationContext>,
) {
    let t = attr(e, b"t").and_then(|s| s.parse().ok());
    let Some(d) = attr(e, b"d").and_then(|s| s.parse().ok()) else {
        return;
    };
    let r = attr(e, b"r").and_then(|s| s.parse().ok()).unwrap_or(0);
    if let Some(rep_ctx) = rep
        && let Some(st) = rep_ctx.seg_template.as_mut()
    {
        st.timeline.push((t, d, r));
    } else if let Some(a_ctx) = adapt
        && let Some(st) = a_ctx.seg_template.as_mut()
    {
        st.timeline.push((t, d, r));
    }
}

fn parse_byte_range(s: &str) -> Option<ByteRange> {
    let (a, b) = s.split_once('-')?;
    let start: u64 = a.trim().parse().ok()?;
    let end: u64 = b.trim().parse().ok()?;
    if end < start {
        return None;
    }
    Some(ByteRange {
        offset: start,
        length: end - start + 1,
    })
}

fn parse_fps(s: &str) -> Option<f32> {
    if let Some((num, den)) = s.split_once('/') {
        let n: f32 = num.parse().ok()?;
        let d: f32 = den.parse().ok()?;
        if d > 0.0 { Some(n / d) } else { None }
    } else {
        s.parse().ok()
    }
}

fn parse_iso8601_duration(s: &str) -> Option<f64> {
    let body = s.trim().strip_prefix('P')?;
    let mut in_time = false;
    let mut num = String::new();
    let mut total = 0.0;
    let mut saw_part = false;
    for ch in body.chars() {
        if ch == 'T' {
            in_time = true;
            continue;
        }
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
        } else if !num.is_empty() {
            let val: f64 = num.parse().ok()?;
            num.clear();
            saw_part = true;
            match (in_time, ch) {
                (false, 'Y') => total += val * 365.0 * 86400.0,
                (false, 'M') => total += val * 30.0 * 86400.0,
                (false, 'W') => total += val * 7.0 * 86400.0,
                (false, 'D') => total += val * 86400.0,
                (true, 'H') => total += val * 3600.0,
                (true, 'M') => total += val * 60.0,
                (true, 'S') => total += val,
                _ => return None,
            }
        }
    }
    saw_part.then_some(total)
}

fn local_name(raw: &str) -> Vec<u8> {
    raw.as_bytes()
        .rsplit(|&b| b == b':')
        .next()
        .unwrap_or(raw.as_bytes())
        .to_vec()
}

fn attr(e: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    for a in e.attributes().flatten() {
        if local_name(a.key.as_ref()) == key {
            return a
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|c| c.into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dash_mpd_into_video_and_audio_tracks() {
        let mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT12S">
  <Period id="0">
    <AdaptationSet mimeType="video/mp4" codecs="avc1.640028">
      <Representation id="v1080" bandwidth="4500000" width="1920" height="1080" frameRate="60000/1001">
        <SegmentTemplate initialization="/dash/v_init.mp4" media="/dash/v_$Number$.m4s" startNumber="1" duration="4" timescale="1" />
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4" codecs="mp4a.40.2" lang="en">
      <Representation id="a128" bandwidth="128000">
        <SegmentTemplate initialization="/dash/a_init.mp4" media="/dash/a_$Number$.m4s" startNumber="1" duration="4" timescale="1" />
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let url = Url::parse("https://cdn.example.com/dash/manifest.mpd").unwrap();
        let res = parse_dash_xml(&url, mpd, &HashMap::new(), Some("DASH Video")).unwrap();
        let ExtractionResult::Single { streams, duration_secs, .. } = res else {
            panic!("expected single");
        };
        assert_eq!(duration_secs, Some(12));
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].media_type, MediaType::VideoOnly);
        assert_eq!(streams[0].resolution, Some((1920, 1080)));
        assert_eq!(streams[1].media_type, MediaType::AudioOnly);

        let MediaSource::Segmented { segments, .. } = &streams[0].source else {
            panic!("expected segmented");
        };
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].url.as_str(), "https://cdn.example.com/dash/v_1.m4s");
    }

    #[test]
    fn dash_expands_printf_vars_r_minus_one_and_detects_drm() {
        assert_eq!(
            expand_dash_vars("seg_$Number%05d$_$$_$Time%04d$.m4s", "v1", Some(1000), Some(7), Some(42)),
            "seg_00007_$_0042.m4s"
        );

        let mpd_r_neg = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT12S">
  <Period id="0">
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v1" bandwidth="2000000" width="1280" height="720">
        <SegmentTemplate media="/seg_$Number%03d$.m4s" startNumber="1" timescale="1000">
          <SegmentTimeline>
            <S t="0" d="4000" r="-1" />
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let url = Url::parse("https://cdn.example.com/manifest.mpd").unwrap();
        let res = parse_dash_xml(&url, mpd_r_neg, &HashMap::new(), None).unwrap();
        let ExtractionResult::Single { streams, .. } = res else {
            panic!("expected single");
        };
        let MediaSource::Segmented { segments, .. } = &streams[0].source else {
            panic!("expected segmented");
        };
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].url.as_str(), "https://cdn.example.com/seg_001.m4s");
        assert_eq!(segments[2].url.as_str(), "https://cdn.example.com/seg_003.m4s");

        let drm_mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT10S">
  <Period id="0">
    <AdaptationSet mimeType="video/mp4">
      <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed" />
      <Representation id="v1" bandwidth="2000000">
        <BaseURL>enc.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let err = parse_dash_xml(&url, drm_mpd, &HashMap::new(), None).unwrap_err();
        assert!(err.to_string().contains("DRM"));
    }
}
