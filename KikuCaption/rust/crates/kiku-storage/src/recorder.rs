//! Live persistence pipeline: final segments → bounded queue → SQLite (committed per row) →
//! debounced re-export of the readable files. Finals are never silently dropped (the bounded queue
//! applies back-pressure); write failures and low disk are surfaced through events.

use crate::{
    disk, ensure_within_root, Exporter, StorageError, StorageOptions, TranscriptStore,
};
use kiku_core::time::{now_local, Instant};
use kiku_core::{stored_state, MeetingSession, TranscriptSegment, TranscriptStatus};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum RecorderEvent {
    SavedFinal { count: u64 },
    StorageFailed { message: String },
    DiskLow,
}

type Sink = Arc<dyn Fn(RecorderEvent) + Send + Sync>;

struct Shared {
    store: Arc<TranscriptStore>,
    exporter: Arc<Exporter>,
    options: StorageOptions,
    sink: Sink,
    session_id: Uuid,
    output_directory: PathBuf,
    output_root: PathBuf,
    accepting: AtomicBool,
    disk_full: AtomicBool,
    dirty: AtomicBool,
    stop: AtomicBool,
    saved: AtomicU64,
    last_write: Mutex<std::time::Instant>,
    last_saved_at: Mutex<Option<Instant>>,
    error: Mutex<Option<String>>,
}

struct Running {
    shared: Arc<Shared>,
    tx: SyncSender<Write>,
    seen: Mutex<HashSet<Uuid>>,
    writer: JoinHandle<()>,
    exporter: JoinHandle<()>,
}

pub struct SessionRecorder {
    store: Arc<TranscriptStore>,
    exporter: Arc<Exporter>,
    options: StorageOptions,
    running: Mutex<Option<Running>>,
}

impl SessionRecorder {
    pub fn new(store: Arc<TranscriptStore>, exporter: Arc<Exporter>, options: StorageOptions) -> Self {
        Self { store, exporter, options, running: Mutex::new(None) }
    }

    pub fn is_running(&self) -> bool {
        self.lock().is_some()
    }

    pub fn saved_final_count(&self) -> u64 {
        self.lock().as_ref().map_or(0, |r| r.shared.saved.load(Ordering::Relaxed))
    }

    pub fn last_saved_at(&self) -> Option<Instant> {
        self.lock().as_ref().and_then(|r| *r.shared.last_saved_at.lock().unwrap())
    }

    pub fn storage_error(&self) -> Option<String> {
        self.lock().as_ref().and_then(|r| r.shared.error.lock().unwrap().clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn start_session(
        &self,
        session: &MeetingSession,
        sink: impl Fn(RecorderEvent) + Send + Sync + 'static,
    ) -> Result<(), StorageError> {
        let mut guard = self.lock();
        if guard.is_some() {
            return Err(StorageError::msg("already_running", "已有活动会话在保存中。"));
        }
        let output_root = self.options.resolve_output_root();
        std::fs::create_dir_all(&output_root)?;
        if !disk::has_at_least_gb(&output_root, self.options.minimum_free_space_gb) {
            return Err(StorageError::msg(
                "insufficient_disk",
                format!(
                    "磁盘可用空间不足（需 ≥ {} GB，当前 {:.1} GB）。",
                    self.options.minimum_free_space_gb,
                    disk::free_gb(&output_root)
                ),
            ));
        }
        let output_directory = PathBuf::from(&session.output_directory);
        ensure_within_root(&output_root, &output_directory)?;
        std::fs::create_dir_all(&output_directory)?;
        self.store.initialize()?;
        self.store.create_session(session)?;
        // Files (incl. session.json) exist from the first second.
        self.exporter.export(&self.store, session.id, &output_directory)?;

        let shared = Arc::new(Shared {
            store: self.store.clone(),
            exporter: self.exporter.clone(),
            options: self.options.clone(),
            sink: Arc::new(sink),
            session_id: session.id,
            output_directory,
            output_root,
            accepting: AtomicBool::new(true),
            disk_full: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            saved: AtomicU64::new(0),
            last_write: Mutex::new(std::time::Instant::now()),
            last_saved_at: Mutex::new(None),
            error: Mutex::new(None),
        });
        let (tx, rx) = sync_channel(self.options.queue_capacity.max(1));
        let w = shared.clone();
        let writer = std::thread::Builder::new()
            .name("kiku-storage-writer".into())
            .spawn(move || writer_loop(&w, rx))?;
        let e = shared.clone();
        let exporter = std::thread::Builder::new()
            .name("kiku-storage-export".into())
            .spawn(move || export_loop(&e))?;
        *guard = Some(Running { shared, tx, seen: Mutex::new(HashSet::new()), writer, exporter });
        Ok(())
    }

    pub fn set_recording_path(&self, path: &str) -> Result<(), StorageError> {
        let guard = self.lock();
        let r = guard.as_ref().ok_or_else(|| StorageError::msg("not_running", "没有活动的保存会话。"))?;
        self.store.set_recording_path(r.shared.session_id, path)?;
        r.shared.dirty.store(true, Ordering::Release);
        Ok(())
    }

    /// Queues a final segment (or one that arrives already translated, e.g. push-to-talk
    /// interpretation lines). Partials are ignored; duplicate ids are dropped. Blocks while the
    /// bounded queue is full.
    pub fn record_final(&self, segment: TranscriptSegment) -> Result<(), StorageError> {
        let tx = {
            let guard = self.lock();
            let r = guard.as_ref().ok_or_else(|| StorageError::msg("not_running", "没有活动的保存会话。"))?;
            if !matches!(segment.status, TranscriptStatus::Final | TranscriptStatus::Translated) {
                return Ok(());
            }
            if !r.shared.accepting.load(Ordering::Acquire) {
                return Err(StorageError::msg("not_accepting", "存储已停止接收字幕（磁盘不足或写入错误）。"));
            }
            if !r.seen.lock().unwrap().insert(segment.id) {
                return Ok(());
            }
            r.tx.clone()
        };
        tx.send(Write::Final(segment)).map_err(|_| StorageError::msg("not_running", "没有活动的保存会话。"))
    }

    /// Queues new text and end for a line recorded before (a fragment joined to it). Written after
    /// that line, in order.
    pub fn extend_final(&self, id: Uuid, text: &str, end: Duration) -> Result<(), StorageError> {
        let tx = {
            let guard = self.lock();
            let r = guard.as_ref().ok_or_else(|| StorageError::msg("not_running", "没有活动的保存会话。"))?;
            if !r.shared.accepting.load(Ordering::Acquire) {
                return Err(StorageError::msg("not_accepting", "存储已停止接收字幕（磁盘不足或写入错误）。"));
            }
            r.tx.clone()
        };
        tx.send(Write::Extend { id, text: text.to_string(), end }).map_err(|_| StorageError::msg("not_running", "没有活动的保存会话。"))
    }

    /// Drains the queue, marks the session ended and writes the final files.
    pub fn stop_session(&self, ended_at: Instant) {
        let Some(r) = self.lock().take() else { return };
        let Running { shared, tx, writer, exporter, .. } = r;
        drop(tx);
        let _ = writer.join();
        let result = (|| -> Result<(), StorageError> {
            if shared.disk_full.load(Ordering::Acquire) {
                shared.store.set_session_state(shared.session_id, stored_state::STOPPED_DISK_FULL, Some(ended_at))?;
            } else {
                shared.store.complete_session(shared.session_id, ended_at)?;
            }
            shared.exporter.export(&shared.store, shared.session_id, &shared.output_directory)
        })();
        if let Err(e) = result {
            tracing::error!(error = %e, "failed to finalize session");
            fail(&shared, e.to_string());
        }
        shared.stop.store(true, Ordering::Release);
        let _ = exporter.join();
    }
}

impl Drop for SessionRecorder {
    fn drop(&mut self) {
        self.stop_session(now_local());
    }
}

fn fail(shared: &Shared, message: String) {
    *shared.error.lock().unwrap() = Some(message.clone());
    (shared.sink)(RecorderEvent::StorageFailed { message });
}

/// What the writer thread does, in arrival order.
enum Write {
    Final(TranscriptSegment),
    /// A fragment joined to a line already queued (`kiku_core::fragment`).
    Extend { id: Uuid, text: String, end: Duration },
}

fn writer_loop(shared: &Shared, rx: Receiver<Write>) {
    for write in rx {
        let segment = match write {
            Write::Final(segment) => segment,
            Write::Extend { id, text, end } => {
                match shared.store.extend_segment(id, &text, end) {
                    Ok(_) => {
                        *shared.last_write.lock().unwrap() = std::time::Instant::now();
                        shared.dirty.store(true, Ordering::Release);
                    }
                    Err(e) => tracing::warn!(error = %e, segment = %id, "failed to extend a saved line"),
                }
                continue;
            }
        };
        match shared.store.upsert_segment(&segment) {
            Ok(()) => {
                let count = shared.saved.fetch_add(1, Ordering::AcqRel) + 1;
                *shared.last_saved_at.lock().unwrap() = Some(now_local());
                *shared.last_write.lock().unwrap() = std::time::Instant::now();
                shared.dirty.store(true, Ordering::Release);
                (shared.sink)(RecorderEvent::SavedFinal { count });
            }
            Err(e) => {
                // Never fake success: stop accepting and surface the failure.
                shared.accepting.store(false, Ordering::Release);
                tracing::error!(error = %e, segment = %segment.id, "failed to persist final segment");
                fail(shared, e.to_string());
            }
        }
    }
}

fn export_loop(shared: &Shared) {
    let tick = Duration::from_millis(500);
    while !shared.stop.load(Ordering::Acquire) {
        std::thread::sleep(tick);
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        if shared.accepting.load(Ordering::Acquire)
            && !disk::has_at_least_gb(&shared.output_root, shared.options.minimum_free_space_gb)
        {
            shared.disk_full.store(true, Ordering::Release);
            shared.accepting.store(false, Ordering::Release);
            *shared.error.lock().unwrap() = Some("磁盘空间不足，已安全停止接收新字幕。".into());
            tracing::warn!("low disk space; stopping intake");
            if let Err(e) = shared.store.set_session_state(shared.session_id, stored_state::STOPPED_DISK_FULL, None) {
                tracing::warn!(error = %e, "failed to mark disk-full state");
            }
            (shared.sink)(RecorderEvent::DiskLow);
        }
        let quiet = shared.last_write.lock().unwrap().elapsed() >= Duration::from_millis(shared.options.export_debounce_ms);
        if quiet && shared.dirty.swap(false, Ordering::AcqRel)
            && let Err(e) = shared.exporter.export(&shared.store, shared.session_id, &shared.output_directory) {
                tracing::error!(error = %e, "failed to export session files");
                fail(shared, e.to_string());
            }
    }
}
