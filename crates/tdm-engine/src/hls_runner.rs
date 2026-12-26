use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use tdm_core::{
    AesKeyInfo, AesMethod, BucketState, EngineError, ProgressSink, ProgressSnapshot, SegmentSpec,
    TaskConfig, TaskId, TaskStatus,
};
use tokio::sync::{Mutex, OnceCell, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::http_client::{RateLimiter, compute_retry_delay};
use crate::sparse_file::prepare_part_file;

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub struct SegmentedTaskMeta<'a> {
    pub task_id: &'a TaskId,
    pub title: &'a str,
    pub filename: &'a str,
    pub output_path: &'a Path,
    pub part_path: &'a Path,
}

#[allow(clippy::too_many_arguments)]
pub async fn download_segmented_to_part(
    client: &Client,
    headers: &HeaderMap,
    init_segment: Option<&SegmentSpec>,
    segments: &[SegmentSpec],
    config: &TaskConfig,
    meta: SegmentedTaskMeta<'_>,
    sink: &Arc<dyn ProgressSink>,
    cancel: &CancellationToken,
) -> Result<u64, EngineError> {
    if segments.is_empty() && init_segment.is_none() {
        return Err(EngineError::InvalidPlan(
            "segmented stream contains no segments".to_string(),
        ));
    }

    let prep_path = meta.part_path.to_path_buf();
    tokio::task::spawn_blocking(move || prepare_part_file(&prep_path, None, false))
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

    let key_cache: Arc<Mutex<HashMap<Url, Arc<OnceCell<[u8; 16]>>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let limiter = RateLimiter::new(config.speed_limit_bps);

    // Build unified ordered list: optional init segment at order 0, followed by media segments.
    let mut ordered: Vec<(usize, SegmentSpec)> =
        Vec::with_capacity(segments.len() + usize::from(init_segment.is_some()));
    if let Some(init) = init_segment {
        ordered.push((0, init.clone()));
    }
    let offset_idx = usize::from(init_segment.is_some());
    for (i, seg) in segments.iter().enumerate() {
        ordered.push((i + offset_idx, seg.clone()));
    }

    let total_segs = ordered.len();
    let max_conc = config.clamped_connections().min(16).max(1);
    // Bound in-flight memory by holding permits until the sequential disk writer drains each segment.
    let mem_sem = Arc::new(Semaphore::new(max_conc * 3));

    let completed_segs = Arc::new(AtomicUsize::new(0));
    let downloaded_bytes = Arc::new(AtomicU64::new(0));
    let active_workers = Arc::new(AtomicU16::new(0));
    let seg_states = Arc::new(
        (0..total_segs)
            .map(|_| std::sync::atomic::AtomicU8::new(BucketState::Pending as u8))
            .collect::<Vec<_>>(),
    );

    let ordered = Arc::new(ordered);
    let next_seg_cursor = Arc::new(AtomicUsize::new(0));
    let child_cancel = cancel.child_token();
    let (tx, mut rx) =
        mpsc::channel::<Result<(usize, Vec<u8>, OwnedSemaphorePermit), EngineError>>(max_conc * 2);

    // Fixed-size worker pool avoids spawning thousands of upfront Tokio tasks on long playlists.
    let mut worker_handles = Vec::with_capacity(max_conc);
    for _ in 0..max_conc {
        let client = client.clone();
        let headers = headers.clone();
        let ordered = Arc::clone(&ordered);
        let cursor = Arc::clone(&next_seg_cursor);
        let key_cache = Arc::clone(&key_cache);
        let limiter = limiter.clone();
        let mem_sem = Arc::clone(&mem_sem);
        let tx = tx.clone();
        let token = child_cancel.clone();
        let active_workers = Arc::clone(&active_workers);
        let downloaded_bytes = Arc::clone(&downloaded_bytes);
        let seg_states = Arc::clone(&seg_states);
        let retry_limit = config.retry_limit;

        worker_handles.push(tokio::spawn(async move {
            loop {
                if token.is_cancelled() {
                    return;
                }
                // Acquire memory backpressure permit BEFORE claiming the next segment index.
                // Formally proven deadlock-free in `TdmFormal.HlsPipeline.fixed_hls_deadlock_free`
                // (reversing this order causes a circular-wait deadlock when segment `next_write_idx`
                // waits for a permit held by higher-indexed segments in `pending`).
                let mem_permit = tokio::select! {
                    biased;
                    _ = token.cancelled() => return,
                    p = mem_sem.clone().acquire_owned() => match p {
                        Ok(permit) => permit,
                        Err(_) => return,
                    },
                };

                let idx_pos = cursor.fetch_add(1, Ordering::Relaxed);
                let Some((order_idx, spec)) = ordered.get(idx_pos) else {
                    drop(mem_permit);
                    return;
                };
                let order_idx = *order_idx;

                seg_states[order_idx].store(BucketState::Active as u8, Ordering::Relaxed);
                active_workers.fetch_add(1, Ordering::Relaxed);

                let res = fetch_and_decrypt_segment(
                    &client,
                    &headers,
                    spec,
                    &key_cache,
                    &limiter,
                    retry_limit,
                    &token,
                    &seg_states[order_idx],
                )
                .await;

                active_workers.fetch_sub(1, Ordering::Relaxed);

                match res {
                    Ok(bytes) => {
                        downloaded_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        seg_states[order_idx].store(BucketState::Done as u8, Ordering::Relaxed);
                        // Transfer `mem_permit` to writer so backpressure stays active until flushed to disk.
                        if tx.send(Ok((order_idx, bytes, mem_permit))).await.is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        seg_states[order_idx].store(BucketState::Retrying as u8, Ordering::Relaxed);
                        token.cancel();
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
        }));
    }
    drop(tx);

    let part_path = meta.part_path.to_path_buf();
    let mut writer = tokio::task::spawn_blocking(move || {
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&part_path)
    })
    .await
    .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

    let mut pending: BTreeMap<usize, (Vec<u8>, OwnedSemaphorePermit)> = BTreeMap::new();
    let mut next_write_idx = 0usize;
    let mut written_total = 0u64;
    let mut last_emit = Instant::now();
    let mut last_emit_bytes = 0u64;

    while let Some(msg) = rx.recv().await {
        let (idx, data, permit) = match msg {
            Ok(tuple) => tuple,
            Err(e) => {
                child_cancel.cancel();
                drop(pending);
                for h in worker_handles {
                    let _ = h.await;
                }
                return Err(e);
            }
        };

        pending.insert(idx, (data, permit));
        completed_segs.fetch_add(1, Ordering::Relaxed);

        while let Some((chunk, permit)) = pending.remove(&next_write_idx) {
            written_total += chunk.len() as u64;
            writer = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
                writer.write_all(&chunk)?;
                Ok(writer)
            })
            .await
            .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;
            drop(permit);
            next_write_idx += 1;
        }

        let now = Instant::now();
        if now.duration_since(last_emit) >= Duration::from_millis(33)
            || next_write_idx == total_segs
        {
            let cur_bytes = downloaded_bytes.load(Ordering::Relaxed);
            let dt = now.duration_since(last_emit).as_secs_f64();
            let speed = if dt > 0.01 {
                ((cur_bytes.saturating_sub(last_emit_bytes)) as f64 / dt) as u64
            } else {
                0
            };

            let done_segs = completed_segs.load(Ordering::Relaxed);
            let est_total = if done_segs > 0 {
                Some((cur_bytes as u128 * total_segs as u128 / done_segs as u128) as u64)
            } else {
                None
            };

            sink.on_progress(ProgressSnapshot {
                task_id: meta.task_id.clone(),
                title: meta.title.to_string(),
                filename: meta.filename.to_string(),
                status: TaskStatus::Downloading,
                downloaded_bytes: cur_bytes,
                total_bytes: est_total,
                speed_bps: speed,
                eta_secs: est_total.and_then(|t| {
                    if speed > 0 {
                        Some(t.saturating_sub(cur_bytes) / speed)
                    } else {
                        None
                    }
                }),
                active_workers: active_workers.load(Ordering::Relaxed),
                buckets: summarize_segment_buckets(&seg_states, total_segs),
                output_path: Some(meta.output_path.to_path_buf()),
                error_message: None,
            });
            last_emit = now;
            last_emit_bytes = cur_bytes;
        }
    }

    for h in worker_handles {
        let _ = h.await;
    }

    if cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }

    if next_write_idx != total_segs || !pending.is_empty() {
        return Err(EngineError::Io(std::io::Error::other(format!(
            "segmented download ended incomplete: wrote {next_write_idx}/{total_segs} segments ({} pending)",
            pending.len()
        ))));
    }

    tokio::task::spawn_blocking(move || writer.sync_data())
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;
    Ok(written_total)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_and_decrypt_segment(
    client: &Client,
    headers: &HeaderMap,
    spec: &SegmentSpec,
    key_cache: &Arc<Mutex<HashMap<Url, Arc<OnceCell<[u8; 16]>>>>>,
    limiter: &RateLimiter,
    retry_limit: u32,
    cancel: &CancellationToken,
    state_atom: &std::sync::atomic::AtomicU8,
) -> Result<Vec<u8>, EngineError> {
    let mut attempt = 0u32;

    let raw = loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        let mut req_headers = headers.clone();
        let mut requested_range = false;
        if let Some(br) = spec.byte_range
            && br.length > 0
        {
            let end = br
                .offset
                .checked_add(br.length - 1)
                .ok_or_else(|| {
                    EngineError::InvalidPlan(format!(
                        "segment {} byte range overflows u64: offset={} len={}",
                        spec.index, br.offset, br.length
                    ))
                })?;
            req_headers.insert(
                reqwest::header::RANGE,
                reqwest::header::HeaderValue::from_str(&format!("bytes={}-{end}", br.offset))
                    .map_err(|e| EngineError::InvalidPlan(format!("invalid Range header: {e}")))?,
            );
            requested_range = true;
        }

        let resp_res = tokio::select! {
            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
            r = client.get(spec.url.clone()).headers(req_headers).send() => r,
        };

        match resp_res {
            Ok(resp) => {
                let status = resp.status();
                if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                    attempt += 1;
                    let delay = compute_retry_delay(Some(resp.headers()), attempt);
                    if attempt > retry_limit {
                        return Err(EngineError::HttpStatus {
                            status: status.as_u16(),
                            message: format!("segment {} failed: HTTP {status}", spec.index),
                        });
                    }
                    state_atom.store(BucketState::Retrying as u8, Ordering::Relaxed);
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                        _ = tokio::time::sleep(delay) => {}
                    }
                    state_atom.store(BucketState::Active as u8, Ordering::Relaxed);
                    continue;
                }
                if requested_range && status == StatusCode::OK {
                    return Err(EngineError::HttpStatus {
                        status: status.as_u16(),
                        message: format!(
                            "segment {} server ignored Range header and returned 200 OK",
                            spec.index
                        ),
                    });
                }
                if !status.is_success() && status != StatusCode::PARTIAL_CONTENT {
                    return Err(EngineError::HttpStatus {
                        status: status.as_u16(),
                        message: format!("segment {} returned HTTP {status}", spec.index),
                    });
                }
                let body_res = tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    b = resp.bytes() => b,
                };
                match body_res {
                    Ok(bytes) => {
                        limiter.acquire(bytes.len(), cancel).await?;
                        break bytes.to_vec();
                    }
                    Err(e) => {
                        attempt += 1;
                        if attempt > retry_limit {
                            return Err(EngineError::Network(format!(
                                "segment {} body read: {e}",
                                spec.index
                            )));
                        }
                        state_atom.store(BucketState::Retrying as u8, Ordering::Relaxed);
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                            _ = tokio::time::sleep(compute_retry_delay(None, attempt)) => {}
                        }
                        state_atom.store(BucketState::Active as u8, Ordering::Relaxed);
                    }
                }
            }
            Err(e) => {
                attempt += 1;
                if attempt > retry_limit {
                    return Err(EngineError::Network(format!(
                        "segment {} request: {e}",
                        spec.index
                    )));
                }
                state_atom.store(BucketState::Retrying as u8, Ordering::Relaxed);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    _ = tokio::time::sleep(compute_retry_delay(None, attempt)) => {}
                }
                state_atom.store(BucketState::Active as u8, Ordering::Relaxed);
            }
        }
    };

    if let Some(aes_info) = &spec.aes_key
        && aes_info.method == AesMethod::Aes128
    {
        let key = fetch_aes_key(client, headers, aes_info, key_cache, retry_limit, cancel).await?;
        let iv = aes_info
            .iv
            .unwrap_or_else(|| (spec.index as u128).to_be_bytes());
        let plain = Aes128CbcDec::new(&key.into(), &iv.into())
            .decrypt_padded_vec::<Pkcs7>(&raw)
            .map_err(|e| EngineError::Crypto(format!("segment {} AES-128 decrypt: {e}", spec.index)))?;
        return Ok(plain);
    }

    Ok(raw)
}

async fn fetch_aes_key(
    client: &Client,
    headers: &HeaderMap,
    info: &AesKeyInfo,
    cache: &Arc<Mutex<HashMap<Url, Arc<OnceCell<[u8; 16]>>>>>,
    retry_limit: u32,
    cancel: &CancellationToken,
) -> Result<[u8; 16], EngineError> {
    let cell = {
        let mut guard = cache.lock().await;
        Arc::clone(
            guard
                .entry(info.key_uri.clone())
                .or_insert_with(|| Arc::new(OnceCell::new())),
        )
    };

    let key = cell
        .get_or_try_init(|| async {
            let mut attempt = 0u32;
            loop {
                if cancel.is_cancelled() {
                    return Err(EngineError::Cancelled);
                }
                let resp_res = tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    r = client.get(info.key_uri.clone()).headers(headers.clone()).send() => r,
                };
                let resp = match resp_res {
                    Ok(r) => r,
                    Err(e) => {
                        attempt += 1;
                        if attempt > retry_limit.min(5) {
                            return Err(EngineError::Crypto(format!("fetch HLS key: {e}")));
                        }
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                            _ = tokio::time::sleep(compute_retry_delay(None, attempt)) => {}
                        }
                        continue;
                    }
                };
                if resp.status() == StatusCode::TOO_MANY_REQUESTS || resp.status().is_server_error() {
                    let delay = compute_retry_delay(Some(resp.headers()), attempt);
                    attempt += 1;
                    if attempt > retry_limit.min(5) {
                        return Err(EngineError::Crypto(format!(
                            "HLS key URI returned HTTP {}",
                            resp.status()
                        )));
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                        _ = tokio::time::sleep(delay) => {}
                    }
                    continue;
                }
                if !resp.status().is_success() {
                    return Err(EngineError::Crypto(format!(
                        "HLS key URI returned HTTP {}",
                        resp.status()
                    )));
                }
                let bytes = tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    b = resp.bytes() => b.map_err(|e| EngineError::Crypto(format!("read HLS key: {e}")))?,
                };
                if bytes.len() != 16 {
                    return Err(EngineError::Crypto(format!(
                        "expected 16-byte AES-128 key, got {} bytes",
                        bytes.len()
                    )));
                }
                let arr: [u8; 16] = bytes.as_ref().try_into().unwrap();
                return Ok(arr);
            }
        })
        .await?;

    Ok(*key)
}

fn summarize_segment_buckets(
    seg_states: &[std::sync::atomic::AtomicU8],
    total_segs: usize,
) -> Vec<u8> {
    let mut out = vec![BucketState::Pending as u8; 64];
    if total_segs == 0 {
        out.fill(BucketState::Done as u8);
        return out;
    }

    for (b, cell) in out.iter_mut().enumerate() {
        let start = (b * total_segs) / 64;
        let end = (((b + 1) * total_segs) / 64).max(start + 1).min(total_segs);
        let mut any_retrying = false;
        let mut any_active = false;
        let mut all_done = true;

        for s in &seg_states[start..end] {
            match BucketState::from(s.load(Ordering::Relaxed)) {
                BucketState::Retrying => {
                    any_retrying = true;
                    all_done = false;
                }
                BucketState::Active => {
                    any_active = true;
                    all_done = false;
                }
                BucketState::Pending => {
                    all_done = false;
                }
                BucketState::Done => {}
            }
        }

        *cell = if any_retrying {
            BucketState::Retrying as u8
        } else if any_active {
            BucketState::Active as u8
        } else if all_done {
            BucketState::Done as u8
        } else {
            BucketState::Pending as u8
        };
    }

    out
}
