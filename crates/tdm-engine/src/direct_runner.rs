use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use tdm_core::{BucketState, EngineError, ProgressSink, ProgressSnapshot, TaskConfig, TaskId, TaskStatus};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::http_client::{
    RateLimiter, compute_retry_delay, parse_content_range_start, probe_remote,
};
use crate::persistence::PersistenceStore;
use crate::scheduler::{BLOCK_SIZE, WorkStealingScheduler};
use crate::sparse_file::{open_worker_writer, prepare_part_file, write_all_at};

pub struct DirectTaskMeta<'a> {
    pub task_id: &'a TaskId,
    pub bitmap_key: &'a str,
    pub title: &'a str,
    pub filename: &'a str,
    pub output_path: &'a Path,
    pub part_path: &'a Path,
}

#[allow(clippy::too_many_arguments)]
pub async fn download_direct_to_part(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    known_size: Option<u64>,
    known_accept_ranges: Option<bool>,
    config: &TaskConfig,
    meta: DirectTaskMeta<'_>,
    store: &Arc<PersistenceStore>,
    sink: &Arc<dyn ProgressSink>,
    cancel: &CancellationToken,
) -> Result<u64, EngineError> {
    // Always probe when resuming from an existing `.tdm.part` (or when metadata is missing)
    // so ETag / Last-Modified validation is never bypassed on resume.
    let probe = if !meta.part_path.exists()
        && let (Some(size), Some(ar)) = (known_size, known_accept_ranges)
    {
        crate::http_client::ProbeResult {
            final_url: url.clone(),
            total_size: Some(size),
            accept_ranges: ar,
            etag: None,
            last_modified: None,
        }
    } else {
        probe_remote(client, url, headers).await?
    };

    if probe.total_size == Some(0) {
        prepare_part_file(meta.part_path, Some(0), false)?;
        return Ok(0);
    }

    let validator = probe
        .etag
        .as_deref()
        .map(|e| format!("etag:{e}"))
        .or_else(|| probe.last_modified.as_deref().map(|lm| format!("lm:{lm}")));

    let limiter = RateLimiter::new(config.speed_limit_bps);

    match (probe.total_size, probe.accept_ranges) {
        (Some(total_size), true) => {
            run_multi_range(
                client,
                &probe.final_url,
                headers,
                total_size,
                validator.as_deref(),
                config,
                meta,
                store,
                sink,
                limiter,
                cancel,
            )
            .await?;
            Ok(total_size)
        }
        (maybe_total, _) => {
            run_single_stream(
                client,
                &probe.final_url,
                headers,
                maybe_total,
                config,
                meta,
                sink,
                limiter,
                cancel,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_multi_range(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    total_size: u64,
    current_validator: Option<&str>,
    config: &TaskConfig,
    meta: DirectTaskMeta<'_>,
    store: &Arc<PersistenceStore>,
    sink: &Arc<dyn ProgressSink>,
    limiter: RateLimiter,
    cancel: &CancellationToken,
) -> Result<(), EngineError> {
    let expected_blocks_u64 = total_size.div_ceil(BLOCK_SIZE);
    let expected_blocks = u32::try_from(expected_blocks_u64).map_err(|_| {
        EngineError::InvalidPlan(format!("file size {total_size} exceeds maximum addressable blocks"))
    })?;

    let load_store = Arc::clone(store);
    let load_key = meta.bitmap_key.to_string();
    let (saved_bitmap, saved_validator) = tokio::task::spawn_blocking(move || {
        let bm = load_store.load_bitmap(&load_key)?;
        let val = load_store.load_resume_validator(&load_key)?;
        Ok::<_, EngineError>((bm, val))
    })
    .await
    .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

    // Fail closed if validator disappeared or mismatches (formally proven in TdmFormal.TaskLifecycle).
    let validator_matches = match (saved_validator.as_deref(), current_validator) {
        (Some(saved), Some(cur)) => saved == cur,
        (None, None) => true,
        _ => false,
    };

    let (resume, saved_words) = match saved_bitmap {
        Some((saved_blocks, words))
            if saved_blocks == expected_blocks && validator_matches && meta.part_path.exists() =>
        {
            (true, Some(words))
        }
        _ => (false, None),
    };

    if let Some(cur_val) = current_validator {
        let save_store = Arc::clone(store);
        let save_key = meta.bitmap_key.to_string();
        let cur_val_owned = cur_val.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            save_store.save_resume_validator(&save_key, &cur_val_owned)
        })
        .await;
    }

    let prep_path = meta.part_path.to_path_buf();
    tokio::task::spawn_blocking(move || prepare_part_file(&prep_path, Some(total_size), resume))
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

    let desired_workers = config.clamped_connections();
    let max_useful = (total_size.div_ceil(BLOCK_SIZE) as usize).max(1);
    let worker_count = desired_workers.min(max_useful);

    let sched = Arc::new(WorkStealingScheduler::new(
        total_size,
        worker_count,
        saved_words.as_deref(),
    ));

    if sched.bitmap.all_done() {
        return Ok(());
    }

    let active_workers = Arc::new(AtomicU16::new(0));
    let session_bytes = Arc::new(AtomicU64::new(0));
    let worker_cancel = cancel.child_token();

    let (err_tx, mut err_rx) = mpsc::channel::<EngineError>(worker_count);
    let mut handles = Vec::with_capacity(worker_count);

    for slot_idx in 0..worker_count {
        let client = client.clone();
        let url = url.clone();
        let headers = headers.clone();
        let part_path = meta.part_path.to_path_buf();
        let sched = Arc::clone(&sched);
        let active_workers = Arc::clone(&active_workers);
        let session_bytes = Arc::clone(&session_bytes);
        let limiter = limiter.clone();
        let token = worker_cancel.clone();
        let retry_limit = config.retry_limit;
        let err_tx = err_tx.clone();

        handles.push(tokio::spawn(async move {
            let res = worker_loop(
                slot_idx,
                &client,
                &url,
                &headers,
                &part_path,
                &sched,
                &active_workers,
                &session_bytes,
                &limiter,
                retry_limit,
                &token,
            )
            .await;

            if let Err(e) = res {
                let _ = err_tx.send(e).await;
                token.cancel();
            }
        }));
    }
    drop(err_tx);

    // Periodic checkpoint (300ms) + 30Hz UI progress snapshots.
    let reporter_sched = Arc::clone(&sched);
    let reporter_store = Arc::clone(store);
    let reporter_sink = Arc::clone(sink);
    let reporter_active = Arc::clone(&active_workers);
    let reporter_bytes = Arc::clone(&session_bytes);
    let reporter_cancel = worker_cancel.clone();
    let bitmap_key = meta.bitmap_key.to_string();
    let task_id = meta.task_id.clone();
    let title = meta.title.to_string();
    let filename = meta.filename.to_string();
    let output_path = meta.output_path.to_path_buf();

    let reporter_handle = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(33));
        let mut last_checkpoint = Instant::now();
        let mut last_speed_at = Instant::now();
        let mut last_bytes = 0u64;
        let mut smooth_speed = 0u64;

        loop {
            tokio::select! {
                _ = reporter_cancel.cancelled() => break,
                _ = tick.tick() => {
                    let now = Instant::now();
                    let cur_session_bytes = reporter_bytes.load(Ordering::Relaxed);
                    let dt = now.duration_since(last_speed_at).as_secs_f64();
                    if dt >= 0.25 {
                        let inst = ((cur_session_bytes.saturating_sub(last_bytes)) as f64 / dt) as u64;
                        smooth_speed = if smooth_speed == 0 {
                            inst
                        } else {
                            (smooth_speed * 3 + inst) / 4
                        };
                        last_bytes = cur_session_bytes;
                        last_speed_at = now;
                    }

                    let downloaded = reporter_sched.bitmap.completed_bytes(total_size);
                    let eta_secs = if smooth_speed > 0 && total_size > downloaded {
                        Some((total_size - downloaded) / smooth_speed)
                    } else {
                        None
                    };

                    reporter_sink.on_progress(ProgressSnapshot {
                        task_id: task_id.clone(),
                        title: title.clone(),
                        filename: filename.clone(),
                        status: TaskStatus::Downloading,
                        downloaded_bytes: downloaded,
                        total_bytes: Some(total_size),
                        speed_bps: smooth_speed,
                        eta_secs,
                        active_workers: reporter_active.load(Ordering::Relaxed),
                        buckets: reporter_sched.heatmap_buckets(),
                        output_path: Some(output_path.clone()),
                        error_message: None,
                    });

                    if now.duration_since(last_checkpoint) >= Duration::from_millis(1_000) {
                        let words = reporter_sched.bitmap.snapshot_words();
                        let st = Arc::clone(&reporter_store);
                        let key = bitmap_key.clone();
                        let total_b = reporter_sched.total_blocks;
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = st.save_bitmap(&key, total_b, &words);
                        })
                        .await;
                        last_checkpoint = now;
                    }
                }
            }
        }
    });

    for h in handles {
        let _ = h.await;
    }
    worker_cancel.cancel();
    let _ = reporter_handle.await;

    // Persist latest bitmap off async workers regardless of completion, pause, or failure.
    let words = sched.bitmap.snapshot_words();
    let final_store = Arc::clone(store);
    let final_key = meta.bitmap_key.to_string();
    let total_b = sched.total_blocks;
    tokio::task::spawn_blocking(move || final_store.save_bitmap(&final_key, total_b, &words))
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

    if cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }

    if let Some(err) = err_rx.recv().await {
        return Err(err);
    }

    if !sched.bitmap.all_done() {
        return Err(EngineError::Io(std::io::Error::other(
            "download workers exited before all blocks completed",
        )));
    }

    Ok(())
}

struct ActiveWorkerGuard<'a>(&'a AtomicU16);

impl<'a> ActiveWorkerGuard<'a> {
    fn acquire(counter: &'a AtomicU16) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for ActiveWorkerGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[allow(clippy::too_many_arguments)]
async fn worker_loop(
    slot_idx: usize,
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    part_path: &Path,
    sched: &WorkStealingScheduler,
    active_workers: &AtomicU16,
    session_bytes: &AtomicU64,
    limiter: &RateLimiter,
    retry_limit: u32,
    cancel: &CancellationToken,
) -> Result<(), EngineError> {
    let file: Arc<File> = Arc::new(open_worker_writer(part_path)?);
    let slot = sched.slot(slot_idx);
    let mut consecutive_errors = 0u32;

    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        let (cur_block, end_block) = slot.current_range();
        if cur_block >= end_block {
            if sched.acquire_work(slot_idx).is_none() {
                return Ok(());
            }
            continue;
        }

        let (start_byte, end_inclusive) = sched.range_bytes(cur_block, end_block);
        let range_val = format!("bytes={start_byte}-{end_inclusive}");

        let mut req_headers = headers.clone();
        req_headers.insert(
            reqwest::header::RANGE,
            reqwest::header::HeaderValue::from_str(&range_val).unwrap(),
        );

        let active_guard = ActiveWorkerGuard::acquire(active_workers);
        let resp_res = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(EngineError::Cancelled);
            }
            res = client.get(url.clone()).headers(req_headers).send() => res
        };

        let resp = match resp_res {
            Ok(r) => r,
            Err(e) => {
                drop(active_guard);
                consecutive_errors += 1;
                if consecutive_errors > retry_limit {
                    return Err(EngineError::Network(format!("request error: {e}")));
                }
                slot.set_retrying(true);
                let delay = compute_retry_delay(None, consecutive_errors);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
                slot.set_retrying(false);
                continue;
            }
        };

        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            consecutive_errors += 1;
            let delay = compute_retry_delay(Some(resp.headers()), consecutive_errors);
            drop(active_guard);
            if consecutive_errors > retry_limit {
                return Err(EngineError::HttpStatus {
                    status: status.as_u16(),
                    message: format!("exceeded retry limit ({status})"),
                });
            }
            slot.set_retrying(true);
            tokio::select! {
                _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
            slot.set_retrying(false);
            continue;
        }

        if status == StatusCode::OK {
            // Only accept 200 OK when reading from byte 0; otherwise writing byte 0 at a non-zero offset corrupts the file.
            if cur_block > 0 {
                return Err(EngineError::HttpStatus {
                    status: status.as_u16(),
                    message: "server ignored Range header and returned 200 OK for non-zero offset"
                        .to_string(),
                });
            }
        } else if status == StatusCode::PARTIAL_CONTENT {
            if let Some(cr) = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                && let Some(actual_start) = parse_content_range_start(cr)
                && actual_start != start_byte
            {
                return Err(EngineError::HttpStatus {
                    status: status.as_u16(),
                    message: format!(
                        "mismatched Content-Range start: expected {start_byte}, got {actual_start}"
                    ),
                });
            }
        } else {
            return Err(EngineError::HttpStatus {
                status: status.as_u16(),
                message: format!("unexpected HTTP status {status}"),
            });
        }

        slot.set_retrying(false);
        let mut stream = resp.bytes_stream();
        let mut expected_block = cur_block;
        let mut buf: Vec<u8> = Vec::with_capacity(BLOCK_SIZE as usize);
        let mut stream_err: Option<EngineError> = None;

        'stream: while let Some(next_chunk) = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(EngineError::Cancelled);
            }
            item = stream.next() => item
        } {
            let chunk = match next_chunk {
                Ok(c) => c,
                Err(e) => {
                    stream_err = Some(EngineError::Network(format!("stream read error: {e}")));
                    break 'stream;
                }
            };

            limiter.acquire(chunk.len(), cancel).await?;
            session_bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            let mut slice = chunk.as_ref();

            while !slice.is_empty() {
                if expected_block >= sched.total_blocks {
                    break 'stream;
                }
                let (b_start, b_end) = sched.block_byte_range(expected_block);
                let target_len = (b_end - b_start) as usize;
                let need = target_len.saturating_sub(buf.len());
                let take = need.min(slice.len());
                buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];

                if buf.len() == target_len {
                    // Atomically claim block right before writing; stops if stolen by a thief.
                    let Some(claimed) = slot.commit_current_block() else {
                        buf.clear();
                        break 'stream;
                    };
                    debug_assert_eq!(claimed, expected_block);

                    let write_buf = std::mem::replace(&mut buf, Vec::with_capacity(BLOCK_SIZE as usize));
                    let f = Arc::clone(&file);
                    tokio::task::spawn_blocking(move || write_all_at(&f, &write_buf, b_start))
                        .await
                        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;

                    sched.bitmap.mark_done(claimed);
                    consecutive_errors = 0;
                    expected_block += 1;

                    let (c_now, e_now) = slot.current_range();
                    if c_now >= e_now {
                        break 'stream;
                    }
                }
            }
        }

        drop(active_guard);

        // Treat clean premature EOF before the assigned range completed as a retryable error
        // to prevent unthrottled tight request loops on servers that truncate responses.
        if stream_err.is_none() {
            let (c_now, e_now) = slot.current_range();
            if c_now < e_now {
                stream_err = Some(EngineError::Network(format!(
                    "premature EOF at block {c_now}/{e_now}"
                )));
            }
        }

        if let Some(err) = stream_err {
            consecutive_errors += 1;
            if consecutive_errors > retry_limit {
                return Err(err);
            }
            slot.set_retrying(true);
            let delay = compute_retry_delay(None, consecutive_errors);
            tokio::select! {
                _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
            slot.set_retrying(false);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_single_stream(
    client: &Client,
    url: &Url,
    headers: &HeaderMap,
    expected_total: Option<u64>,
    config: &TaskConfig,
    meta: DirectTaskMeta<'_>,
    sink: &Arc<dyn ProgressSink>,
    limiter: RateLimiter,
    cancel: &CancellationToken,
) -> Result<u64, EngineError> {
    let mut attempt = 0u32;

    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        prepare_part_file(meta.part_path, expected_total, false)?;
        let file = Arc::new(open_worker_writer(meta.part_path)?);

        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
            r = client.get(url.clone()).headers(headers.clone()).send() => {
                match r {
                    Ok(resp) => resp,
                    Err(e) => {
                        attempt += 1;
                        if attempt > config.retry_limit {
                            return Err(EngineError::Network(format!("stream connect: {e}")));
                        }
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                            _ = tokio::time::sleep(compute_retry_delay(None, attempt)) => {}
                        }
                        continue;
                    }
                }
            }
        };

        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            let delay = compute_retry_delay(Some(resp.headers()), attempt);
            attempt += 1;
            if attempt > config.retry_limit {
                return Err(EngineError::HttpStatus {
                    status: status.as_u16(),
                    message: format!("single stream failed with {status}"),
                });
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
            continue;
        }
        if !status.is_success() {
            return Err(EngineError::HttpStatus {
                status: status.as_u16(),
                message: format!("HTTP {status}"),
            });
        }

        let total = expected_total.or_else(|| {
            resp.headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
        });

        let mut stream = resp.bytes_stream();
        let mut offset = 0u64;
        let mut last_emit = Instant::now();
        let mut last_emit_bytes = 0u64;
        let mut stream_failed = None;

        while let Some(item) = tokio::select! {
            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
            c = stream.next() => c
        } {
            match item {
                Ok(chunk) => {
                    limiter.acquire(chunk.len(), cancel).await?;
                    let bytes = chunk.to_vec();
                    let write_off = offset;
                    let f = Arc::clone(&file);
                    tokio::task::spawn_blocking(move || write_all_at(&f, &bytes, write_off))
                        .await
                        .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;
                    offset += chunk.len() as u64;

                    let now = Instant::now();
                    if now.duration_since(last_emit) >= Duration::from_millis(50) {
                        let dt = now.duration_since(last_emit).as_secs_f64();
                        let speed = ((offset - last_emit_bytes) as f64 / dt.max(0.01)) as u64;
                        let mut buckets = vec![BucketState::Pending as u8; 64];
                        if let Some(t) = total
                            && t > 0
                        {
                            let filled = ((offset as u128 * 64) / t as u128).min(64) as usize;
                            for b in buckets.iter_mut().take(filled) {
                                *b = BucketState::Done as u8;
                            }
                            if filled < 64 {
                                buckets[filled] = BucketState::Active as u8;
                            }
                        } else {
                            buckets[0] = BucketState::Active as u8;
                        }
                        sink.on_progress(ProgressSnapshot {
                            task_id: meta.task_id.clone(),
                            title: meta.title.to_string(),
                            filename: meta.filename.to_string(),
                            status: TaskStatus::Downloading,
                            downloaded_bytes: offset,
                            total_bytes: total,
                            speed_bps: speed,
                            eta_secs: total.and_then(|t| speed.checked_div(1).filter(|&s| s > 0).map(|s| t.saturating_sub(offset) / s)),
                            active_workers: 1,
                            buckets,
                            output_path: Some(meta.output_path.to_path_buf()),
                            error_message: None,
                        });
                        last_emit = now;
                        last_emit_bytes = offset;
                    }
                }
                Err(e) => {
                    stream_failed = Some(EngineError::Network(format!("stream read: {e}")));
                    break;
                }
            }
        }

        // Reject silent premature EOF when Content-Length / expected_total is known.
        if stream_failed.is_none()
            && let Some(expected) = total
            && offset != expected
        {
            stream_failed = Some(EngineError::Network(format!(
                "single stream premature EOF: received {offset} of {expected} bytes"
            )));
        }

        if let Some(err) = stream_failed {
            attempt += 1;
            if attempt > config.retry_limit {
                return Err(err);
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                _ = tokio::time::sleep(compute_retry_delay(None, attempt)) => {}
            }
            continue;
        }

        return Ok(offset);
    }
}
