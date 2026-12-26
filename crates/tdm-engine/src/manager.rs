use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tdm_core::{
    BucketState, DownloadPlan, EngineError, MediaSource, MediaStream, Muxer, ProgressSink,
    ProgressSnapshot, TaskConfig, TaskId, TaskRecord, TaskStatus,
};
use tokio::sync::{Mutex, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

const MAX_CONCURRENT_ACTIVE_TASKS: usize = 8;

use crate::direct_runner::{DirectTaskMeta, download_direct_to_part};
use crate::hls_runner::{SegmentedTaskMeta, download_segmented_to_part};
use crate::http_client::{build_http_client, to_header_map};
use crate::muxer::FfmpegMuxer;
use crate::persistence::PersistenceStore;
use crate::scheduler::BLOCK_SIZE;
use crate::sparse_file::{
    finalize_part_file, normalize_path_key, part_path_for, resolve_output_path_excluding,
    suffixed_part_path,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopReason {
    Pause,
    Cancel,
    Remove,
}

struct ActiveControl {
    cancel: CancellationToken,
    stop_reason: Arc<Mutex<Option<StopReason>>>,
    finished: Arc<AtomicBool>,
    done: Arc<Notify>,
}

/// High-level download coordinator owning persistence, active worker cancellation, and muxing.
pub struct DownloadEngine {
    store: Arc<PersistenceStore>,
    muxer: Arc<dyn Muxer>,
    ffmpeg_muxer: Option<Arc<FfmpegMuxer>>,
    active: Arc<Mutex<HashMap<TaskId, ActiveControl>>>,
    reserved_paths: Arc<std::sync::Mutex<HashSet<String>>>,
    task_semaphore: Arc<Semaphore>,
}

impl DownloadEngine {
    pub fn new(db_path: &Path, ffmpeg_path: Option<PathBuf>) -> Result<Self, EngineError> {
        let store = Arc::new(PersistenceStore::open(db_path)?);
        normalize_stale_tasks(&store)?;
        let reserved = collect_reserved_paths(&store)?;
        let ff = Arc::new(FfmpegMuxer::new(ffmpeg_path));
        let muxer: Arc<dyn Muxer> = ff.clone();
        Ok(Self {
            store,
            muxer,
            ffmpeg_muxer: Some(ff),
            active: Arc::new(Mutex::new(HashMap::new())),
            reserved_paths: Arc::new(std::sync::Mutex::new(reserved)),
            task_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_ACTIVE_TASKS)),
        })
    }

    pub fn with_muxer(db_path: &Path, muxer: Arc<dyn Muxer>) -> Result<Self, EngineError> {
        let store = Arc::new(PersistenceStore::open(db_path)?);
        normalize_stale_tasks(&store)?;
        let reserved = collect_reserved_paths(&store)?;
        Ok(Self {
            store,
            muxer,
            ffmpeg_muxer: None,
            active: Arc::new(Mutex::new(HashMap::new())),
            reserved_paths: Arc::new(std::sync::Mutex::new(reserved)),
            task_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_ACTIVE_TASKS)),
        })
    }

    pub fn set_ffmpeg_path(&self, path: Option<PathBuf>) {
        if let Some(ref ff) = self.ffmpeg_muxer {
            ff.set_explicit_path(path);
        }
    }

    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>, EngineError> {
        self.store.load_all_tasks()
    }

    pub async fn is_muxer_available(&self) -> bool {
        self.muxer.is_available().await
    }

    /// Creates a new task record and starts downloading asynchronously.
    pub async fn enqueue(
        &self,
        plan: DownloadPlan,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<TaskId, EngineError> {
        let (id, _) = self.enqueue_with_path(plan, sink).await?;
        Ok(id)
    }

    /// Creates a new task record, returning both its `TaskId` and resolved final `output_path`.
    pub async fn enqueue_with_path(
        &self,
        plan: DownloadPlan,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<(TaskId, PathBuf), EngineError> {
        let id = TaskId::new();
        let output_path = {
            let mut reserved = self.reserved_paths.lock().unwrap();
            let chosen = resolve_output_path_excluding(
                &plan.config().output_dir,
                plan.filename(),
                &reserved,
            );
            reserved.insert(normalize_path_key(&chosen));
            chosen
        };
        let ret_path = output_path.clone();
        let now = now_ms();

        let record = TaskRecord {
            id: id.clone(),
            plan,
            status: TaskStatus::Queued,
            downloaded_bytes: 0,
            total_bytes: None,
            created_at_ms: now,
            updated_at_ms: now,
            output_path,
            error_message: None,
        };

        let store_save = Arc::clone(&self.store);
        let rec_clone = record.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || store_save.save_task(&rec_clone))
            .await
            .map_err(|e| EngineError::Io(std::io::Error::other(e)))
            .and_then(|r| r)
        {
            self.reserved_paths
                .lock()
                .unwrap()
                .remove(&normalize_path_key(&ret_path));
            return Err(e);
        }
        self.spawn_task(record, sink).await?;
        Ok((id, ret_path))
    }

    /// Resumes an existing paused or failed task from persisted `redb` state & bitmap.
    pub async fn resume(
        &self,
        id: &TaskId,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<(), EngineError> {
        // Atomically reserve an active slot before awaiting DB I/O so concurrent `resume(id)` calls
        // can never spawn duplicate worker pools for the same task.
        let (cancel, stop_reason, finished, done) = {
            let mut guard = self.active.lock().await;
            if guard.contains_key(id) {
                return Ok(());
            }
            let cancel = CancellationToken::new();
            let stop_reason = Arc::new(Mutex::new(None));
            let finished = Arc::new(AtomicBool::new(false));
            let done = Arc::new(Notify::new());
            guard.insert(
                id.clone(),
                ActiveControl {
                    cancel: cancel.clone(),
                    stop_reason: Arc::clone(&stop_reason),
                    finished: Arc::clone(&finished),
                    done: Arc::clone(&done),
                },
            );
            (cancel, stop_reason, finished, done)
        };

        let store_load = Arc::clone(&self.store);
        let id_load = id.clone();
        let loaded = tokio::task::spawn_blocking(move || store_load.load_task(&id_load))
            .await
            .map_err(|e| EngineError::Io(std::io::Error::other(e)))
            .and_then(|r| r);

        let mut record = match loaded {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                self.active.lock().await.remove(id);
                finished.store(true, Ordering::Release);
                done.notify_waiters();
                return Err(EngineError::InvalidPlan(format!("unknown task id: {id}")));
            }
            Err(e) => {
                self.active.lock().await.remove(id);
                finished.store(true, Ordering::Release);
                done.notify_waiters();
                return Err(e);
            }
        };

        if record.status == TaskStatus::Completed {
            self.active.lock().await.remove(id);
            finished.store(true, Ordering::Release);
            done.notify_waiters();
            return Ok(());
        }

        record.status = TaskStatus::Queued;
        record.error_message = None;
        record.updated_at_ms = now_ms();
        let store_save = Arc::clone(&self.store);
        let rec_clone = record.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || store_save.save_task(&rec_clone))
            .await
            .map_err(|e| EngineError::Io(std::io::Error::other(e)))
            .and_then(|r| r)
        {
            self.active.lock().await.remove(id);
            finished.store(true, Ordering::Release);
            done.notify_waiters();
            return Err(e);
        }

        sink.on_progress(ProgressSnapshot {
            task_id: record.id.clone(),
            title: record.plan.title().to_string(),
            filename: record.plan.filename().to_string(),
            status: TaskStatus::Queued,
            downloaded_bytes: record.downloaded_bytes,
            total_bytes: record.total_bytes,
            speed_bps: 0,
            eta_secs: None,
            active_workers: 0,
            buckets: vec![BucketState::Pending as u8; 64],
            output_path: Some(record.output_path.clone()),
            error_message: None,
        });

        self.spawn_task_with_control(record, sink, cancel, stop_reason, finished, done);
        Ok(())
    }

    pub async fn pause(&self, id: &TaskId) -> Result<(), EngineError> {
        if let Some(ctrl) = self.active.lock().await.get(id) {
            *ctrl.stop_reason.lock().await = Some(StopReason::Pause);
            ctrl.cancel.cancel();
        } else if let Some(mut rec) = self.store.load_task(id)?
            && !rec.status.is_terminal()
        {
            rec.status = TaskStatus::Paused;
            rec.updated_at_ms = now_ms();
            let st = Arc::clone(&self.store);
            tokio::task::spawn_blocking(move || st.save_task(&rec))
                .await
                .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;
        }
        Ok(())
    }

    pub async fn cancel(&self, id: &TaskId) -> Result<(), EngineError> {
        if let Some(ctrl) = self.active.lock().await.get(id) {
            *ctrl.stop_reason.lock().await = Some(StopReason::Cancel);
            ctrl.cancel.cancel();
        } else if let Some(mut rec) = self.store.load_task(id)?
            && rec.status != TaskStatus::Completed
        {
            cleanup_part_files(&rec.output_path);
            let _ = self.store.delete_task_bitmaps(id);
            rec.status = TaskStatus::Cancelled;
            rec.updated_at_ms = now_ms();
            let st = Arc::clone(&self.store);
            tokio::task::spawn_blocking(move || st.save_task(&rec))
                .await
                .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;
        }
        Ok(())
    }

    /// Stops any active worker cleanly (waiting for Windows file handles to close),
    /// prevents task resurrection in `redb`/UI, and deletes files and persisted records.
    pub async fn remove(&self, id: &TaskId, delete_files: bool) -> Result<(), EngineError> {
        let wait_pair = {
            let active_guard = self.active.lock().await;
            if let Some(ctrl) = active_guard.get(id) {
                *ctrl.stop_reason.lock().await = Some(StopReason::Remove);
                ctrl.cancel.cancel();
                Some((Arc::clone(&ctrl.finished), Arc::clone(&ctrl.done)))
            } else {
                None
            }
        };

        if let Some((finished, done)) = wait_pair {
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                while !finished.load(Ordering::Acquire) {
                    done.notified().await;
                }
            })
            .await;
        }

        let st = Arc::clone(&self.store);
        let reserved = Arc::clone(&self.reserved_paths);
        let id_clone = id.clone();
        tokio::task::spawn_blocking(move || -> Result<(), EngineError> {
            if let Some(rec) = st.load_task(&id_clone)? {
                reserved
                    .lock()
                    .unwrap()
                    .remove(&normalize_path_key(&rec.output_path));
                if rec.status != TaskStatus::Completed {
                    cleanup_part_files(&rec.output_path);
                }
                if delete_files {
                    cleanup_part_files(&rec.output_path);
                    let _ = std::fs::remove_file(&rec.output_path);
                }
            }
            st.delete_task(&id_clone)
        })
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))?
    }

    /// Gracefully pauses all active tasks and awaits bitmap flush before process exit.
    pub async fn shutdown(&self) {
        let waiters: Vec<(Arc<AtomicBool>, Arc<Notify>)> = {
            let active_guard = self.active.lock().await;
            let mut list = Vec::with_capacity(active_guard.len());
            for ctrl in active_guard.values() {
                *ctrl.stop_reason.lock().await = Some(StopReason::Pause);
                ctrl.cancel.cancel();
                list.push((Arc::clone(&ctrl.finished), Arc::clone(&ctrl.done)));
            }
            list
        };

        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            for (finished, done) in waiters {
                while !finished.load(Ordering::Acquire) {
                    done.notified().await;
                }
            }
        })
        .await;
    }

    async fn spawn_task(
        &self,
        record: TaskRecord,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<(), EngineError> {
        let cancel = CancellationToken::new();
        let stop_reason = Arc::new(Mutex::new(None));
        let finished = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Notify::new());
        {
            let mut guard = self.active.lock().await;
            guard.insert(
                record.id.clone(),
                ActiveControl {
                    cancel: cancel.clone(),
                    stop_reason: Arc::clone(&stop_reason),
                    finished: Arc::clone(&finished),
                    done: Arc::clone(&done),
                },
            );
        }
        self.spawn_task_with_control(record, sink, cancel, stop_reason, finished, done);
        Ok(())
    }

    fn spawn_task_with_control(
        &self,
        mut record: TaskRecord,
        sink: Arc<dyn ProgressSink>,
        cancel: CancellationToken,
        stop_reason: Arc<Mutex<Option<StopReason>>>,
        finished: Arc<AtomicBool>,
        done: Arc<Notify>,
    ) {
        let store = Arc::clone(&self.store);
        let muxer = Arc::clone(&self.muxer);
        let ffmpeg_muxer = self.ffmpeg_muxer.clone();
        let active = Arc::clone(&self.active);
        let sem = Arc::clone(&self.task_semaphore);

        tokio::spawn(async move {
            let finish_guard = FinishSignal {
                finished: Arc::clone(&finished),
                done: Arc::clone(&done),
            };

            let _permit = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let reason = *stop_reason.lock().await;
                    active.lock().await.remove(&record.id);
                    if reason == Some(StopReason::Remove) {
                        drop(finish_guard);
                        return;
                    }
                    let final_status = match reason {
                        Some(StopReason::Cancel) => TaskStatus::Cancelled,
                        _ => TaskStatus::Paused,
                    };
                    if final_status == TaskStatus::Cancelled {
                        cleanup_part_files(&record.output_path);
                        let _ = store.delete_task_bitmaps(&record.id);
                    }
                    record.status = final_status;
                    record.updated_at_ms = now_ms();
                    let st = Arc::clone(&store);
                    let rec_save = record.clone();
                    let _ = tokio::task::spawn_blocking(move || st.save_task(&rec_save)).await;
                    sink.on_progress(ProgressSnapshot {
                        task_id: record.id.clone(),
                        title: record.plan.title().to_string(),
                        filename: record.plan.filename().to_string(),
                        status: final_status,
                        downloaded_bytes: record.downloaded_bytes,
                        total_bytes: record.total_bytes,
                        speed_bps: 0,
                        eta_secs: None,
                        active_workers: 0,
                        buckets: vec![BucketState::Pending as u8; 64],
                        output_path: Some(record.output_path.clone()),
                        error_message: None,
                    });
                    drop(finish_guard);
                    return;
                }
                permit = sem.acquire_owned() => match permit {
                    Ok(p) => p,
                    Err(_) => {
                        active.lock().await.remove(&record.id);
                        drop(finish_guard);
                        return;
                    }
                },
            };

            record.status = TaskStatus::Downloading;
            record.updated_at_ms = now_ms();
            {
                let st = Arc::clone(&store);
                let rec_save = record.clone();
                let _ = tokio::task::spawn_blocking(move || st.save_task(&rec_save)).await;
            }

            let res = execute_plan(&record, &store, &muxer, ffmpeg_muxer.as_ref(), &sink, &cancel).await;
            drop(_permit);

            let reason = *stop_reason.lock().await;
            active.lock().await.remove(&record.id);

            // If removed while running, suppress DB write-back and progress snapshots so the task never resurrects.
            if reason == Some(StopReason::Remove) {
                drop(finish_guard);
                return;
            }

            match res {
                Ok(total_bytes) => {
                    record.status = TaskStatus::Completed;
                    record.downloaded_bytes = total_bytes;
                    record.total_bytes = Some(total_bytes);
                    record.error_message = None;
                    record.updated_at_ms = now_ms();
                    {
                        let st = Arc::clone(&store);
                        let rec_save = record.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = st.save_task(&rec_save);
                            let _ = st.delete_task_bitmaps(&rec_save.id);
                        })
                        .await;
                    }

                    sink.on_progress(ProgressSnapshot {
                        task_id: record.id.clone(),
                        title: record.plan.title().to_string(),
                        filename: record.plan.filename().to_string(),
                        status: TaskStatus::Completed,
                        downloaded_bytes: total_bytes,
                        total_bytes: Some(total_bytes),
                        speed_bps: 0,
                        eta_secs: Some(0),
                        active_workers: 0,
                        buckets: vec![BucketState::Done as u8; 64],
                        output_path: Some(record.output_path.clone()),
                        error_message: None,
                    });
                }
                Err(EngineError::Cancelled) => {
                    let final_status = match reason {
                        Some(StopReason::Cancel) => TaskStatus::Cancelled,
                        _ => TaskStatus::Paused,
                    };
                    if final_status == TaskStatus::Cancelled {
                        cleanup_part_files(&record.output_path);
                        let st = Arc::clone(&store);
                        let rid = record.id.clone();
                        let _ = tokio::task::spawn_blocking(move || st.delete_task_bitmaps(&rid))
                            .await;
                    } else {
                        let st = Arc::clone(&store);
                        let mut rec_est = record.clone();
                        if let Ok(updated) = tokio::task::spawn_blocking(move || {
                            refresh_downloaded_estimate(&st, &mut rec_est);
                            rec_est
                        })
                        .await
                        {
                            record = updated;
                        }
                    }
                    record.status = final_status;
                    record.updated_at_ms = now_ms();
                    {
                        let st = Arc::clone(&store);
                        let rec_save = record.clone();
                        let _ = tokio::task::spawn_blocking(move || st.save_task(&rec_save)).await;
                    }

                    sink.on_progress(ProgressSnapshot {
                        task_id: record.id.clone(),
                        title: record.plan.title().to_string(),
                        filename: record.plan.filename().to_string(),
                        status: final_status,
                        downloaded_bytes: record.downloaded_bytes,
                        total_bytes: record.total_bytes,
                        speed_bps: 0,
                        eta_secs: None,
                        active_workers: 0,
                        buckets: vec![BucketState::Pending as u8; 64],
                        output_path: Some(record.output_path.clone()),
                        error_message: None,
                    });
                }
                Err(err) => {
                    {
                        let st = Arc::clone(&store);
                        let mut rec_est = record.clone();
                        if let Ok(updated) = tokio::task::spawn_blocking(move || {
                            refresh_downloaded_estimate(&st, &mut rec_est);
                            rec_est
                        })
                        .await
                        {
                            record = updated;
                        }
                    }
                    record.status = TaskStatus::Failed;
                    record.error_message = Some(err.to_string());
                    record.updated_at_ms = now_ms();
                    {
                        let st = Arc::clone(&store);
                        let rec_save = record.clone();
                        let _ = tokio::task::spawn_blocking(move || st.save_task(&rec_save)).await;
                    }

                    sink.on_progress(ProgressSnapshot {
                        task_id: record.id.clone(),
                        title: record.plan.title().to_string(),
                        filename: record.plan.filename().to_string(),
                        status: TaskStatus::Failed,
                        downloaded_bytes: record.downloaded_bytes,
                        total_bytes: record.total_bytes,
                        speed_bps: 0,
                        eta_secs: None,
                        active_workers: 0,
                        buckets: vec![BucketState::Retrying as u8; 64],
                        output_path: Some(record.output_path.clone()),
                        error_message: record.error_message.clone(),
                    });
                }
            }
            drop(finish_guard);
        });
    }
}

fn collect_reserved_paths(store: &PersistenceStore) -> Result<HashSet<String>, EngineError> {
    let mut set = HashSet::new();
    for rec in store.load_all_tasks()? {
        if rec.status != TaskStatus::Cancelled {
            set.insert(normalize_path_key(&rec.output_path));
        }
    }
    Ok(set)
}

struct FinishSignal {
    finished: Arc<AtomicBool>,
    done: Arc<Notify>,
}

impl Drop for FinishSignal {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        self.done.notify_waiters();
    }
}

/// Converts interrupted in-flight tasks left in `redb` after a crash/restart into `Paused`.
fn normalize_stale_tasks(store: &PersistenceStore) -> Result<(), EngineError> {
    for mut rec in store.load_all_tasks()? {
        if matches!(
            rec.status,
            TaskStatus::Queued | TaskStatus::Probing | TaskStatus::Downloading | TaskStatus::Muxing
        ) {
            rec.status = TaskStatus::Paused;
            refresh_downloaded_estimate(store, &mut rec);
            rec.updated_at_ms = now_ms();
            store.save_task(&rec)?;
        }
    }
    Ok(())
}

fn refresh_downloaded_estimate(store: &PersistenceStore, rec: &mut TaskRecord) {
    let mut est_done = 0u64;
    let mut est_total = 0u64;
    for suffix in ["single", "video", "audio"] {
        let key = format!("{}:{suffix}", rec.id.0);
        if let Ok(Some((total_blocks, words))) = store.load_bitmap(&key) {
            let done_blocks: u64 = words.iter().map(|w| w.count_ones() as u64).sum();
            est_done = est_done.saturating_add(done_blocks.saturating_mul(BLOCK_SIZE));
            est_total = est_total.saturating_add((total_blocks as u64).saturating_mul(BLOCK_SIZE));
        }
    }
    if est_done > 0 {
        rec.downloaded_bytes = match rec.total_bytes {
            Some(tot) if tot > 0 => est_done.min(tot),
            _ => est_done,
        };
    }
    if rec.total_bytes.is_none() && est_total > 0 {
        rec.total_bytes = Some(est_total);
    }
}

fn cleanup_part_files(output_path: &Path) {
    let _ = std::fs::remove_file(part_path_for(output_path));
    let _ = std::fs::remove_file(suffixed_part_path(output_path, ".video.tdm.part"));
    let _ = std::fs::remove_file(suffixed_part_path(output_path, ".audio.tdm.part"));
    let _ = std::fs::remove_file(suffixed_part_path(output_path, ".video.tdm.done"));
    let _ = std::fs::remove_file(suffixed_part_path(output_path, ".audio.tdm.done"));
}

async fn execute_plan(
    record: &TaskRecord,
    store: &Arc<PersistenceStore>,
    muxer: &Arc<dyn Muxer>,
    ffmpeg_muxer: Option<&Arc<FfmpegMuxer>>,
    sink: &Arc<dyn ProgressSink>,
    cancel: &CancellationToken,
) -> Result<u64, EngineError> {
    match &record.plan {
        DownloadPlan::SingleFile {
            title,
            filename,
            stream,
            config,
        } => {
            let part_path = part_path_for(&record.output_path);
            let bitmap_key = format!("{}:single", record.id.0);
            let size = download_stream_to_part(
                &record.id,
                &bitmap_key,
                title,
                filename,
                stream,
                config,
                &record.output_path,
                &part_path,
                store,
                sink,
                cancel,
            )
            .await?;

            let p_part = part_path.clone();
            let p_out = record.output_path.clone();
            tokio::task::spawn_blocking(move || finalize_part_file(&p_part, &p_out, Some(size)))
                .await
                .map_err(|e| EngineError::Io(std::io::Error::other(e)))??;
            Ok(size)
        }
        DownloadPlan::SplitDash {
            title,
            filename,
            video,
            audio,
            target_container,
            config,
        } => {
            let video_part = suffixed_part_path(&record.output_path, ".video.tdm.part");
            let audio_part = suffixed_part_path(&record.output_path, ".audio.tdm.part");
            let video_done = suffixed_part_path(&record.output_path, ".video.tdm.done");
            let audio_done = suffixed_part_path(&record.output_path, ".audio.tdm.done");
            let video_key = format!("{}:video", record.id.0);
            let audio_key = format!("{}:audio", record.id.0);

            let v_bytes = if video_done.is_file() && video_part.is_file() {
                std::fs::metadata(&video_part)?.len()
            } else {
                let bytes = download_stream_to_part(
                    &record.id,
                    &video_key,
                    title,
                    filename,
                    video,
                    config,
                    &record.output_path,
                    &video_part,
                    store,
                    sink,
                    cancel,
                )
                .await?;
                let _ = std::fs::write(&video_done, b"ok");
                bytes
            };

            let a_bytes = if audio_done.is_file() && audio_part.is_file() {
                std::fs::metadata(&audio_part)?.len()
            } else {
                let bytes = download_stream_to_part(
                    &record.id,
                    &audio_key,
                    title,
                    filename,
                    audio,
                    config,
                    &record.output_path,
                    &audio_part,
                    store,
                    sink,
                    cancel,
                )
                .await?;
                let _ = std::fs::write(&audio_done, b"ok");
                bytes
            };

            sink.on_progress(ProgressSnapshot {
                task_id: record.id.clone(),
                title: title.clone(),
                filename: filename.clone(),
                status: TaskStatus::Muxing,
                downloaded_bytes: v_bytes + a_bytes,
                total_bytes: Some(v_bytes + a_bytes),
                speed_bps: 0,
                eta_secs: Some(0),
                active_workers: 0,
                buckets: vec![BucketState::Done as u8; 64],
                output_path: Some(record.output_path.clone()),
                error_message: None,
            });

            if let Some(ff) = ffmpeg_muxer {
                ff.mux_cancellable(
                    &video_part,
                    &audio_part,
                    &record.output_path,
                    target_container,
                    cancel,
                )
                .await?;
            } else {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    r = muxer.mux(&video_part, &audio_part, &record.output_path, target_container) => r?,
                }
            }

            let _ = std::fs::remove_file(&video_part);
            let _ = std::fs::remove_file(&audio_part);
            let _ = std::fs::remove_file(&video_done);
            let _ = std::fs::remove_file(&audio_done);

            let final_size = std::fs::metadata(&record.output_path)
                .map(|m| m.len())
                .unwrap_or(v_bytes + a_bytes);
            Ok(final_size)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_stream_to_part(
    task_id: &TaskId,
    bitmap_key: &str,
    title: &str,
    filename: &str,
    stream: &MediaStream,
    config: &TaskConfig,
    output_path: &Path,
    part_path: &Path,
    store: &Arc<PersistenceStore>,
    sink: &Arc<dyn ProgressSink>,
    cancel: &CancellationToken,
) -> Result<u64, EngineError> {
    let client = build_http_client(config.proxy.as_deref())?;
    let headers = to_header_map(&stream.headers);

    match &stream.source {
        MediaSource::Direct {
            url,
            expected_size,
            accept_ranges,
        } => {
            download_direct_to_part(
                &client,
                url,
                &headers,
                *expected_size,
                *accept_ranges,
                config,
                DirectTaskMeta {
                    task_id,
                    bitmap_key,
                    title,
                    filename,
                    output_path,
                    part_path,
                },
                store,
                sink,
                cancel,
            )
            .await
        }
        MediaSource::Segmented {
            init_segment,
            segments,
            ..
        } => {
            download_segmented_to_part(
                &client,
                &headers,
                init_segment.as_ref(),
                segments,
                config,
                SegmentedTaskMeta {
                    task_id,
                    title,
                    filename,
                    output_path,
                    part_path,
                },
                sink,
                cancel,
            )
            .await
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
