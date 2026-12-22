use crate::db::{
    constant_time_eq, now_iso, sha256_hex, Database, ExportCasAnnounce, ExportCasOutcome,
    StagedBlobBatch, UpdateMetaOutcome,
};
use crate::models::{
    BatchAction, DeviceRecord, RealtimeEvent, TransferItem, TransferSnapshotRef, INLINE_TEXT_LIMIT,
};
use crate::win_shell::{recycle_exports, LocalCleanup};
use image::ImageReader;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;
use uuid::Uuid;

const HEIF_BRANDS: &[&[u8; 4]] = &[
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"mif1", b"msf1",
];

pub const OUTBOX_MIRROR_SUBDIR: &str = "发往手机";

struct RecentTextEntry {
    direction: String,
    sha256: String,
    custom_title: Option<String>,
    created: std::time::Instant,
    created_at_iso: String,
    id: String,
}

static NEXT_ROLLBACK_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct UnpersistedRollbackItem {
    seq: u64,
    op_seq: i64,
    export_path: String,
    expected_parent: String,
    expected_size: i64,
    expected_sha256: String,
    expected_file_id: Option<String>,
}

type UnpersistedRollbackQueue =
    Arc<std::sync::Mutex<(Vec<UnpersistedRollbackItem>, Option<tokio::task::JoinHandle<()>>)>>;

pub type PostInsertBarrier =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostCommitExportOutcome {
    Active(Option<String>),
    RecordInvalidated,
}

#[derive(Clone)]
pub struct TransferEngine {
    pub db: Arc<Database>,
    blob_commit: Arc<tokio::sync::Mutex<()>>,
    mirror_commit_gate: Arc<std::sync::Mutex<()>>,
    migration_gen: Arc<AtomicU64>,
    recent_texts: Arc<std::sync::Mutex<Vec<RecentTextEntry>>>,
    startup_gc_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    unpersisted_rollbacks: UnpersistedRollbackQueue,
    post_insert_barrier: Option<PostInsertBarrier>,
    pre_export_cas_barrier: Option<PostInsertBarrier>,
    pub events: broadcast::Sender<RealtimeEvent>,
    pub on_inbound_hooks: Option<Arc<dyn Fn(TransferItem) + Send + Sync>>,
}

#[derive(Debug, Clone)]
pub enum IngestError {
    EmptyPayload(String),
    SizeMismatch { expected: u64, actual: u64 },
    Sha256Mismatch,
    IdConflict,
    InvalidMetadata(String),
    Storage(String),
}

impl std::fmt::Display for IngestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyPayload(msg) => f.write_str(msg),
            Self::SizeMismatch { expected, actual } => {
                write!(f, "文件大小不匹配：期望 {expected} 字节，实际接收 {actual} 字节")
            }
            Self::Sha256Mismatch => f.write_str("文件 SHA-256 完整性校验失败，请重试"),
            Self::IdConflict => f.write_str("conflict: 相同传输 ID 对应了不同的文件内容"),
            Self::InvalidMetadata(msg) => f.write_str(msg),
            Self::Storage(msg) => f.write_str(msg),
        }
    }
}

impl From<String> for IngestError {
    fn from(s: String) -> Self {
        Self::Storage(s)
    }
}

pub struct IngestMeta {
    pub requested_id: Option<String>,
    pub direction: String,
    pub original_name: Option<String>,
    pub content_type_hint: Option<String>,
    pub expected_sha256: Option<String>,
    pub expected_size: Option<u64>,
    pub device: Option<DeviceRecord>,
    pub channel: String,
    pub preview_bytes: Option<Vec<u8>>,
}

pub fn is_heif_magic(head: &[u8]) -> bool {
    if head.len() < 16 || &head[4..8] != b"ftyp" {
        return false;
    }
    let major: &[u8; 4] = head[8..12].try_into().unwrap_or(b"    ");
    if HEIF_BRANDS.contains(&major) {
        return true;
    }
    let box_len = u32::from_be_bytes(head[0..4].try_into().unwrap_or([0; 4])) as usize;
    let end = box_len.min(head.len());
    let mut pos = 16;
    while pos + 4 <= end {
        let compat: &[u8; 4] = head[pos..pos + 4].try_into().unwrap_or(b"    ");
        if HEIF_BRANDS.contains(&compat) {
            return true;
        }
        pos += 4;
    }
    false
}

pub fn sanitize_filename(raw: &str, fallback_stem: &str, fallback_ext: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect::<String>();

    let trimmed = base.trim_matches(|c| c == '.' || c == ' ').to_string();
    let candidate = if trimmed.is_empty() {
        if fallback_ext.is_empty() {
            fallback_stem.to_string()
        } else {
            format!("{fallback_stem}.{fallback_ext}")
        }
    } else {
        trimmed
    };

    // Guard Windows reserved device names
    let stem_upper = candidate
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let reserved = matches!(
        stem_upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    if reserved {
        format!("_{candidate}")
    } else {
        candidate
    }
}

pub fn sniff_format_and_kind(
    name: &str,
    mime_hint: Option<&str>,
    head: &[u8],
) -> (String, String, &'static str) {
    // Returns (kind, mime_type, inferred_ext)
    if is_heif_magic(head) {
        return ("image".into(), "image/heic".into(), "heic");
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ("image".into(), "image/png".into(), "png");
    }
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return ("image".into(), "image/jpeg".into(), "jpg");
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return ("image".into(), "image/gif".into(), "gif");
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return ("image".into(), "image/webp".into(), "webp");
    }
    if head.starts_with(b"%PDF-") {
        return ("pdf".into(), "application/pdf".into(), "pdf");
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        let brand = &head[8..12];
        if brand == b"qt  " {
            return ("video".into(), "video/quicktime".into(), "mov");
        }
        if brand == b"M4A " {
            return ("audio".into(), "audio/mp4".into(), "m4a");
        }
        return ("video".into(), "video/mp4".into(), "mp4");
    }

    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let guessed_mime = mime_hint
        .filter(|m| !m.is_empty() && *m != "application/octet-stream")
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            mime_guess::from_ext(&ext)
                .first_or_octet_stream()
                .essence_str()
                .to_string()
        });

    let kind = match ext.as_str() {
        "heic" | "heif" | "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" => "image",
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" => "video",
        "mp3" | "m4a" | "wav" | "aac" | "flac" | "ogg" => "audio",
        "pdf" => "pdf",
        "txt" | "md" | "markdown" | "log" | "rtf" => "text",
        "json" | "csv" | "tsv" | "xml" | "yaml" | "yml" | "toml" | "ini" | "py" | "js" | "ts"
        | "tsx" | "jsx" | "rs" | "go" | "java" | "c" | "cpp" | "h" | "cs" | "html" | "css"
        | "sql" | "sh" | "ps1" => "code",
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" => "archive",
        _ => {
            if guessed_mime.starts_with("image/") {
                "image"
            } else if guessed_mime.starts_with("video/") {
                "video"
            } else if guessed_mime.starts_with("audio/") {
                "audio"
            } else if guessed_mime == "application/pdf" {
                "pdf"
            } else if guessed_mime.starts_with("text/") {
                "text"
            } else if !head.is_empty() && std::str::from_utf8(head).is_ok() && !head.contains(&0) {
                "text"
            } else {
                "other"
            }
        }
    };

    (kind.into(), guessed_mime, "bin")
}

struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    fn disarm(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub(crate) fn validate_explicit_transfer_id(raw: Option<&str>) -> Result<Option<String>, IngestError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        Ok(Some(s.to_string()))
    } else {
        Err(IngestError::InvalidMetadata(
            "传输 ID 格式无效（仅允许字母、数字、-、_、. 且不超过 128 字符）".into(),
        ))
    }
}

pub(crate) fn validate_expected_sha256_hex(raw: Option<&str>) -> Result<Option<String>, IngestError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(Some(s.to_ascii_lowercase()))
    } else {
        Err(IngestError::InvalidMetadata("SHA-256 校验值格式无效".into()))
    }
}

fn is_cross_device_err(e: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        e.raw_os_error() == Some(17)
    }
    #[cfg(not(windows))]
    {
        e.raw_os_error() == Some(18)
    }
}

impl TransferEngine {
    pub fn new(
        db: Arc<Database>,
        events: broadcast::Sender<RealtimeEvent>,
        on_inbound_hooks: Option<Arc<dyn Fn(TransferItem) + Send + Sync>>,
    ) -> Self {
        let rt_handle = tokio::runtime::Handle::try_current().ok();
        Self::new_with_runtime(db, events, on_inbound_hooks, rt_handle)
    }

    pub fn new_with_runtime(
        db: Arc<Database>,
        events: broadcast::Sender<RealtimeEvent>,
        on_inbound_hooks: Option<Arc<dyn Fn(TransferItem) + Send + Sync>>,
        rt_handle: Option<tokio::runtime::Handle>,
    ) -> Self {
        let _ = std::fs::create_dir_all(db.data_dir.join("staging"));
        let _ = std::fs::create_dir_all(db.data_dir.join("previews"));
        let _ = std::fs::create_dir_all(db.data_dir.join("blobs"));
        let blob_commit = Arc::new(tokio::sync::Mutex::new(()));
        // Consume startup maintenance flags ONLY when we have an active Tokio handle ready to schedule them!
        let startup_task = if let Some(handle) = rt_handle {
            let (need_blobs, need_mirrors) = db.take_startup_maintenance();
            if need_blobs || need_mirrors {
                let db_bg = db.clone();
                let commit_bg = blob_commit.clone();
                Some(handle.spawn(async move {
                    if need_blobs {
                        let first = {
                            let _g = commit_bg.lock().await;
                            db_bg.stage_pending_blobs_for_unlink(0, 64)
                        };
                        Self::drain_pending_blob_batches(&db_bg, &commit_bg, first).await;
                    }
                    if need_mirrors {
                        let _ = tokio::task::spawn_blocking(move || {
                            db_bg.flush_pending_mirrors();
                        })
                        .await;
                    }
                }))
            } else {
                None
            }
        } else {
            None
        };
        Self {
            db,
            blob_commit,
            mirror_commit_gate: Arc::new(std::sync::Mutex::new(())),
            migration_gen: Arc::new(AtomicU64::new(0)),
            recent_texts: Arc::new(std::sync::Mutex::new(Vec::new())),
            startup_gc_task: Arc::new(std::sync::Mutex::new(startup_task)),
            unpersisted_rollbacks: Arc::new(std::sync::Mutex::new((Vec::new(), None))),
            post_insert_barrier: None,
            pre_export_cas_barrier: None,
            events,
            on_inbound_hooks,
        }
    }

    pub fn set_post_insert_barrier(&mut self, barrier: Option<PostInsertBarrier>) {
        self.post_insert_barrier = barrier;
    }

    pub fn set_pre_export_cas_barrier(&mut self, barrier: Option<PostInsertBarrier>) {
        self.pre_export_cas_barrier = barrier;
    }

    pub fn abort_background_tasks(&self) {
        if let Ok(mut g) = self.startup_gc_task.lock() {
            if let Some(handle) = g.take() {
                handle.abort();
            }
        }
        if let Ok(mut state) = self.unpersisted_rollbacks.lock() {
            state.0.clear();
            if let Some(handle) = state.1.take() {
                handle.abort();
            }
        }
    }

    fn enqueue_unpersisted_rollback_worker(&self, entry: UnpersistedRollbackItem) {
        let queue_arc = self.unpersisted_rollbacks.clone();
        let db_arc = self.db.clone();
        let mut guard = queue_arc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.0.iter_mut().find(|x| {
            x.export_path == entry.export_path
                && x.expected_file_id == entry.expected_file_id
                && x.expected_sha256 == entry.expected_sha256
                && x.expected_size == entry.expected_size
                && x.expected_parent == entry.expected_parent
        }) {
            existing.op_seq = existing.op_seq.max(entry.op_seq);
            existing.seq = entry.seq;
        } else {
            guard.0.push(entry);
        }
        let worker_alive = guard.1.as_ref().is_some_and(|h| !h.is_finished());
        if worker_alive {
            return;
        }
        let queue_for_task = queue_arc.clone();
        let handle = tokio::spawn(async move {
            let mut delay_ms = 50_u64;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                let snapshot: Vec<UnpersistedRollbackItem> = {
                    let g = queue_for_task.lock().unwrap_or_else(|e| e.into_inner());
                    g.0.clone()
                };
                if snapshot.is_empty() {
                    let mut g = queue_for_task.lock().unwrap_or_else(|e| e.into_inner());
                    if g.0.is_empty() {
                        g.1 = None;
                        return;
                    }
                    continue;
                }
                let mut resolved_entries: Vec<(String, u64)> = Vec::new();
                let mut persisted_any = false;
                for item in snapshot {
                    let p_buf = PathBuf::from(&item.export_path);
                    let par_buf = PathBuf::from(&item.expected_parent);
                    let sz = item.expected_size;
                    let sha_c = item.expected_sha256.clone();
                    let fid_c = item.expected_file_id.clone();
                    let del_res = tokio::task::spawn_blocking(move || {
                        crate::win_shell::delete_verified_in_parent_single_handle(
                            &p_buf,
                            Some(&par_buf),
                            Some(sz),
                            Some(&sha_c),
                            fid_c.as_deref(),
                        )
                    })
                    .await
                    .unwrap_or(crate::win_shell::MirrorCleanupResult::RetryLater);
                    if del_res == crate::win_shell::MirrorCleanupResult::Dequeue {
                        resolved_entries.push((item.export_path, item.seq));
                        continue;
                    }
                    match db_arc.enqueue_pending_export_rollback_if_absent_or_same(
                        &item.export_path,
                        &item.expected_parent,
                        item.expected_size,
                        Some(&item.expected_sha256),
                        item.expected_file_id.as_deref(),
                        Some(item.op_seq),
                    ) {
                        Ok(true) => {
                            persisted_any = true;
                            resolved_entries.push((item.export_path, item.seq));
                        }
                        Ok(false) => {
                            // A newer generation B already persisted its own rollback record at `export_path`;
                            // keep A in memory so the next loop re-verifies disk identity and dequeues A cleanly without clobbering B!
                        }
                        Err(e) => {
                            eprintln!(
                                "[AirBridge] warn: capped-backoff rollback persist still failing for {}: {e}",
                                item.export_path
                            );
                        }
                    }
                }
                if persisted_any {
                    let db_flush = db_arc.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        db_flush.flush_pending_mirrors();
                    })
                    .await;
                }
                {
                    let mut g = queue_for_task.lock().unwrap_or_else(|e| e.into_inner());
                    if !resolved_entries.is_empty() {
                        g.0.retain(|x| {
                            !resolved_entries
                                .iter()
                                .any(|(p, s)| p == &x.export_path && *s == x.seq)
                        });
                    }
                    if g.0.is_empty() {
                        g.1 = None;
                        return;
                    }
                }
                delay_ms = (delay_ms.saturating_mul(2)).min(2_000);
            }
        });
        guard.1 = Some(handle);
    }

    async fn drain_pending_blob_batches(
        db: &Arc<Database>,
        blob_commit: &Arc<tokio::sync::Mutex<()>>,
        mut batch: StagedBlobBatch,
    ) {
        while batch.scanned > 0 {
            let cursor = batch.max_task_id;
            if !batch.ready.is_empty() {
                let db_ref = db.clone();
                let ready_items = batch.ready;
                let _ = tokio::task::spawn_blocking(move || {
                    let mut unlinked = Vec::with_capacity(ready_items.len());
                    for (task_id, trash) in ready_items {
                        match std::fs::remove_file(&trash) {
                            Ok(()) => unlinked.push(task_id),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => unlinked.push(task_id),
                            Err(_) => {}
                        }
                    }
                    db_ref.finish_unlinked_blob_deletes(&unlinked);
                })
                .await;
            }
            let _cg = blob_commit.lock().await;
            batch = db.stage_pending_blobs_for_unlink(cursor, 64);
        }
    }

    pub fn bump_migration_gen(&self) -> u64 {
        let _gate = self.mirror_commit_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.migration_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_migration_gen(&self) -> u64 {
        self.migration_gen.load(Ordering::SeqCst)
    }

    // Uploads stage independently. Publishing a blob and its reference must exclude deletion,
    // while slow physical unlink & SMB mirror hash checks run OUTSIDE `blob_commit` on the blocking pool!
    pub async fn delete_single_transfer(
        &self,
        id: &str,
        expected_snapshot: Option<(&str, &str)>,
    ) -> Result<bool, String> {
        self.delete_with_local_result(id, expected_snapshot, false).await.map(|r| r.is_some())
    }

    pub(crate) async fn delete_with_local_result(
        &self,
        id: &str,
        expected_snapshot: Option<(&str, &str)>,
        recycle_inbound: bool,
    ) -> Result<Option<LocalCleanup>, String> {
        let commit_guard = self.blob_commit.lock().await;
        let deleted =
            self.db
                .delete_single_transfer_db_only(id, expected_snapshot, recycle_inbound, Some(&self.events))?;
        let Some((del_sha, del_created, plan)) = deleted else {
            return Ok(None);
        };
        {
            let mut recent = self.recent_texts.lock().unwrap_or_else(|e| e.into_inner());
            recent.retain(|e| {
                !(e.id == id && e.sha256 == del_sha && e.created_at_iso == del_created)
            });
        }
        let initial_staged = self.db.stage_pending_blobs_for_unlink(0, 64);
        drop(commit_guard);

        Self::drain_pending_blob_batches(&self.db, &self.blob_commit, initial_staged).await;
        let db_for_flush = self.db.clone();
        let _ = tokio::task::spawn_blocking(move || {
            db_for_flush.flush_pending_mirrors();
        })
        .await;
        Ok(Some(recycle_exports(plan).await))
    }

    pub async fn batch_transfers(&self, action: BatchAction, ids: &[String]) -> Result<usize, String> {
        self.batch_transfers_inner(action, ids, false).await
    }

    pub async fn batch_transfers_emitting(
        &self,
        action: BatchAction,
        ids: &[String],
    ) -> Result<usize, String> {
        self.batch_transfers_inner(action, ids, true).await
    }

    async fn batch_transfers_inner(
        &self,
        action: BatchAction,
        ids: &[String],
        emit_events: bool,
    ) -> Result<usize, String> {
        let commit_guard = if action == BatchAction::Delete {
            Some(self.blob_commit.lock().await)
        } else {
            None
        };
        let changed = self.db.batch_transfers_db_only_emitting(
            action,
            ids,
            emit_events.then_some(&self.events),
        )?;
        let initial_staged = if action == BatchAction::Delete {
            if !ids.is_empty() {
                let mut recent = self.recent_texts.lock().unwrap_or_else(|e| e.into_inner());
                recent.retain(|e| !ids.contains(&e.id));
            }
            self.db.stage_pending_blobs_for_unlink(0, 64)
        } else {
            StagedBlobBatch::default()
        };
        drop(commit_guard);

        if action == BatchAction::Delete {
            Self::drain_pending_blob_batches(&self.db, &self.blob_commit, initial_staged).await;
        }

        if matches!(
            action,
            BatchAction::Archive | BatchAction::ArchiveCompleted | BatchAction::Delete
        ) {
            let db_for_flush = self.db.clone();
            let _ = tokio::task::spawn_blocking(move || {
                db_for_flush.flush_pending_mirrors();
            })
            .await;
        }

        if action == BatchAction::Unarchive && changed > 0 {
            let unarchive_announce = if emit_events {
                ExportCasAnnounce::Updated(&self.events)
            } else {
                ExportCasAnnounce::None
            };
            for id in ids {
                if let Ok(Some(item)) = self.db.get_transfer_row_only(id) {
                    if item.direction == "outbound" && item.archived_at.is_none() {
                        let _ = self
                            .ensure_outbound_mirror_for_item_announce(&item, None, unarchive_announce)
                            .await;
                    }
                }
            }
        }
        Ok(changed)
    }

    pub(crate) async fn batch_transfer_snapshots_emitting(
        &self,
        action: BatchAction,
        items: &[TransferSnapshotRef],
        recycle_inbound: bool,
    ) -> Result<(usize, LocalCleanup), String> {
        let commit_guard = if action == BatchAction::Delete {
            Some(self.blob_commit.lock().await)
        } else {
            None
        };
        let (changed, plan) = self.db.batch_transfer_snapshots_db_only_emitting(
            action,
            items,
            recycle_inbound,
            Some(&self.events),
        )?;
        let initial_staged = if action == BatchAction::Delete {
            if !items.is_empty() {
                let mut recent = self.recent_texts.lock().unwrap_or_else(|e| e.into_inner());
                recent.retain(|e| {
                    !items.iter().any(|s| {
                        s.id == e.id && s.sha256 == e.sha256 && s.created_at == e.created_at_iso
                    })
                });
            }
            self.db.stage_pending_blobs_for_unlink(0, 64)
        } else {
            StagedBlobBatch::default()
        };
        drop(commit_guard);

        if action == BatchAction::Delete {
            Self::drain_pending_blob_batches(&self.db, &self.blob_commit, initial_staged).await;
        }

        if matches!(
            action,
            BatchAction::Archive | BatchAction::ArchiveCompleted | BatchAction::Delete
        ) {
            let db_for_flush = self.db.clone();
            let _ = tokio::task::spawn_blocking(move || {
                db_for_flush.flush_pending_mirrors();
            })
            .await;
        }

        if action == BatchAction::Unarchive && changed > 0 {
            for snap in items {
                if let Ok(Some(item)) = self.db.get_transfer_row_only(&snap.id) {
                    if item.direction == "outbound"
                        && item.archived_at.is_none()
                        && constant_time_eq(&item.sha256, &snap.sha256)
                        && item.created_at == snap.created_at
                    {
                        let _ = self
                            .ensure_outbound_mirror_for_item_announce(
                                &item,
                                None,
                                ExportCasAnnounce::Updated(&self.events),
                            )
                            .await;
                    }
                }
            }
        }
        Ok((changed, recycle_exports(plan).await))
    }

    pub async fn update_transfer_meta(
        &self,
        id: &str,
        pinned: Option<bool>,
        rotation_deg: Option<i32>,
        name: Option<&str>,
        archived: Option<bool>,
    ) -> Result<Option<TransferItem>, String> {
        match self
            .update_transfer_meta_snapshot(id, pinned, rotation_deg, name, archived, None)
            .await?
        {
            UpdateMetaOutcome::Updated(item) => Ok(Some(item)),
            UpdateMetaOutcome::NotFound | UpdateMetaOutcome::SnapshotConflict => Ok(None),
        }
    }

    pub async fn update_transfer_meta_snapshot(
        &self,
        id: &str,
        pinned: Option<bool>,
        rotation_deg: Option<i32>,
        name: Option<&str>,
        archived: Option<bool>,
        expected_snapshot: Option<(&str, &str)>,
    ) -> Result<UpdateMetaOutcome, String> {
        let mut outcome = self.db.update_transfer_meta_snapshot_emitting(
            id,
            pinned,
            rotation_deg,
            name,
            archived,
            expected_snapshot,
            Some(&self.events),
        )?;
        if let UpdateMetaOutcome::Updated(ref mut item) = outcome {
            if archived == Some(false) && item.direction == "outbound" && item.archived_at.is_none()
            {
                if let PostCommitExportOutcome::Active(Some(new_exp)) = self
                    .ensure_outbound_mirror_for_item_announce(
                        item,
                        None,
                        ExportCasAnnounce::Updated(&self.events),
                    )
                    .await
                {
                    item.exported_path = Some(new_exp);
                }
            }
        }
        Ok(outcome)
    }

    fn is_valid_independent_mirror(exp_path: &Path, expected_dir: &Path, blob_path: &Path) -> bool {
        if !exp_path.exists() || exp_path.parent() != Some(expected_dir) {
            return false;
        }
        // Detect legacy v1 hardlinks that shared the same inode/file-index with immutable blobs/
        if let (Some((exp_fid, _)), Some((blob_fid, _))) = (
            crate::win_shell::win32_file_identity(exp_path),
            crate::win_shell::win32_file_identity(blob_path),
        ) {
            if exp_fid == blob_fid {
                return false;
            }
        }
        true
    }

    pub async fn ensure_outbound_mirror_for_item(&self, item: &TransferItem) -> Option<String> {
        match self.ensure_outbound_mirror_for_item_checked(item, None).await {
            PostCommitExportOutcome::Active(p) => p,
            PostCommitExportOutcome::RecordInvalidated => None,
        }
    }

    pub async fn ensure_outbound_mirror_for_item_with_gen(
        &self,
        item: &TransferItem,
        pinned_gen: Option<u64>,
    ) -> Option<String> {
        match self
            .ensure_outbound_mirror_for_item_checked(item, pinned_gen)
            .await
        {
            PostCommitExportOutcome::Active(p) => p,
            PostCommitExportOutcome::RecordInvalidated => None,
        }
    }

    pub async fn ensure_outbound_mirror_for_item_checked(
        &self,
        item: &TransferItem,
        pinned_gen: Option<u64>,
    ) -> PostCommitExportOutcome {
        self.ensure_outbound_mirror_for_item_announce(item, pinned_gen, ExportCasAnnounce::None)
            .await
    }

    pub async fn ensure_outbound_mirror_for_item_announce<'a>(
        &self,
        item: &TransferItem,
        pinned_gen: Option<u64>,
        announce: ExportCasAnnounce<'a>,
    ) -> PostCommitExportOutcome {
        if item.direction != "outbound" || item.archived_at.is_some() {
            return PostCommitExportOutcome::RecordInvalidated;
        }
        let finish_without_cas = |existing_override: Option<String>| match announce {
            ExportCasAnnounce::Added(base_item, ev_tx) => self
                .db
                .announce_transfer_added_if_active(base_item, "outbound", ev_tx)
                .map(|row| PostCommitExportOutcome::Active(existing_override.or(row.exported_path)))
                .unwrap_or(PostCommitExportOutcome::RecordInvalidated),
            _ => {
                if self.db.is_transfer_snapshot_active(
                    &item.id,
                    &item.sha256,
                    &item.created_at,
                    "outbound",
                ) {
                    PostCommitExportOutcome::Active(existing_override)
                } else {
                    PostCommitExportOutcome::RecordInvalidated
                }
            }
        };
        let gen_at_start = pinned_gen.unwrap_or_else(|| self.current_migration_gen());
        let Ok(settings) = self.db.get_settings() else {
            return finish_without_cas(None);
        };
        if !settings.auto_save_files || settings.save_dir.trim().is_empty() {
            return finish_without_cas(None);
        }
        let target_save_root = settings.save_dir.trim().to_string();
        let expected_dir = PathBuf::from(&target_save_root).join(OUTBOX_MIRROR_SUBDIR);
        let blob_path = Path::new(&item.stored_path);
        if let Some(existing) = item.exported_path.as_deref() {
            if Self::is_valid_independent_mirror(Path::new(existing), &expected_dir, blob_path) {
                return finish_without_cas(Some(existing.to_string()));
            }
        }
        if !blob_path.exists() {
            return finish_without_cas(None);
        }
        let clean_base = sanitize_filename(&item.name, "文件", "txt");
        let mirror_name = if item.kind == "text" && Path::new(&clean_base).extension().is_none() {
            format!("{clean_base}.txt")
        } else {
            clean_base
        };
        let Some((created, staged_fid, export_seq)) = self
            .export_to_explicit_root_with_seq(
                blob_path,
                &mirror_name,
                "outbound",
                Path::new(&target_save_root),
            )
            .await
        else {
            return finish_without_cas(None);
        };

        self.commit_or_rollback_outbound_mirror_announce_seq(
            item,
            &target_save_root,
            gen_at_start,
            created,
            staged_fid,
            Some(export_seq),
            announce,
        )
        .await
    }

    /// Atomically verifies `migration_gen` + `save_dir` + `(id, sha256, created_at)` active snapshot under `mirror_commit_gate`,
    /// retiring any old mirror in the same SQLite transaction, or rolling back `created` strictly via
    /// single-handle identity + size + SHA-256 verification (NEVER raw `remove_file`)!
    pub async fn commit_or_rollback_outbound_mirror(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
    ) -> Option<String> {
        match self
            .commit_or_rollback_outbound_mirror_checked(
                item,
                target_save_root,
                expected_gen,
                created,
                staged_fid,
            )
            .await
        {
            PostCommitExportOutcome::Active(p) => p,
            PostCommitExportOutcome::RecordInvalidated => None,
        }
    }

    pub async fn commit_or_rollback_outbound_mirror_checked(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
    ) -> PostCommitExportOutcome {
        self.commit_or_rollback_outbound_mirror_announce(
            item,
            target_save_root,
            expected_gen,
            created,
            staged_fid,
            ExportCasAnnounce::None,
        )
        .await
    }

    pub async fn commit_or_rollback_outbound_mirror_announce<'a>(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
        announce: ExportCasAnnounce<'a>,
    ) -> PostCommitExportOutcome {
        self.commit_or_rollback_outbound_mirror_announce_seq(
            item,
            target_save_root,
            expected_gen,
            created,
            staged_fid,
            None,
            announce,
        )
        .await
    }

    async fn commit_or_rollback_outbound_mirror_announce_seq<'a>(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
        published_seq: Option<i64>,
        announce: ExportCasAnnounce<'a>,
    ) -> PostCommitExportOutcome {
        let fallback_active_check = || match announce {
            ExportCasAnnounce::Added(base_item, ev_tx) => {
                if self
                    .db
                    .announce_transfer_added_if_active(base_item, "outbound", ev_tx)
                    .is_some()
                {
                    ExportCasOutcome::OldPathMismatch
                } else {
                    ExportCasOutcome::RecordInvalidated
                }
            }
            _ => {
                if self.db.is_transfer_snapshot_active(
                    &item.id,
                    &item.sha256,
                    &item.created_at,
                    "outbound",
                ) {
                    ExportCasOutcome::OldPathMismatch
                } else {
                    ExportCasOutcome::RecordInvalidated
                }
            }
        };

        let cas_res = {
            let _gate = self.mirror_commit_gate.lock().unwrap_or_else(|e| e.into_inner());
            let gen_ok = self.migration_gen.load(Ordering::SeqCst) == expected_gen;
            let still_same_target = gen_ok
                && self
                    .db
                    .get_settings()
                    .map(|s| s.auto_save_files && s.save_dir.trim() == target_save_root)
                    .unwrap_or(false);
            if still_same_target {
                self.db
                    .set_transfer_exported_path_cas_retiring_old_announce(
                        &item.id,
                        item.exported_path.as_deref(),
                        Some(&created),
                        staged_fid.as_deref(),
                        item.size_bytes,
                        &item.sha256,
                        &item.created_at,
                        announce,
                    )
                    .unwrap_or_else(|_| fallback_active_check())
            } else {
                fallback_active_check()
            }
        };

        match cas_res {
            ExportCasOutcome::Committed => {
                self.db.flush_pending_mirrors();
                PostCommitExportOutcome::Active(Some(created))
            }
            ExportCasOutcome::OldPathMismatch => {
                let op_seq = published_seq.unwrap_or_else(crate::db::next_op_seq);
                self.db.queue_mirror_cleanup_seq(
                    &created,
                    item.size_bytes,
                    Some(&item.sha256),
                    staged_fid.as_deref(),
                    op_seq,
                );
                PostCommitExportOutcome::Active(None)
            }
            ExportCasOutcome::RecordInvalidated => {
                let op_seq = published_seq.unwrap_or_else(crate::db::next_op_seq);
                self.db.queue_mirror_cleanup_seq(
                    &created,
                    item.size_bytes,
                    Some(&item.sha256),
                    staged_fid.as_deref(),
                    op_seq,
                );
                PostCommitExportOutcome::RecordInvalidated
            }
        }
    }

    pub async fn export_inbound_for_item(&self, item: &TransferItem) -> Option<String> {
        match self.export_inbound_for_item_checked(item).await {
            PostCommitExportOutcome::Active(p) => p,
            PostCommitExportOutcome::RecordInvalidated => None,
        }
    }

    pub async fn export_inbound_for_item_checked(
        &self,
        item: &TransferItem,
    ) -> PostCommitExportOutcome {
        self.export_inbound_for_item_announce(item, ExportCasAnnounce::None)
            .await
    }

    pub async fn export_inbound_for_item_announce<'a>(
        &self,
        item: &TransferItem,
        announce: ExportCasAnnounce<'a>,
    ) -> PostCommitExportOutcome {
        if item.direction != "inbound" || item.archived_at.is_some() {
            return PostCommitExportOutcome::RecordInvalidated;
        }
        let finish_without_cas = || match announce {
            ExportCasAnnounce::Added(base_item, ev_tx) => self
                .db
                .announce_transfer_added_if_active(base_item, "inbound", ev_tx)
                .map(|row| PostCommitExportOutcome::Active(row.exported_path))
                .unwrap_or(PostCommitExportOutcome::RecordInvalidated),
            _ => {
                if self.db.is_transfer_snapshot_active(
                    &item.id,
                    &item.sha256,
                    &item.created_at,
                    "inbound",
                ) {
                    PostCommitExportOutcome::Active(None)
                } else {
                    PostCommitExportOutcome::RecordInvalidated
                }
            }
        };
        let gen_at_start = self.current_migration_gen();
        let Ok(settings) = self.db.get_settings() else {
            return finish_without_cas();
        };
        if !settings.auto_save_files || settings.save_dir.trim().is_empty() {
            return finish_without_cas();
        }
        let target_save_root = settings.save_dir.trim().to_string();
        let blob_path = Path::new(&item.stored_path);
        if !blob_path.exists() {
            return finish_without_cas();
        }
        let Some((created, staged_fid, export_seq)) = self
            .export_to_explicit_root_with_seq(
                blob_path,
                &item.name,
                "inbound",
                Path::new(&target_save_root),
            )
            .await
        else {
            return finish_without_cas();
        };

        if let Some(ref barrier) = self.pre_export_cas_barrier {
            barrier().await;
        }

        self.commit_or_rollback_inbound_export_announce_seq(
            item,
            &target_save_root,
            gen_at_start,
            created,
            staged_fid,
            Some(export_seq),
            announce,
        )
        .await
    }

    pub async fn commit_or_rollback_inbound_export(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
    ) -> Option<String> {
        match self
            .commit_or_rollback_inbound_export_checked(
                item,
                target_save_root,
                expected_gen,
                created,
                staged_fid,
            )
            .await
        {
            PostCommitExportOutcome::Active(p) => p,
            PostCommitExportOutcome::RecordInvalidated => None,
        }
    }

    pub async fn commit_or_rollback_inbound_export_checked(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
    ) -> PostCommitExportOutcome {
        self.commit_or_rollback_inbound_export_announce(
            item,
            target_save_root,
            expected_gen,
            created,
            staged_fid,
            ExportCasAnnounce::None,
        )
        .await
    }

    pub async fn commit_or_rollback_inbound_export_announce<'a>(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
        announce: ExportCasAnnounce<'a>,
    ) -> PostCommitExportOutcome {
        self.commit_or_rollback_inbound_export_announce_seq(
            item,
            target_save_root,
            expected_gen,
            created,
            staged_fid,
            None,
            announce,
        )
        .await
    }

    async fn commit_or_rollback_inbound_export_announce_seq<'a>(
        &self,
        item: &TransferItem,
        target_save_root: &str,
        expected_gen: u64,
        created: String,
        staged_fid: Option<String>,
        published_seq: Option<i64>,
        announce: ExportCasAnnounce<'a>,
    ) -> PostCommitExportOutcome {
        let fallback_active_check = || match announce {
            ExportCasAnnounce::Added(base_item, ev_tx) => {
                if self
                    .db
                    .announce_transfer_added_if_active(base_item, "inbound", ev_tx)
                    .is_some()
                {
                    ExportCasOutcome::OldPathMismatch
                } else {
                    ExportCasOutcome::RecordInvalidated
                }
            }
            _ => {
                if self.db.is_transfer_snapshot_active(
                    &item.id,
                    &item.sha256,
                    &item.created_at,
                    "inbound",
                ) {
                    ExportCasOutcome::OldPathMismatch
                } else {
                    ExportCasOutcome::RecordInvalidated
                }
            }
        };

        let cas_res = {
            let _gate = self.mirror_commit_gate.lock().unwrap_or_else(|e| e.into_inner());
            let gen_ok = self.migration_gen.load(Ordering::SeqCst) == expected_gen;
            let still_same_target = gen_ok
                && self
                    .db
                    .get_settings()
                    .map(|s| s.auto_save_files && s.save_dir.trim() == target_save_root)
                    .unwrap_or(false);
            if still_same_target {
                self.db
                    .set_transfer_exported_path_cas_announce(
                        &item.id,
                        item.exported_path.as_deref(),
                        Some(&created),
                        staged_fid.as_deref(),
                        &item.sha256,
                        &item.created_at,
                        announce,
                    )
                    .unwrap_or_else(|_| fallback_active_check())
            } else {
                fallback_active_check()
            }
        };

        if cas_res == ExportCasOutcome::Committed {
            return PostCommitExportOutcome::Active(Some(created));
        }

        let rollback_op_seq = published_seq.unwrap_or_else(crate::db::next_op_seq);
        let root_buf = PathBuf::from(target_save_root);
        let created_buf = PathBuf::from(&created);
        let exp_size = item.size_bytes;
        let exp_sha = item.sha256.clone();
        let fid_for_del = staged_fid.clone();
        let cleanup_res = tokio::task::spawn_blocking(move || {
            crate::win_shell::delete_verified_in_parent_single_handle(
                &created_buf,
                Some(&root_buf),
                Some(exp_size),
                Some(&exp_sha),
                fid_for_del.as_deref(),
            )
        })
        .await
        .unwrap_or(crate::win_shell::MirrorCleanupResult::RetryLater);

        if cleanup_res == crate::win_shell::MirrorCleanupResult::RetryLater {
            if let Err(persist_err) = self.db.enqueue_pending_export_rollback_with_parent_seq(
                &created,
                target_save_root,
                item.size_bytes,
                Some(&item.sha256),
                staged_fid.as_deref(),
                rollback_op_seq,
            ) {
                eprintln!(
                    "[AirBridge] warn: failed to persist pending inbound rollback for {created}: {persist_err}"
                );
                self.enqueue_unpersisted_rollback_worker(UnpersistedRollbackItem {
                    seq: NEXT_ROLLBACK_SEQ.fetch_add(1, Ordering::Relaxed),
                    op_seq: rollback_op_seq,
                    export_path: created.clone(),
                    expected_parent: target_save_root.to_string(),
                    expected_size: item.size_bytes,
                    expected_sha256: item.sha256.clone(),
                    expected_file_id: staged_fid.clone(),
                });
            }
        }

        match cas_res {
            ExportCasOutcome::OldPathMismatch => PostCommitExportOutcome::Active(None),
            ExportCasOutcome::RecordInvalidated => PostCommitExportOutcome::RecordInvalidated,
            ExportCasOutcome::Committed => unreachable!(),
        }
    }

    pub async fn sync_outbound_mirrors(&self) {
        let my_gen = self.bump_migration_gen();
        let Ok(settings) = self.db.get_settings() else {
            return;
        };
        if !settings.auto_save_files || settings.save_dir.trim().is_empty() {
            let Ok(mirrored_only) = self.db.list_active_outbound_with_mirrors() else {
                return;
            };
            let mut any_retired = false;
            for (item, _exp_fid) in mirrored_only {
                if self.migration_gen.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                if let Some(old_exp) = item.exported_path.as_deref() {
                    let retired = {
                        let _gate = self.mirror_commit_gate.lock().unwrap_or_else(|e| e.into_inner());
                        if self.migration_gen.load(Ordering::SeqCst) != my_gen {
                            return;
                        }
                        matches!(
                            self.db.set_transfer_exported_path_cas_retiring_old(
                                &item.id,
                                Some(old_exp),
                                None,
                                None,
                                item.size_bytes,
                                &item.sha256,
                                &item.created_at,
                            ),
                            Ok(ExportCasOutcome::Committed)
                        )
                    };
                    if retired {
                        any_retired = true;
                    }
                }
            }
            if any_retired {
                let db_for_flush = self.db.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    db_for_flush.flush_pending_mirrors();
                })
                .await;
            }
            return;
        }
        let Ok(active_outbound) = self.db.list_all_active_outbound() else {
            return;
        };
        let target_dir = PathBuf::from(settings.save_dir.trim()).join(OUTBOX_MIRROR_SUBDIR);
        for (item, _exp_fid) in active_outbound {
            if self.migration_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }
            let already_valid = item.exported_path.as_deref().is_some_and(|p| {
                Self::is_valid_independent_mirror(Path::new(p), &target_dir, Path::new(&item.stored_path))
            });
            if already_valid {
                continue;
            }
            // `ensure_outbound_mirror_for_item_with_gen` atomically updates `exported_path` and retires any old mirror in one transaction!
            let _ = self.ensure_outbound_mirror_for_item_with_gen(&item, Some(my_gen)).await;
        }
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.db.data_dir.join("blobs")
    }

    pub fn previews_dir(&self) -> PathBuf {
        self.db.data_dir.join("previews")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.db.data_dir.join("staging")
    }

    pub fn preview_path_for(&self, sha256: &str) -> PathBuf {
        self.previews_dir().join(format!("{sha256}.png"))
    }

    pub fn thumb_path_for(&self, sha256: &str) -> PathBuf {
        self.previews_dir().join(format!("{sha256}_sm.png"))
    }

    async fn stage_bytes_temp(dst_dir: &Path, payload: &[u8]) -> Result<TempFileGuard, IngestError> {
        if !dst_dir.exists() {
            tokio::fs::create_dir_all(dst_dir)
                .await
                .map_err(|e| IngestError::Storage(format!("创建存储目录失败：{e}")))?;
        }
        let dir_owned = dst_dir.to_path_buf();
        let data = payload.to_vec();
        tokio::task::spawn_blocking(move || -> Result<TempFileGuard, String> {
            use std::io::Write as _;
            let stage_part = dir_owned.join(format!(".tmp-txt-{}.part", Uuid::new_v4()));
            let mut out_f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stage_part)
                .map_err(|e| format!("创建文本临时文件失败：{e}"))?;
            let guard = TempFileGuard::new(stage_part);
            out_f
                .write_all(&data)
                .map_err(|e| format!("写入文本临时文件失败：{e}"))?;
            out_f
                .sync_data()
                .map_err(|e| format!("刷盘文本临时文件失败：{e}"))?;
            Ok(guard)
        })
        .await
        .map_err(|e| IngestError::Storage(format!("文本落盘任务异常：{e}")))?
        .map_err(IngestError::Storage)
    }

    fn rename_pre_staged_sync(
        pre_staged: &mut Option<(PathBuf, TempFileGuard)>,
        dst_blob: &Path,
        fallback_dir: &Path,
    ) -> Result<Option<PathBuf>, IngestError> {
        let target_dir = dst_blob.parent().unwrap_or(fallback_dir);
        let has_matching = pre_staged
            .as_ref()
            .is_some_and(|(dir, g)| dir == target_dir && g.path().is_some());
        if !has_matching {
            return Ok(Some(target_dir.to_path_buf()));
        }
        if !target_dir.exists() {
            std::fs::create_dir_all(target_dir)
                .map_err(|e| IngestError::Storage(format!("创建文本存储目录失败：{e}")))?;
        }
        let (_, mut guard) = pre_staged.take().unwrap();
        let part_path = guard.path().unwrap().to_path_buf();
        match std::fs::rename(&part_path, dst_blob) {
            Ok(()) => {
                let _ = guard.disarm();
                Ok(None)
            }
            // ERROR_NOT_SAME_DEVICE (17) if a symlink/junction crossed volumes
            Err(e) if is_cross_device_err(&e) => Ok(Some(target_dir.to_path_buf())),
            Err(e) => Err(IngestError::Storage(format!("原子发布文本原件失败：{e}"))),
        }
    }

    pub async fn ingest_text(
        &self,
        text: &str,
        direction: &str,
        title_hint: Option<&str>,
        device: Option<DeviceRecord>,
        channel: &str,
    ) -> Result<(TransferItem, bool), String> {
        self.ingest_text_with_meta_typed(
            text, direction, title_hint, device, channel, None, None, None,
        )
        .await
        .map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn ingest_text_with_meta(
        &self,
        text: &str,
        direction: &str,
        title_hint: Option<&str>,
        device: Option<DeviceRecord>,
        channel: &str,
        requested_id: Option<String>,
        expected_sha256: Option<String>,
        expected_size: Option<u64>,
    ) -> Result<(TransferItem, bool), String> {
        self.ingest_text_with_meta_typed(
            text,
            direction,
            title_hint,
            device,
            channel,
            requested_id,
            expected_sha256,
            expected_size,
        )
        .await
        .map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn ingest_text_with_meta_typed(
        &self,
        text: &str,
        direction: &str,
        title_hint: Option<&str>,
        device: Option<DeviceRecord>,
        channel: &str,
        requested_id: Option<String>,
        expected_sha256: Option<String>,
        expected_size: Option<u64>,
    ) -> Result<(TransferItem, bool), IngestError> {
        let explicit_id = validate_explicit_transfer_id(requested_id.as_deref())?;
        let norm_exp_sha = validate_expected_sha256_hex(expected_sha256.as_deref())?;

        let bytes = text.as_bytes();
        let total_len = bytes.len() as u64;
        if let Some(exp_sz) = expected_size {
            if total_len != exp_sz {
                return Err(IngestError::SizeMismatch {
                    expected: exp_sz,
                    actual: total_len,
                });
            }
        }
        let sha = sha256_hex(bytes);
        if let Some(ref norm) = norm_exp_sha {
            if !constant_time_eq(&sha, norm) {
                return Err(IngestError::Sha256Mismatch);
            }
        }

        let trimmed = text.trim();
        let is_en = self
            .db
            .get_settings()
            .map(|s| s.language == "en")
            .unwrap_or(false);
        if trimmed.is_empty() {
            return Err(IngestError::EmptyPayload(if is_en {
                "Text content cannot be empty".into()
            } else {
                "文本内容不能为空".into()
            }));
        }

        let hydrate_verified = |mut item: TransferItem| -> TransferItem {
            if matches!(item.kind.as_str(), "text" | "code") && bytes.len() <= INLINE_TEXT_LIMIT {
                item.text_content = Some(text.to_owned());
            }
            item
        };

        // Fast lock-free replay check when `explicit_id` already exists with an intact blob on disk
        let mut replay_heal_dir: Option<PathBuf> = None;
        if let Some(ref req_id) = explicit_id {
            if let Some(existing) = self.db.get_transfer_row_only(req_id)? {
                if !constant_time_eq(&existing.sha256, &sha) {
                    return Err(IngestError::IdConflict);
                }
                let existing_p = PathBuf::from(&existing.stored_path);
                if tokio::fs::metadata(&existing_p)
                    .await
                    .is_ok_and(|m| m.is_file() && m.len() == total_len)
                {
                    return Ok((hydrate_verified(existing), true));
                }
                replay_heal_dir = Some(
                    existing_p
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| self.blobs_dir().join(&sha[..2])),
                );
            }
        }

        let custom_title_opt = title_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|h| h.chars().take(80).collect::<String>());
        let auto_title = if let Some(ref clean) = custom_title_opt {
            clean.clone()
        } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            let short = trimmed.chars().take(48).collect::<String>();
            if is_en {
                format!("Web Link · {short}")
            } else {
                format!("网页链接 · {short}")
            }
        } else {
            let default_line = if is_en { "Text Snippet" } else { "文本片段" };
            let first_line = trimmed.lines().next().unwrap_or(default_line).trim();
            let snippet: String = first_line.chars().take(36).collect();
            if snippet.is_empty() {
                if is_en {
                    "Clipboard Text.txt".into()
                } else {
                    "剪贴板文本.txt".into()
                }
            } else {
                format!("{snippet}.txt")
            }
        };

        // Stage & `sync_data()` RAII `TempFileGuard` OUTSIDE `blob_commit`!
        // If a concurrent delete removes the canonical blob while we wait on `blob_commit`,
        // we release `blob_commit`, stage outside the lock, and re-acquire — zero disk sync inside `blob_commit`!
        let blobs = self.blobs_dir().join(&sha[..2]);
        let initial_stage_dir = if let Some(dir) = replay_heal_dir {
            Some(dir)
        } else if tokio::fs::metadata(blobs.join(format!("{sha}.txt")))
            .await
            .is_ok_and(|m| m.is_file() && m.len() == total_len)
        {
            None
        } else {
            Some(blobs.clone())
        };
        let mut pre_staged: Option<(PathBuf, TempFileGuard)> = match initial_stage_dir {
            Some(dir) => {
                let g = Self::stage_bytes_temp(&dir, bytes).await?;
                Some((dir, g))
            }
            None => None,
        };

        let mut stage_attempts = 0usize;
        let (item, replayed) = loop {
            let commit_guard = self.blob_commit.clone().lock_owned().await;
            enum TextCommitStep {
                Done((TransferItem, bool)),
                NeedStage {
                    stage_dir: PathBuf,
                    remaining_staged: Option<(PathBuf, TempFileGuard)>,
                },
            }
            let eng = self.clone();
            let db_ref = self.db.clone();
            let recent_ref = self.recent_texts.clone();
            let explicit_id_c = explicit_id.clone();
            let sha_c = sha.clone();
            let blobs_c = blobs.clone();
            let direction_s = direction.to_string();
            let direction_finalize = direction.to_string();
            let channel_s = channel.to_string();
            let custom_title_c = custom_title_opt.clone();
            let auto_title_c = auto_title.clone();
            let device_c = device.clone();
            let preview_snippet: String = text.chars().take(280).collect();
            let inline_text_opt = (bytes.len() <= INLINE_TEXT_LIMIT).then(|| text.to_owned());
            let mut staged_in = pre_staged.take();

            // Spawn an app-owned task immediately upon acquiring `commit_guard` (zero `.await` gap):
            // once `db.insert_transfer` succeeds, `commit_guard` drops immediately (`blob_commit` released)
            // and this runtime-owned task is guaranteed to complete outbound mirror + `TransferAdded` + inbound hooks
            // even if the HTTP caller disconnects mid-commit!
            let owned_commit_task: tokio::task::JoinHandle<Result<TextCommitStep, IngestError>> =
                tokio::spawn(async move {
                let step = tokio::task::spawn_blocking(move || -> Result<TextCommitStep, IngestError> {
                    let _guard = commit_guard;
                    if let Some(ref req_id) = explicit_id_c {
                        if let Some(existing) = db_ref.get_transfer_row_only(req_id)? {
                            if !constant_time_eq(&existing.sha256, &sha_c) {
                                return Err(IngestError::IdConflict);
                            }
                            let stored_p = PathBuf::from(&existing.stored_path);
                            let ok_blob = std::fs::metadata(&stored_p)
                                .is_ok_and(|m| m.is_file() && m.len() == total_len);
                            if !ok_blob {
                                if let Some(need_dir) =
                                    Self::rename_pre_staged_sync(&mut staged_in, &stored_p, &blobs_c)?
                                {
                                    return Ok(TextCommitStep::NeedStage {
                                        stage_dir: need_dir,
                                        remaining_staged: staged_in,
                                    });
                                }
                            }
                            drop(staged_in);
                            return Ok(TextCommitStep::Done((existing, true)));
                        }
                    } else {
                        let matched = {
                            let mut recent = recent_ref.lock().unwrap_or_else(|e| e.into_inner());
                            recent.retain(|e| e.created.elapsed() < std::time::Duration::from_secs(5));
                            recent
                                .iter()
                                .rev()
                                .find(|e| {
                                    e.direction == direction_s
                                        && e.sha256 == sha_c
                                        && e.custom_title == custom_title_c
                                })
                                .map(|e| (e.id.clone(), e.created_at_iso.clone()))
                        };
                        if let Some((prev_id, prev_iso)) = matched {
                            if let Some(existing) = db_ref.get_transfer_row_only(&prev_id)? {
                                if existing.archived_at.is_none()
                                    && existing.kind == "text"
                                    && existing.direction == direction_s
                                    && existing.sha256 == sha_c
                                    && existing.created_at == prev_iso
                                {
                                    let stored_p = PathBuf::from(&existing.stored_path);
                                    let ok_blob = std::fs::metadata(&stored_p)
                                        .is_ok_and(|m| m.is_file() && m.len() == total_len);
                                    if !ok_blob {
                                        if let Some(need_dir) =
                                            Self::rename_pre_staged_sync(&mut staged_in, &stored_p, &blobs_c)?
                                        {
                                            return Ok(TextCommitStep::NeedStage {
                                                stage_dir: need_dir,
                                                remaining_staged: staged_in,
                                            });
                                        }
                                    }
                                    drop(staged_in);
                                    return Ok(TextCommitStep::Done((existing, true)));
                                }
                            }
                        }
                    }

                    let mut blob_path = blobs_c.join(format!("{sha_c}.txt"));
                    let mut published_new_blob: Option<PathBuf> = None;
                    if let Ok(existing_meta) = std::fs::metadata(&blob_path) {
                        if !(existing_meta.is_file() && existing_meta.len() == total_len) {
                            if !db_ref.is_blob_referenced(&blob_path)? {
                                if let Some(need_dir) =
                                    Self::rename_pre_staged_sync(&mut staged_in, &blob_path, &blobs_c)?
                                {
                                    return Ok(TextCommitStep::NeedStage {
                                        stage_dir: need_dir,
                                        remaining_staged: staged_in,
                                    });
                                }
                            } else {
                                let alt_blob = blobs_c.join(format!("{sha_c}-{}.txt", Uuid::new_v4()));
                                if let Some(need_dir) =
                                    Self::rename_pre_staged_sync(&mut staged_in, &alt_blob, &blobs_c)?
                                {
                                    return Ok(TextCommitStep::NeedStage {
                                        stage_dir: need_dir,
                                        remaining_staged: staged_in,
                                    });
                                }
                                published_new_blob = Some(alt_blob.clone());
                                blob_path = alt_blob;
                            }
                        }
                    } else {
                        if let Some(need_dir) =
                            Self::rename_pre_staged_sync(&mut staged_in, &blob_path, &blobs_c)?
                        {
                            return Ok(TextCommitStep::NeedStage {
                                stage_dir: need_dir,
                                remaining_staged: staged_in,
                            });
                        }
                        published_new_blob = Some(blob_path.clone());
                    }
                    drop(staged_in);

                    let blob_path_str = blob_path.to_string_lossy().into_owned();
                    let clean_title = sanitize_filename(&auto_title_c, "text", "txt");
                    let item = TransferItem {
                        id: explicit_id_c.unwrap_or_else(|| Uuid::new_v4().to_string()),
                        direction: direction_s.clone(),
                        kind: "text".into(),
                        name: clean_title,
                        mime_type: "text/plain; charset=utf-8".into(),
                        size_bytes: total_len as i64,
                        sha256: sha_c.clone(),
                        stored_path: blob_path_str,
                        exported_path: None,
                        has_preview: false,
                        text_preview: Some(preview_snippet),
                        text_content: inline_text_opt,
                        image_width: None,
                        image_height: None,
                        device_id: device_c.as_ref().map(|d| d.device_id.clone()),
                        device_name: device_c.as_ref().map(|d| d.name.clone()),
                        channel: channel_s,
                        acknowledged_at: None,
                        archived_at: None,
                        pinned: false,
                        rotation_deg: 0,
                        created_at: now_iso(),
                    };

                    if let Err(db_err) = db_ref.insert_transfer(&item) {
                        if let Some(new_p) = published_new_blob {
                            if !db_ref.is_blob_referenced(&new_p).unwrap_or(true) {
                                let _ = std::fs::remove_file(&new_p);
                            }
                        }
                        return Err(IngestError::Storage(db_err));
                    }

                    {
                        let mut recent = recent_ref.lock().unwrap_or_else(|e| e.into_inner());
                        recent.retain(|e| e.created.elapsed() < std::time::Duration::from_secs(5));
                        recent.push(RecentTextEntry {
                            direction: direction_s,
                            sha256: sha_c,
                            custom_title: custom_title_c,
                            created: std::time::Instant::now(),
                            created_at_iso: item.created_at.clone(),
                            id: item.id.clone(),
                        });
                    }
                    Ok(TextCommitStep::Done((item, false)))
                })
                .await
                .map_err(|e| IngestError::Storage(format!("文本提交任务异常：{e}")))??;

                match step {
                    TextCommitStep::Done((mut done_item, false)) => {
                        if let Some(ref barrier) = eng.post_insert_barrier {
                            barrier().await;
                        }
                        let outcome = if direction_finalize == "outbound" {
                            eng.ensure_outbound_mirror_for_item_announce(
                                &done_item,
                                None,
                                ExportCasAnnounce::Added(&done_item, &eng.events),
                            )
                            .await
                        } else {
                            eng.db
                                .announce_transfer_added_if_active(
                                    &done_item,
                                    &direction_finalize,
                                    &eng.events,
                                )
                                .map(|row| PostCommitExportOutcome::Active(row.exported_path))
                                .unwrap_or(PostCommitExportOutcome::RecordInvalidated)
                        };
                        if let PostCommitExportOutcome::Active(exp_opt) = outcome {
                            if let Some(exp) = exp_opt {
                                done_item.exported_path = Some(exp);
                            }
                            if direction_finalize == "inbound" {
                                if let Some(hook) = &eng.on_inbound_hooks {
                                    hook(done_item.clone());
                                }
                            }
                        }
                        Ok(TextCommitStep::Done((done_item, false)))
                    }
                    other => Ok(other),
                }
            });

            let step = owned_commit_task
                .await
                .map_err(|e| IngestError::Storage(format!("文本收尾任务异常：{e}")))??;

            match step {
                TextCommitStep::Done((done_item, was_replayed)) => {
                    let out = if was_replayed {
                        hydrate_verified(done_item)
                    } else {
                        done_item
                    };
                    break (out, was_replayed);
                }
                TextCommitStep::NeedStage {
                    stage_dir,
                    remaining_staged,
                } => {
                    drop(remaining_staged);
                    stage_attempts += 1;
                    if stage_attempts > 2 {
                        return Err(IngestError::Storage("文本存储跨卷暂存重试超限".into()));
                    }
                    let g = Self::stage_bytes_temp(&stage_dir, bytes).await?;
                    pre_staged = Some((stage_dir, g));
                }
            }
        };
        Ok((item, replayed))
    }

    pub async fn ingest_stream<R: AsyncRead + Unpin>(
        &self,
        reader: R,
        meta: IngestMeta,
    ) -> Result<(TransferItem, bool), String> {
        self.ingest_stream_typed(reader, meta)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn ingest_stream_typed<R: AsyncRead + Unpin>(
        &self,
        mut reader: R,
        mut meta: IngestMeta,
    ) -> Result<(TransferItem, bool), IngestError> {
        let transfer_id = validate_explicit_transfer_id(meta.requested_id.as_deref())?
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let norm_exp_sha = validate_expected_sha256_hex(meta.expected_sha256.as_deref())?;

        let staging = self.staging_dir();
        let temp_path = staging.join(format!("upload-{}.part", Uuid::new_v4()));

        // Create both the file handle and its RAII `TempFileGuard` inside a single `spawn_blocking` closure:
        // if the caller cancels while opening, Tokio drops the returned `(File, TempFileGuard)` tuple in field order
        // (closing the Win32 handle first, then unlinking `upload-*.part`), leaving zero leaked `.part` files!
        let (mut file, temp_guard) = tokio::task::spawn_blocking({
            let staging_c = staging.clone();
            let temp_c = temp_path.clone();
            move || -> Result<(tokio::fs::File, TempFileGuard), String> {
                let std_file = match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temp_c)
                {
                    Ok(f) => f,
                    Err(_) => {
                        std::fs::create_dir_all(&staging_c)
                            .map_err(|e| format!("创建暂存目录失败：{e}"))?;
                        std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&temp_c)
                            .map_err(|e| format!("创建暂存文件失败：{e}"))?
                    }
                };
                Ok((tokio::fs::File::from_std(std_file), TempFileGuard::new(temp_c)))
            }
        })
        .await
        .map_err(|e| IngestError::Storage(format!("创建暂存任务异常：{e}")))?
        .map_err(IngestError::Storage)?;

        let mut hasher = Sha256::new();
        let mut total_bytes: u64 = 0;
        let mut inline_prefix = Vec::with_capacity(4096);
        const WRITE_COALESCE_SIZE: usize = 256 * 1024;
        let mut buf = vec![0u8; WRITE_COALESCE_SIZE];
        let mut filled = 0usize;

        let stream_res: Result<(), String> = async {
            loop {
                let n = reader
                    .read(&mut buf[filled..])
                    .await
                    .map_err(|e| format!("读取上传数据流中断：{e}"))?;
                if n == 0 {
                    if filled > 0 {
                        file.write_all(&buf[..filled])
                            .await
                            .map_err(|e| format!("写入暂存文件失败：{e}"))?;
                    }
                    break;
                }
                let chunk = &buf[filled..filled + n];
                if inline_prefix.len() < INLINE_TEXT_LIMIT {
                    let take = (INLINE_TEXT_LIMIT - inline_prefix.len()).min(n);
                    inline_prefix.extend_from_slice(&chunk[..take]);
                }
                hasher.update(chunk);
                total_bytes += n as u64;
                filled += n;
                if filled == WRITE_COALESCE_SIZE {
                    file.write_all(&buf)
                        .await
                        .map_err(|e| format!("写入暂存文件失败：{e}"))?;
                    filled = 0;
                }
            }
            file.flush().await.map_err(|e| format!("刷新文件缓冲失败：{e}"))?;
            Ok(())
        }
        .await;

        drop(file);
        if let Err(err) = stream_res {
            return Err(IngestError::Storage(err));
        }

        if let Some(expected_sz) = meta.expected_size {
            if total_bytes != expected_sz {
                return Err(IngestError::SizeMismatch {
                    expected: expected_sz,
                    actual: total_bytes,
                });
            }
        }

        let actual_sha = hex::encode(hasher.finalize());
        if let Some(ref norm) = norm_exp_sha {
            if !constant_time_eq(&actual_sha, norm) {
                return Err(IngestError::Sha256Mismatch);
            }
        }

        if total_bytes == 0 {
            return Err(IngestError::EmptyPayload("上传文件为空（0 字节）".into()));
        }

        let hydrate_replay_text = |mut item: TransferItem, prefix: &[u8]| -> TransferItem {
            if matches!(item.kind.as_str(), "text" | "code") && total_bytes <= INLINE_TEXT_LIMIT as u64 {
                item.text_content = std::str::from_utf8(prefix).ok().map(String::from);
            }
            item
        };

        // Fast pre-check for idempotent replay before doing preview decoding or file export
        // (if a leading `preview_bytes` sidecar was included, repair/verify preview files & DB row before returning!)
        if let Some(mut existing) = self.db.get_transfer_row_only(&transfer_id)? {
            if !constant_time_eq(&existing.sha256, &actual_sha) {
                return Err(IngestError::IdConflict);
            }
            if tokio::fs::metadata(&existing.stored_path)
                .await
                .is_ok_and(|m| m.is_file() && m.len() == total_bytes)
            {
                drop(temp_guard);
                if let Some(sidecar) = meta.preview_bytes.take() {
                    if let Some(updated) = self
                        .apply_sidecar_preview_for_row(&existing.id, &existing.sha256, sidecar)
                        .await
                    {
                        existing = updated;
                    }
                }
                return Ok((hydrate_replay_text(existing, &inline_prefix), true));
            }
        }

        let head = &inline_prefix[..inline_prefix.len().min(512)];
        let provisional_name = meta.original_name.as_deref().unwrap_or("");
        let (mut kind, mut mime_type, mut inferred_ext) =
            sniff_format_and_kind(provisional_name, meta.content_type_hint.as_deref(), head);

        let anonymous = provisional_name.is_empty();
        let generic_type = matches!(
            meta.content_type_hint
                .as_deref()
                .unwrap_or("")
                .split(';')
                .next(),
            Some("" | "application/octet-stream" | "text/plain")
        );
        let small_text = if total_bytes <= INLINE_TEXT_LIMIT as u64
            && (matches!(kind.as_str(), "text" | "code")
                || (anonymous && generic_type && kind == "other"))
        {
            std::str::from_utf8(&inline_prefix).ok().map(String::from)
        } else {
            None
        };
        if anonymous && generic_type && matches!(kind.as_str(), "text" | "other") {
            if small_text.as_deref().is_some_and(|s| {
                !s.is_empty() && s.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
            }) {
                kind = "text".into();
                mime_type = "text/plain; charset=utf-8".into();
                inferred_ext = "txt";
            } else if mime_type == "application/octet-stream" {
                kind = "other".into();
            }
        }
        if anonymous && inferred_ext == "bin" {
            if let Some(exts) =
                mime_guess::get_mime_extensions_str(mime_type.split(';').next().unwrap_or(""))
            {
                if mime_type != "application/octet-stream" {
                    inferred_ext = exts[0];
                }
            }
        }

        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
        let fallback_stem = match kind.as_str() {
            "image" => format!("IMG_{stamp}"),
            "video" => format!("VID_{stamp}"),
            "pdf" => format!("DOC_{stamp}"),
            _ => format!("FILE_{stamp}"),
        };
        let clean_name = sanitize_filename(
            provisional_name,
            &fallback_stem,
            if inferred_ext == "bin" { "dat" } else { inferred_ext },
        );

        let ext = Path::new(&clean_name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.len() <= 12)
            .unwrap_or(inferred_ext);

        // Perform heavy image preview decoding & independent export copy BEFORE acquiring blob_commit!
        let (has_preview, image_width, image_height) = self
            .prepare_image_preview(
                &kind,
                ext,
                &temp_path,
                &actual_sha,
                total_bytes,
                meta.preview_bytes.take(),
            )
            .await;

        let text_preview = if matches!(kind.as_str(), "text" | "code") && total_bytes <= 2 * 1024 * 1024 {
            if let Some(ref s) = small_text {
                Some(s.chars().take(280).collect())
            } else {
                Self::utf8_preview_from_prefix(&inline_prefix[..inline_prefix.len().min(1120)])
                    .map(|s| s.chars().take(280).collect())
            }
        } else {
            None
        };

        async fn stage_cross_volume_copy_temp(
            src_guard: TempFileGuard,
            target_dir: PathBuf,
            expected_len: u64,
        ) -> Result<TempFileGuard, IngestError> {
            tokio::task::spawn_blocking(move || -> Result<TempFileGuard, String> {
                let Some(src_path) = src_guard.path() else {
                    return Err("暂存文件缺失".into());
                };
                std::fs::create_dir_all(&target_dir)
                    .map_err(|e| format!("创建存储目录失败：{e}"))?;
                let mut in_f = std::fs::File::open(src_path)
                    .map_err(|e| format!("读取暂存原件失败：{e}"))?;
                let part_c = target_dir.join(format!(".tmp-blob-{}.part", Uuid::new_v4()));
                let out_std = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&part_c)
                    .map_err(|e| format!("创建跨卷暂存文件失败：{e}"))?;
                let part_guard = TempFileGuard::new(part_c);
                let mut out_f = out_std;
                let copied = std::io::copy(&mut in_f, &mut out_f)
                    .map_err(|e| format!("跨卷复制存储原件失败：{e}"))?;
                if copied != expected_len {
                    drop(out_f);
                    return Err(format!("复制长度不完整：期望 {expected_len} 字节，实际 {copied} 字节"));
                }
                out_f
                    .sync_data()
                    .map_err(|e| format!("刷盘存储原件失败：{e}"))?;
                drop(out_f);
                drop(in_f);
                drop(src_guard);
                Ok(part_guard)
            })
            .await
            .map_err(|e| IngestError::Storage(format!("跨卷暂存任务异常：{e}")))?
            .map_err(IngestError::Storage)
        }

        fn try_rename_guard_sync(
            guard_slot: &mut Option<TempFileGuard>,
            dst_blob: &Path,
            fallback_dir: &Path,
        ) -> Result<Option<PathBuf>, IngestError> {
            let target_dir = dst_blob.parent().unwrap_or(fallback_dir);
            if !target_dir.exists() {
                std::fs::create_dir_all(target_dir)
                    .map_err(|e| IngestError::Storage(format!("创建存储目录失败：{e}")))?;
            }
            let Some(mut g) = guard_slot.take() else {
                return Err(IngestError::Storage("暂存文件缺失".into()));
            };
            let Some(src_tmp) = g.path().map(Path::to_path_buf) else {
                return Err(IngestError::Storage("暂存文件缺失".into()));
            };
            match std::fs::rename(&src_tmp, dst_blob) {
                Ok(()) => {
                    let _ = g.disarm();
                    Ok(None)
                }
                Err(e) if is_cross_device_err(&e) => {
                    *guard_slot = Some(g);
                    Ok(Some(target_dir.to_path_buf()))
                }
                Err(e) => Err(IngestError::Storage(format!("原子发布存储原件失败：{e}"))),
            }
        }

        enum StreamCommitOutcome {
            Replayed(TransferItem),
            Inserted(TransferItem),
            NeedCrossVolumeStage {
                src_guard: TempFileGuard,
                target_dir: PathBuf,
            },
        }

        let blobs_root = self.blobs_dir();
        let blob_subdir = blobs_root.join(&actual_sha[..2]);
        let ext_owned = ext.to_string();
        let text_content_opt = if matches!(kind.as_str(), "text" | "code") { small_text } else { None };
        let device_id_opt = meta.device.as_ref().map(|d| d.device_id.clone());
        let device_name_opt = meta.device.as_ref().map(|d| d.name.clone());
        let direction_owned = meta.direction.clone();
        let channel_owned = meta.channel.clone();

        let mut active_guard = Some(temp_guard);
        let mut cross_attempts = 0usize;
        let committed = loop {
            let commit_guard = self.blob_commit.clone().lock_owned().await;
            let eng = self.clone();
            let db_ref = self.db.clone();
            let tid_c = transfer_id.clone();
            let sha_c = actual_sha.clone();
            let blobs_root_c = blobs_root.clone();
            let blob_subdir_c = blob_subdir.clone();
            let ext_c = ext_owned.clone();
            let kind_c = kind.clone();
            let clean_name_c = clean_name.clone();
            let mime_c = mime_type.clone();
            let text_content_c = text_content_opt.clone();
            let text_preview_c = text_preview.clone();
            let dev_id_c = device_id_opt.clone();
            let dev_name_c = device_name_opt.clone();
            let dir_c = direction_owned.clone();
            let dir_finalize = direction_owned.clone();
            let chan_c = channel_owned.clone();
            let mut guard_in = active_guard.take();

            // Spawn an app-owned task immediately upon acquiring `commit_guard` (zero `.await` gap):
            // once `db.insert_transfer` succeeds, `commit_guard` drops immediately (`blob_commit` released)
            // and this runtime-owned task completes export/mirror + `TransferAdded` + inbound hooks
            // even if the HTTP caller disconnects mid-commit!
            let owned_commit_task: tokio::task::JoinHandle<Result<StreamCommitOutcome, IngestError>> =
                tokio::spawn(async move {
                let step =
                    tokio::task::spawn_blocking(move || -> Result<StreamCommitOutcome, IngestError> {
                        let _guard = commit_guard;
                        if let Some(existing) = db_ref.get_transfer_row_only(&tid_c)? {
                            if !constant_time_eq(&existing.sha256, &sha_c) {
                                return Err(IngestError::IdConflict);
                            }
                            let existing_p = PathBuf::from(&existing.stored_path);
                            let ok_blob = std::fs::metadata(&existing_p)
                                .is_ok_and(|m| m.is_file() && m.len() == total_bytes);
                            if !ok_blob {
                                if let Some(need_dir) =
                                    try_rename_guard_sync(&mut guard_in, &existing_p, &blobs_root_c)?
                                {
                                    return Ok(StreamCommitOutcome::NeedCrossVolumeStage {
                                        src_guard: guard_in.unwrap(),
                                        target_dir: need_dir,
                                    });
                                }
                            }
                            drop(guard_in);
                            return Ok(StreamCommitOutcome::Replayed(existing));
                        }

                        let mut blob_path = blob_subdir_c.join(format!("{sha_c}.{ext_c}"));
                        let mut published_new_blob: Option<PathBuf> = None;
                        if let Ok(existing_meta) = std::fs::metadata(&blob_path) {
                            if !(existing_meta.is_file() && existing_meta.len() == total_bytes) {
                                if !db_ref.is_blob_referenced(&blob_path)? {
                                    if let Some(need_dir) =
                                        try_rename_guard_sync(&mut guard_in, &blob_path, &blob_subdir_c)?
                                    {
                                        return Ok(StreamCommitOutcome::NeedCrossVolumeStage {
                                            src_guard: guard_in.unwrap(),
                                            target_dir: need_dir,
                                        });
                                    }
                                } else {
                                    let alt_blob =
                                        blob_subdir_c.join(format!("{sha_c}-{}.{ext_c}", Uuid::new_v4()));
                                    if let Some(need_dir) =
                                        try_rename_guard_sync(&mut guard_in, &alt_blob, &blob_subdir_c)?
                                    {
                                        return Ok(StreamCommitOutcome::NeedCrossVolumeStage {
                                            src_guard: guard_in.unwrap(),
                                            target_dir: need_dir,
                                        });
                                    }
                                    published_new_blob = Some(alt_blob.clone());
                                    blob_path = alt_blob;
                                }
                            }
                        } else {
                            if let Some(need_dir) =
                                try_rename_guard_sync(&mut guard_in, &blob_path, &blob_subdir_c)?
                            {
                                return Ok(StreamCommitOutcome::NeedCrossVolumeStage {
                                    src_guard: guard_in.unwrap(),
                                    target_dir: need_dir,
                                });
                            }
                            published_new_blob = Some(blob_path.clone());
                        }
                        drop(guard_in);

                        let item = TransferItem {
                            text_content: text_content_c,
                            id: tid_c,
                            direction: dir_c,
                            kind: kind_c,
                            name: clean_name_c,
                            mime_type: mime_c,
                            size_bytes: total_bytes as i64,
                            sha256: sha_c,
                            stored_path: blob_path.to_string_lossy().into_owned(),
                            exported_path: None,
                            has_preview,
                            text_preview: text_preview_c,
                            image_width,
                            image_height,
                            device_id: dev_id_c,
                            device_name: dev_name_c,
                            channel: chan_c,
                            acknowledged_at: None,
                            archived_at: None,
                            pinned: false,
                            rotation_deg: 0,
                            created_at: now_iso(),
                        };

                        if let Err(db_err) = db_ref.insert_transfer(&item) {
                            if let Some(new_p) = published_new_blob {
                                if !db_ref.is_blob_referenced(&new_p).unwrap_or(true) {
                                    let _ = std::fs::remove_file(&new_p);
                                }
                            }
                            return Err(IngestError::Storage(db_err));
                        }
                        Ok(StreamCommitOutcome::Inserted(item))
                    })
                    .await
                    .map_err(|e| IngestError::Storage(format!("流式提交任务异常：{e}")))??;

                match step {
                    StreamCommitOutcome::Inserted(mut inserted) => {
                        if let Some(ref barrier) = eng.post_insert_barrier {
                            barrier().await;
                        }
                        let outcome = if dir_finalize == "outbound" {
                            eng.ensure_outbound_mirror_for_item_announce(
                                &inserted,
                                None,
                                ExportCasAnnounce::Added(&inserted, &eng.events),
                            )
                            .await
                        } else {
                            eng.export_inbound_for_item_announce(
                                &inserted,
                                ExportCasAnnounce::Added(&inserted, &eng.events),
                            )
                            .await
                        };
                        if let PostCommitExportOutcome::Active(exp_opt) = outcome {
                            if let Some(exp) = exp_opt {
                                inserted.exported_path = Some(exp);
                            }
                            if dir_finalize == "inbound" {
                                if let Some(hook) = &eng.on_inbound_hooks {
                                    hook(inserted.clone());
                                }
                            }
                        }
                        Ok(StreamCommitOutcome::Inserted(inserted))
                    }
                    StreamCommitOutcome::Replayed(mut existing) => {
                        if has_preview
                            && (!existing.has_preview
                                || existing.image_width.is_none()
                                || existing.image_height.is_none())
                        {
                            if let Ok(Some(updated)) = eng.db.mark_transfer_preview_ready_emitting(
                                &existing.id,
                                &existing.sha256,
                                image_width,
                                image_height,
                                Some(&eng.events),
                            ) {
                                existing = updated;
                            }
                        }
                        Ok(StreamCommitOutcome::Replayed(existing))
                    }
                    other => Ok(other),
                }
            });

            let step = owned_commit_task
                .await
                .map_err(|e| IngestError::Storage(format!("流式收尾任务异常：{e}")))??;

            match step {
                StreamCommitOutcome::NeedCrossVolumeStage {
                    src_guard,
                    target_dir,
                } => {
                    cross_attempts += 1;
                    if cross_attempts > 2 {
                        return Err(IngestError::Storage("跨卷暂存发布重试超限".into()));
                    }
                    let copied_guard =
                        stage_cross_volume_copy_temp(src_guard, target_dir, total_bytes).await?;
                    active_guard = Some(copied_guard);
                }
                other => break other,
            }
        };

        match committed {
            StreamCommitOutcome::Replayed(existing) => {
                Ok((hydrate_replay_text(existing, &inline_prefix), true))
            }
            StreamCommitOutcome::Inserted(inserted) => Ok((inserted, false)),
            StreamCommitOutcome::NeedCrossVolumeStage { .. } => unreachable!(),
        }
    }

    pub async fn ingest_local_path(&self, source_path: &Path, channel: &str) -> Result<TransferItem, String> {
        let metadata = tokio::fs::metadata(source_path)
            .await
            .map_err(|e| format!("无法读取所选文件：{e}"))?;
        if !metadata.is_file() {
            return Err("仅支持直接发送文件（文件夹请压缩后发送或放入互通目录）".into());
        }
        let file_name = source_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("未命名文件")
            .to_string();

        let file = tokio::fs::File::open(source_path)
            .await
            .map_err(|e| format!("打开文件失败：{e}"))?;

        let (item, _) = self
            .ingest_stream(
                file,
                IngestMeta {
                    requested_id: None,
                    direction: "outbound".into(),
                    original_name: Some(file_name),
                    content_type_hint: None,
                    expected_sha256: None,
                    expected_size: Some(metadata.len()),
                    device: None,
                    channel: channel.into(),
                    preview_bytes: None,
                },
            )
            .await?;
        Ok(item)
    }

    pub async fn export_to_explicit_root(
        &self,
        blob_path: &Path,
        clean_name: &str,
        direction: &str,
        root_dir: &Path,
    ) -> Option<(String, Option<String>)> {
        self.export_to_explicit_root_with_seq(blob_path, clean_name, direction, root_dir)
            .await
            .map(|(p, fid, _)| (p, fid))
    }

    async fn export_to_explicit_root_with_seq(
        &self,
        blob_path: &Path,
        clean_name: &str,
        direction: &str,
        root_dir: &Path,
    ) -> Option<(String, Option<String>, i64)> {
        let save_dir = if direction == "outbound" {
            root_dir.join(OUTBOX_MIRROR_SUBDIR)
        } else {
            root_dir.to_path_buf()
        };
        if tokio::fs::create_dir_all(&save_dir).await.is_err() {
            return None;
        }

        let stem = Path::new(clean_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
            .to_string();
        let ext = Path::new(clean_name)
            .extension()
            .and_then(|s| s.to_str())
            .map(String::from);
        let src_owned = blob_path.to_path_buf();
        let clean_owned = clean_name.to_string();

        // Stage complete copy in target volume first, capture its exact Win32 file identity BEFORE publishing,
        // then publish atomically without overwriting existing files!
        tokio::task::spawn_blocking(move || {
            let mut src_file = std::fs::File::open(&src_owned).ok()?;
            let stage_tmp = save_dir.join(format!(".airbridge-stage-{}.tmp", Uuid::new_v4()));
            let staged_fid = {
                let mut tmp_out = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&stage_tmp)
                    .ok()?;
                if std::io::copy(&mut src_file, &mut tmp_out).is_err() || tmp_out.sync_data().is_err() {
                    drop(tmp_out);
                    let _ = std::fs::remove_file(&stage_tmp);
                    return None;
                }
                crate::win_shell::win32_file_identity_from_file(&tmp_out).map(|(fid, _)| fid)
            };

            let mut idx = 1u64;
            let published = loop {
                let candidate_name = if idx == 1 {
                    clean_owned.clone()
                } else {
                    match ext.as_deref() {
                        Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
                        _ => format!("{stem} ({idx})"),
                    }
                };
                let target = save_dir.join(candidate_name);
                // `atomic_move_no_overwrite` (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`) atomically renames
                // the fully-written `stage_tmp` to `target` on NTFS, SMB, exFAT, and FAT32 alike — zero partial files!
                match crate::win_shell::atomic_move_no_overwrite(&stage_tmp, &target) {
                    Ok(()) => {
                        let export_seq = crate::db::next_op_seq();
                        let final_fid = staged_fid.or_else(|| {
                            crate::win_shell::win32_file_identity(&target).map(|(fid, _)| fid)
                        });
                        break Some((target.to_string_lossy().into_owned(), final_fid, export_seq));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        idx = match idx.checked_add(1) {
                            Some(n) => n,
                            None => break None,
                        };
                    }
                    Err(_) => break None,
                }
            };
            let _ = std::fs::remove_file(&stage_tmp);
            published
        })
        .await
        .ok()
        .flatten()
    }

    fn utf8_preview_from_prefix(prefix: &[u8]) -> Option<&str> {
        if prefix.is_empty() || prefix.contains(&0) {
            return None;
        }
        match std::str::from_utf8(prefix) {
            Ok(s) => Some(s),
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    std::str::from_utf8(&prefix[..valid]).ok()
                } else {
                    None
                }
            }
        }
    }

    pub fn save_fast_png(img: &image::DynamicImage, out_path: &Path) -> bool {
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        use std::io::Write as _;
        let Some(parent) = out_path.parent() else {
            return false;
        };
        let _ = std::fs::create_dir_all(parent);
        let tmp_path = parent.join(format!(".tmp-png-{}.part", Uuid::new_v4()));
        let Ok(file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        else {
            return false;
        };
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
        let enc_ok = {
            let encoder = PngEncoder::new_with_quality(&mut writer, CompressionType::Fast, FilterType::Sub);
            img.write_with_encoder(encoder).is_ok()
        };
        let flushed_ok = enc_ok && writer.flush().is_ok();
        drop(writer);
        if !flushed_ok {
            let _ = std::fs::remove_file(&tmp_path);
            return false;
        }
        if std::fs::rename(&tmp_path, out_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            return out_path.is_file();
        }
        true
    }

    fn read_image_file_dimensions(path: &Path) -> Option<(u32, u32)> {
        ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()
            .filter(|&(w, h)| w > 0 && h > 0)
    }

    fn read_image_bytes_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
        if bytes.is_empty() {
            return None;
        }
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()
            .filter(|&(w, h)| w > 0 && h > 0)
    }

    pub async fn apply_sidecar_preview_for_row(
        &self,
        id: &str,
        sha256: &str,
        sidecar: Vec<u8>,
    ) -> Option<TransferItem> {
        let existing = self.db.get_transfer_row_only(id).ok().flatten()?;
        if !constant_time_eq(&existing.sha256, sha256) {
            return None;
        }
        let stored_path = PathBuf::from(&existing.stored_path);
        let already_has_preview = existing.has_preview;
        let need_dims = existing.image_width.is_none() || existing.image_height.is_none();
        let previews_dir = self.previews_dir();
        let preview_path = self.preview_path_for(sha256);
        let thumb_path = self.thumb_path_for(sha256);

        let ready_dims = tokio::task::spawn_blocking(move || -> Option<(Option<u32>, Option<u32>)> {
            let _ = std::fs::create_dir_all(&previews_dir);
            let pv_dims = Self::read_image_file_dimensions(&preview_path);
            let th_dims = Self::read_image_file_dimensions(&thumb_path);
            if pv_dims.is_some() && th_dims.is_some() {
                if already_has_preview && !need_dims {
                    return None;
                }
                // Both published PNGs exist with valid headers: read ORIGINAL dimensions from original file or sidecar header
                // (never from downscaled `preview.png`, which caps at 1600px)!
                let orig = if need_dims {
                    Self::read_image_file_dimensions(&stored_path)
                        .or_else(|| Self::read_image_bytes_dimensions(&sidecar))
                } else {
                    None
                };
                return Some((orig.map(|d| d.0), orig.map(|d| d.1)));
            }

            // Missing or corrupted PNG on disk: decode sidecar and atomically overwrite/repair!
            let reader = ImageReader::new(Cursor::new(sidecar)).with_guessed_format().ok()?;
            let img = reader.decode().ok()?;
            let (sidecar_w, sidecar_h) = (img.width(), img.height());
            let (orig_w, orig_h) =
                Self::read_image_file_dimensions(&stored_path).unwrap_or((sidecar_w, sidecar_h));
            if th_dims.is_none() {
                let thumb = if sidecar_w > 320 || sidecar_h > 320 {
                    img.thumbnail(320, 320)
                } else {
                    img.clone()
                };
                if !Self::save_fast_png(&thumb, &thumb_path) {
                    return None;
                }
            }
            if pv_dims.is_none() {
                let resized = if sidecar_w > 1600 || sidecar_h > 1600 {
                    img.thumbnail(1600, 1600)
                } else {
                    img
                };
                if !Self::save_fast_png(&resized, &preview_path) {
                    return None;
                }
            }
            // Verify published preview file header on disk before marking DB ready
            Self::read_image_file_dimensions(&preview_path)?;
            Some((Some(orig_w), Some(orig_h)))
        })
        .await
        .ok()
        .flatten()?;

        self.db
            .mark_transfer_preview_ready_emitting(
                id,
                sha256,
                ready_dims.0,
                ready_dims.1,
                Some(&self.events),
            )
            .ok()
            .flatten()
    }

    async fn prepare_image_preview(
        &self,
        kind: &str,
        ext: &str,
        blob_path: &Path,
        sha256: &str,
        total_bytes: u64,
        sidecar_owned: Option<Vec<u8>>,
    ) -> (bool, Option<u32>, Option<u32>) {
        if kind != "image" {
            return (false, None, None);
        }
        let previews = self.previews_dir();
        let preview_path = self.preview_path_for(sha256);
        let thumb_path = self.thumb_path_for(sha256);
        let blob_owned = blob_path.to_path_buf();
        let ext_lc = ext.to_ascii_lowercase();

        tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(&previews);

            let save_derivatives =
                |img: image::DynamicImage, native_web_fmt: bool| -> bool {
                    let (w, h) = (img.width(), img.height());
                    let can_skip_thumb = native_web_fmt
                        && total_bytes <= 256 * 1024
                        && w <= 320
                        && h <= 320;
                    let can_skip_preview = native_web_fmt
                        && total_bytes <= 4 * 1024 * 1024
                        && w <= 2048
                        && h <= 2048;

                    let thumb_ok = if w > 320 || h > 320 {
                        let thumb = img.thumbnail(320, 320);
                        Self::save_fast_png(&thumb, &thumb_path)
                    } else if !can_skip_thumb {
                        Self::save_fast_png(&img, &thumb_path)
                    } else {
                        true
                    };

                    if can_skip_preview {
                        return thumb_ok;
                    }

                    let resized = if w > 1600 || h > 1600 {
                        img.thumbnail(1600, 1600)
                    } else {
                        img
                    };
                    Self::save_fast_png(&resized, &preview_path)
                };

            // Fast deduplicated path when complete preview (or verified native <=2048px <=4MiB + thumb) already exists
            if Self::read_image_file_dimensions(&preview_path).is_some() {
                let mut thumb_ready = Self::read_image_file_dimensions(&thumb_path).is_some();
                if !thumb_ready {
                    if let Ok(reader) = ImageReader::open(&preview_path) {
                        if let Ok(img) = reader.decode() {
                            let thumb = if img.width() > 320 || img.height() > 320 {
                                img.thumbnail(320, 320)
                            } else {
                                img
                            };
                            thumb_ready = Self::save_fast_png(&thumb, &thumb_path)
                                && Self::read_image_file_dimensions(&thumb_path).is_some();
                        }
                    }
                }
                if thumb_ready {
                    let orig = Self::read_image_file_dimensions(&blob_owned).or_else(|| {
                        sidecar_owned
                            .as_deref()
                            .and_then(Self::read_image_bytes_dimensions)
                    });
                    return (true, orig.map(|d| d.0), orig.map(|d| d.1));
                }
            } else if Self::read_image_file_dimensions(&thumb_path).is_some()
                && total_bytes <= 4 * 1024 * 1024
            {
                if let Ok(reader) = ImageReader::open(&blob_owned).and_then(|r| r.with_guessed_format()) {
                    let is_native = matches!(
                        reader.format(),
                        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
                    );
                    if is_native {
                        if let Ok((w, h)) = reader.into_dimensions() {
                            if w <= 2048 && h <= 2048 {
                                return (true, Some(w), Some(h));
                            }
                        }
                    }
                }
            }

            // 1. Try sidecar bytes if provided (e.g. Shortcut SDR PNG/JPEG for HEIC)
            if let Some(raw_sidecar) = sidecar_owned {
                if let Ok(reader) = ImageReader::new(Cursor::new(raw_sidecar)).with_guessed_format() {
                    if let Ok(img) = reader.decode() {
                        let (sidecar_w, sidecar_h) = (img.width(), img.height());
                        let (orig_w, orig_h) = Self::read_image_file_dimensions(&blob_owned)
                            .unwrap_or((sidecar_w, sidecar_h));
                        if save_derivatives(img, false) {
                            return (true, Some(orig_w), Some(orig_h));
                        }
                    }
                }
            }

            // 2. Try standard pure-Rust `image` crate (PNG, JPEG, WebP, GIF, BMP, ICO)
            if let Ok(reader) = ImageReader::open(&blob_owned) {
                if let Ok(reader) = reader.with_guessed_format() {
                    let is_native = matches!(
                        reader.format(),
                        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
                    );
                    if let Ok(img) = reader.decode() {
                        let (orig_w, orig_h) = (img.width(), img.height());
                        if save_derivatives(img, is_native) {
                            return (true, Some(orig_w), Some(orig_h));
                        }
                    }
                }
            }

            // 3. Fallback to Windows Native WIC (IWICImagingFactory) for HEIC / TIFF / JXR
            if let Ok((rgba, w, h)) = crate::win_shell::decode_image_with_wic(&blob_owned) {
                if let Some(buf) = image::RgbaImage::from_raw(w, h, rgba) {
                    let dyn_img = image::DynamicImage::ImageRgba8(buf);
                    if save_derivatives(dyn_img, false) {
                        return (true, Some(w), Some(h));
                    }
                }
            }

            // SVG does not need raster preview to display in WebView
            if ext_lc == "svg" {
                return (true, None, None);
            }

            (false, None, None)
        })
        .await
        .unwrap_or((false, None, None))
    }
}
