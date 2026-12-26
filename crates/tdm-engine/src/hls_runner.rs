use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use sha2::{Digest, Sha256};
use tdm_core::{
    AesKeyInfo, AesMethod, BucketState, EngineError, ProgressSink, ProgressSnapshot, SegmentSpec,
    TaskConfig, TaskId, TaskStatus,
};
use tokio::sync::{Mutex, OnceCell, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::http_client::{RateLimiter, compute_retry_delay};
use crate::persistence::PersistenceStore;
use crate::scheduler::BlockBitmap;
use crate::sparse_file::{prepare_part_file, suffixed_part_path};

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub struct SegmentedTaskMeta<'a> {
    pub task_id: &'a TaskId,
    pub bitmap_key: &'a str,
    pub title: &'a str,
    pub filename: &'a str,
    pub output_path: &'a Path,
    pub part_path: &'a Path,
}

/// Returns the per-stream atomic segment staging directory (`<part_path>.segs`).
pub fn seg_staging_dir(part_path: &Path) -> PathBuf {
    suffixed_part_path(part_path, ".segs")
}

fn seg_file_path(seg_dir: &Path, order_idx: usize) -> PathBuf {
    seg_dir.join(format!("seg_{order_idx:06}.bin"))
}

/// Computes a deterministic manifest fingerprint validator (`seg:<sha256>`) over all ordered segments
/// so resuming never mixes segments from a changed or rotated playlist.
fn compute_manifest_fingerprint(ordered: &[(usize, SegmentSpec)]) -> String {
    let mut hasher = Sha256::new();
    hasher.update((ordered.len() as u64).to_le_bytes());
    for (idx, spec) in ordered {
        hasher.update((*idx as u64).to_le_bytes());
        hasher.update(spec.index.to_le_bytes());
        hasher.update(spec.url.as_str().as_bytes());
        hasher.update(b"\0");
        if let Some(br) = spec.byte_range {
            hasher.update(br.offset.to_le_bytes());
            hasher.update(br.length.to_le_bytes());
        }
        if let Some(ref key) = spec.aes_key {
            hasher.update(key.key_uri.as_str().as_bytes());
            if let Some(iv) = key.iv {
                hasher.update(iv);
            }
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(4 + 64);
    hex.push_str("seg:");
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Atomically persists one decrypted segment into `<seg_dir>/seg_{order_idx:06}.bin`
/// via temporary write + rename so crashed partial writes are never treated as complete.
fn write_segment_atomic(seg_dir: &Path, order_idx: usize, data: &[u8]) -> std::io::Result<()> {
    let tmp_path = seg_dir.join(format!("seg_{order_idx:06}.tmp"));
    let final_path = seg_file_path(seg_dir, order_idx);
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)?;
        f.write_all(data)?;
        f.sync_data()?;
    }
    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&tmp_path, &final_path)?;
    Ok(())
}

/// Concatenates verified staged segments `[0..total_segs)` sequentially into `part_path`.
fn assemble_staged_segments(
    seg_dir: &Path,
    total_segs: usize,
    part_path: &Path,
) -> Result<u64, EngineError> {
    prepare_part_file(part_path, None, false)?;
    let out_file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(part_path)?;
    let mut writer = BufWriter::with_capacity(256 * 1024, out_file);
    let mut total_written = 0u64;

    for idx in 0..total_segs {
        let sp = seg_file_path(seg_dir, idx);
        let in_file = std::fs::File::open(&sp).map_err(|e| {
            EngineError::Io(std::io::Error::new(
                e.kind(),
                format!("missing staged segment {idx}/{total_segs}: {e}"),
            ))
        })?;
        let mut reader = BufReader::with_capacity(256 * 1024, in_file);
        total_written += std::io::copy(&mut reader, &mut writer)?;
    }

    writer.flush()?;
    let inner = writer
        .into_inner()
        .map_err(|e| EngineError::Io(e.into_error()))?;
    inner.sync_data()?;
    Ok(total_written)
}

#[allow(clippy::too_many_arguments)]
pub async fn download_segmented_to_part(
    client: &Client,
    headers: &HeaderMap,
    init_segment: Option<&SegmentSpec>,
    segments: &[SegmentSpec],
    config: &TaskConfig,
    meta: SegmentedTaskMeta<'_>,
    store: &Arc<PersistenceStore>,
    sink: &Arc<dyn ProgressSink>,
    cancel: &CancellationToken,
) -> Result<u64, EngineError> {
    if segments.is_empty() && init_segment.is_none() {
        return Err(EngineError::InvalidPlan(
            "segmented stream contains no segments".to_string(),
        ));
    }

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
    let total_segs_u32 = u32::try_from(total_segs).map_err(|_| {
        EngineError::InvalidPlan(format!("segment count {total_segs} exceeds u32::MAX"))
    })?;
    let fingerprint = compute_manifest_fingerprint(&ordered);
    let seg_dir = seg_staging_dir(meta.part_path);

    // Load persisted segment bitmap & manifest fingerprint from redb, intersecting with verified on-disk `.bin` files.
    let load_store = Arc::clone(store);
    let load_key = meta.bitmap_key.to_string();
    let load_fp = fingerprint.clone();
    let load_seg_dir = seg_dir.clone();
    let (verified_words, initial_done_count, initial_done_bytes) =
        tokio::task::spawn_blocking(move || -> Result<(Vec<u64>, usize, u64), EngineError> {
            let saved_bm = load_store.load_bitmap(&load_key)?;
            let saved_val = load_store.load_resume_validator(&load_key)?;

            let can_resume = matches!(
                (&saved_bm, saved_val.as_deref()),
                (Some((saved_count, _)), Some(val))
                    if *saved_count == total_segs_u32 && val == load_fp && load_seg_dir.is_dir()
            );

            if !can_resume {
                if load_seg_dir.exists() {
                    let _ = std::fs::remove_dir_all(&load_seg_dir);
                }
                std::fs::create_dir_all(&load_seg_dir)?;
                load_store.save_resume_validator(&load_key, &load_fp)?;
                return Ok((vec![0u64; total_segs.div_ceil(64)], 0, 0));
            }

            // Intersect persisted bitmap bits with actual on-disk atomic `.bin` files
            // (formally proven sound in `TdmFormal.HlsPipeline.resume_partition_exact`).
            let (_, words) = saved_bm.unwrap();
            let raw_bm = BlockBitmap::new(total_segs_u32, Some(&words));
            let clean_bm = BlockBitmap::new(total_segs_u32, None);
            let mut done_count = 0usize;
            let mut done_bytes = 0u64;

            for idx in 0..total_segs {
                if raw_bm.is_done(idx as u32) {
                    let p = seg_file_path(&load_seg_dir, idx);
                    if let Ok(meta_fs) = std::fs::metadata(&p)
                        && meta_fs.is_file()
                    {
                        clean_bm.mark_done(idx as u32);
                        done_count += 1;
                        done_bytes = done_bytes.saturating_add(meta_fs.len());
                    }
                }
            }
            Ok((clean_bm.snapshot_words(), done_count, done_bytes))
        })
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

    let bitmap = Arc::new(BlockBitmap::new(total_segs_u32, Some(&verified_words)));
    let completed_segs = Arc::new(AtomicUsize::new(initial_done_count));
    let downloaded_bytes = Arc::new(AtomicU64::new(initial_done_bytes));
    let active_workers = Arc::new(AtomicU16::new(0));
    let seg_states = Arc::new(
        (0..total_segs)
            .map(|idx| {
                let st = if bitmap.is_done(idx as u32) {
                    BucketState::Done as u8
                } else {
                    BucketState::Pending as u8
                };
                std::sync::atomic::AtomicU8::new(st)
            })
            .collect::<Vec<_>>(),
    );

    // Build exact remaining worklist (`todo`) containing ONLY segments not yet verified on disk.
    let todo: Vec<(usize, SegmentSpec)> = ordered
        .into_iter()
        .filter(|(order_idx, _)| !bitmap.is_done(*order_idx as u32))
        .collect();

    if !todo.is_empty() {
        let key_cache: Arc<Mutex<HashMap<Url, Arc<OnceCell<[u8; 16]>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let limiter = RateLimiter::new(config.speed_limit_bps);
        let max_conc = config.clamped_connections().min(16).min(todo.len()).max(1);
        // Bound concurrent in-flight decrypted segment buffers.
        let mem_sem = Arc::new(Semaphore::new(max_conc * 2));

        let todo = Arc::new(todo);
        let next_todo_cursor = Arc::new(AtomicUsize::new(0));
        let child_cancel = cancel.child_token();
        let (err_tx, mut err_rx) = mpsc::channel::<EngineError>(max_conc);

        let mut worker_handles = Vec::with_capacity(max_conc);
        for _ in 0..max_conc {
            let client = client.clone();
            let headers = headers.clone();
            let todo = Arc::clone(&todo);
            let cursor = Arc::clone(&next_todo_cursor);
            let key_cache = Arc::clone(&key_cache);
            let limiter = limiter.clone();
            let mem_sem = Arc::clone(&mem_sem);
            let seg_dir = seg_dir.clone();
            let bitmap = Arc::clone(&bitmap);
            let completed_segs = Arc::clone(&completed_segs);
            let downloaded_bytes = Arc::clone(&downloaded_bytes);
            let active_workers = Arc::clone(&active_workers);
            let seg_states = Arc::clone(&seg_states);
            let err_tx = err_tx.clone();
            let token = child_cancel.clone();
            let retry_limit = config.retry_limit;

            worker_handles.push(tokio::spawn(async move {
                loop {
                    if token.is_cancelled() {
                        return;
                    }
                    // Acquire memory permit BEFORE claiming the next worklist index.
                    let mem_permit = tokio::select! {
                        biased;
                        _ = token.cancelled() => return,
                        p = mem_sem.clone().acquire_owned() => match p {
                            Ok(permit) => permit,
                            Err(_) => return,
                        },
                    };

                    let idx_pos = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some((order_idx, spec)) = todo.get(idx_pos) else {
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
                            let seg_len = bytes.len() as u64;
                            let dir_clone = seg_dir.clone();
                            let write_res = tokio::task::spawn_blocking(move || {
                                write_segment_atomic(&dir_clone, order_idx, &bytes)
                            })
                            .await
                            .map_err(|e| EngineError::Io(std::io::Error::other(e)))
                            .and_then(|r| r.map_err(EngineError::Io));
                            drop(mem_permit);

                            match write_res {
                                Ok(()) => {
                                    bitmap.mark_done(order_idx as u32);
                                    downloaded_bytes.fetch_add(seg_len, Ordering::Relaxed);
                                    completed_segs.fetch_add(1, Ordering::Relaxed);
                                    seg_states[order_idx]
                                        .store(BucketState::Done as u8, Ordering::Relaxed);
                                }
                                Err(e) => {
                                    seg_states[order_idx]
                                        .store(BucketState::Retrying as u8, Ordering::Relaxed);
                                    token.cancel();
                                    let _ = err_tx.send(e).await;
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            drop(mem_permit);
                            seg_states[order_idx]
                                .store(BucketState::Retrying as u8, Ordering::Relaxed);
                            token.cancel();
                            let _ = err_tx.send(e).await;
                            return;
                        }
                    }
                }
            }));
        }
        drop(err_tx);

        // Periodic 30Hz UI telemetry + 1s redb bitmap checkpoint for crash/pause resume.
        let rep_bitmap = Arc::clone(&bitmap);
        let rep_store = Arc::clone(store);
        let rep_sink = Arc::clone(sink);
        let rep_completed = Arc::clone(&completed_segs);
        let rep_bytes = Arc::clone(&downloaded_bytes);
        let rep_active = Arc::clone(&active_workers);
        let rep_states = Arc::clone(&seg_states);
        let rep_cancel = child_cancel.clone();
        let rep_key = meta.bitmap_key.to_string();
        let rep_task_id = meta.task_id.clone();
        let rep_title = meta.title.to_string();
        let rep_filename = meta.filename.to_string();
        let rep_output = meta.output_path.to_path_buf();

        let reporter_handle = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(33));
            let mut last_checkpoint = Instant::now();
            let mut last_speed_at = Instant::now();
            let mut last_bytes = initial_done_bytes;
            let mut smooth_speed = 0u64;

            loop {
                tokio::select! {
                    _ = rep_cancel.cancelled() => break,
                    _ = tick.tick() => {
                        let now = Instant::now();
                        let cur_bytes = rep_bytes.load(Ordering::Relaxed);
                        let dt = now.duration_since(last_speed_at).as_secs_f64();
                        if dt >= 0.25 {
                            let inst =
                                ((cur_bytes.saturating_sub(last_bytes)) as f64 / dt) as u64;
                            smooth_speed = if smooth_speed == 0 {
                                inst
                            } else {
                                (smooth_speed * 3 + inst) / 4
                            };
                            last_bytes = cur_bytes;
                            last_speed_at = now;
                        }

                        let done_segs = rep_completed.load(Ordering::Relaxed);
                        let est_total = if done_segs > 0 {
                            Some((cur_bytes as u128 * total_segs as u128 / done_segs as u128) as u64)
                        } else {
                            None
                        };

                        rep_sink.on_progress(ProgressSnapshot {
                            task_id: rep_task_id.clone(),
                            title: rep_title.clone(),
                            filename: rep_filename.clone(),
                            status: TaskStatus::Downloading,
                            downloaded_bytes: cur_bytes,
                            total_bytes: est_total,
                            speed_bps: smooth_speed,
                            eta_secs: est_total.and_then(|t| {
                                if smooth_speed > 0 {
                                    Some(t.saturating_sub(cur_bytes) / smooth_speed)
                                } else {
                                    None
                                }
                            }),
                            active_workers: rep_active.load(Ordering::Relaxed),
                            buckets: summarize_segment_buckets(&rep_states, total_segs),
                            output_path: Some(rep_output.clone()),
                            error_message: None,
                        });

                        if now.duration_since(last_checkpoint) >= Duration::from_millis(1_000) {
                            let words = rep_bitmap.snapshot_words();
                            let st = Arc::clone(&rep_store);
                            let key = rep_key.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = st.save_bitmap(&key, total_segs_u32, &words);
                            })
                            .await;
                            last_checkpoint = now;
                        }
                    }
                }
            }
        });

        for h in worker_handles {
            let _ = h.await;
        }
        child_cancel.cancel();
        let _ = reporter_handle.await;

        // Flush latest segment bitmap regardless of completion, pause, or transient failure.
        let words = bitmap.snapshot_words();
        let flush_store = Arc::clone(store);
        let flush_key = meta.bitmap_key.to_string();
        tokio::task::spawn_blocking(move || {
            flush_store.save_bitmap(&flush_key, total_segs_u32, &words)
        })
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        if let Some(err) = err_rx.recv().await {
            return Err(err);
        }
    }

    if !bitmap.all_done() {
        return Err(EngineError::Io(std::io::Error::other(format!(
            "segmented download ended incomplete: {}/{total_segs} segments verified",
            completed_segs.load(Ordering::Relaxed)
        ))));
    }

    // Sequentially assemble all verified staged segments `[0..total_segs)` into `meta.part_path`.
    let asm_dir = seg_dir.clone();
    let asm_part = meta.part_path.to_path_buf();
    let written_total =
        tokio::task::spawn_blocking(move || assemble_staged_segments(&asm_dir, total_segs, &asm_part))
            .await
            .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

    // Clean up segment staging directory after assembly succeeded.
    let cleanup_dir = seg_dir;
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&cleanup_dir)).await;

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
