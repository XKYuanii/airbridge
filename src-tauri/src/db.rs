use crate::models::{
    default_capsule_position, AppSettings, BatchAction, DeviceRecord, RealtimeEvent, TransferItem,
    TransferSnapshotRef, INLINE_TEXT_LIMIT,
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

const SCHEMA_VERSION: i32 = 9;

#[derive(Clone, Copy)]
pub enum ExportCasAnnounce<'a> {
    None,
    Added(
        &'a TransferItem,
        &'a tokio::sync::broadcast::Sender<RealtimeEvent>,
    ),
    Updated(&'a tokio::sync::broadcast::Sender<RealtimeEvent>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportCasOutcome {
    Committed,
    OldPathMismatch,
    RecordInvalidated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateMetaOutcome {
    Updated(TransferItem),
    NotFound,
    SnapshotConflict,
}

#[derive(Debug, Default)]
pub struct StagedBlobBatch {
    pub scanned: usize,
    pub max_task_id: i64,
    pub ready: Vec<(i64, PathBuf)>,
}

#[derive(Debug)]
pub(crate) struct ExportCandidate {
    pub path: String,
    pub file_id: Option<String>,
    pub size: i64,
    pub sha256: String,
}

#[derive(Default)]
pub(crate) struct RecyclePlan {
    pub files: Vec<ExportCandidate>,
    pub shared: usize,
    pub skipped: usize,
}

// Lexical only: never resolve a link or touch a possibly offline volume under the DB lock.
pub(crate) fn windows_path_key(path: &str) -> String {
    let path = path.replace('/', "\\");
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let mut parts = Vec::new();
    for part in path.split('\\') {
        match part {
            "" | "." => continue,
            ".." => { parts.pop(); }
            _ => parts.push(part.trim_end_matches([' ', '.'])),
        }
    }
    parts.join("\\").to_uppercase()
}

fn plan_recycle(tx: &rusqlite::Transaction<'_>, files: Vec<ExportCandidate>) -> Result<RecyclePlan, String> {
    let mut plan = RecyclePlan::default();
    if files.is_empty() {
        return Ok(plan);
    }
    // Index both keys. Conflicting evidence (e.g. a path reused for another file)
    // must not allow an arbitrary member of the batch to authorize recycling.
    let mut paths = HashMap::new();
    let mut ids = HashMap::new();
    let mut groups: Vec<(ExportCandidate, bool, bool)> = Vec::new();
    for file in files {
        let key = windows_path_key(&file.path);
        let id = file.file_id.as_deref().filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
        let by_path = paths.get(&key).copied();
        let by_id = id.as_ref().and_then(|s| ids.get(s)).copied();
        let idx = by_path.or(by_id).unwrap_or(groups.len());
        if idx == groups.len() {
            groups.push((file, false, false));
        } else {
            let (first, _, conflict) = &mut groups[idx];
            *conflict |= first.file_id != file.file_id || first.sha256 != file.sha256
                || first.size != file.size || windows_path_key(&first.path) != key;
            if let Some(other) = by_id.filter(|&i| i != idx) {
                groups[other].2 = true;
            }
        }
        paths.insert(key, idx);
        if let Some(id) = id {
            ids.insert(id, idx);
        }
    }
    // Includes archived records, both directions, and legacy rows with only one key.
    let mut stmt = tx.prepare_cached(
        "SELECT exported_path, exported_file_id FROM transfers
         WHERE exported_path IS NOT NULL OR exported_file_id IS NOT NULL",
    ).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let path: Option<String> = row.get(0).map_err(|e| e.to_string())?;
        let id: Option<String> = row.get(1).map_err(|e| e.to_string())?;
        if let Some(&idx) = path.and_then(|p| paths.get(&windows_path_key(&p))) {
            groups[idx].1 = true;
        }
        if let Some(&idx) = id.and_then(|s| ids.get(&s.to_ascii_lowercase())) {
            groups[idx].1 = true;
        }
    }
    for (file, shared, conflict) in groups {
        if shared {
            plan.shared += 1;
        } else if conflict {
            plan.skipped += 1;
        } else {
            plan.files.push(file);
        }
    }
    Ok(plan)
}

static LAST_MIRROR_OP_SEQ: AtomicI64 = AtomicI64::new(0);

pub(crate) fn next_op_seq() -> i64 {
    let now_us = Utc::now().timestamp_micros();
    let mut prev = LAST_MIRROR_OP_SEQ.load(Ordering::Relaxed);
    loop {
        let next = now_us.max(prev.saturating_add(1));
        match LAST_MIRROR_OP_SEQ.compare_exchange_weak(
            prev,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

struct CachedAuth {
    device: DeviceRecord,
    last_persisted: Instant,
}

#[derive(Debug, Clone, Copy)]
pub struct StatusSummaryCounts {
    pub active_total: usize,
    pub inbound: usize,
    pub outbound_pending: usize,
    pub archived: usize,
    pub active_devices: usize,
    pub paired_devices: usize,
}

pub struct Database {
    conn: Mutex<Connection>,
    settings_cache: RwLock<Option<(u64, AppSettings)>>,
    auth_cache: RwLock<HashMap<String, CachedAuth>>,
    status_counts_cache: RwLock<Option<StatusSummaryCounts>>,
    settings_rev: AtomicU64,
    startup_pending_blobs: AtomicBool,
    startup_pending_mirrors: AtomicBool,
    pub settings_epoch: u64,
    pub data_dir: PathBuf,
    default_save_dir: String,
}

pub fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hex::encode(hasher.finalize())
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    type HmacSha256 = Hmac<Sha256>;
    let key = b"airbridge-const-compare";
    let mut mac_a = HmacSha256::new_from_slice(key).expect("HMAC key");
    mac_a.update(a.as_bytes());
    let tag_a = mac_a.finalize().into_bytes();

    let mut mac_b = HmacSha256::new_from_slice(key).expect("HMAC key");
    mac_b.update(b.as_bytes());
    mac_b.verify_slice(&tag_a).is_ok()
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl Database {
    pub fn open(data_dir: &Path, default_save_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("无法创建数据目录：{e}"))?;
        let db_path = data_dir.join("airbridge.sqlite3");
        let conn = Connection::open(&db_path).map_err(|e| format!("无法打开数据库：{e}"))?;
        conn.set_prepared_statement_cache_capacity(64);
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA mmap_size = 134217728;
             PRAGMA cache_size = -16384;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| format!("配置数据库参数失败：{e}"))?;

        let user_ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);

        if user_ver < SCHEMA_VERSION {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| format!("开启数据库迁移事务失败：{e}"))?;
            let had_transfers_table: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'transfers')",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;

            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS settings (
                     key TEXT PRIMARY KEY,
                     value TEXT NOT NULL
                 );

                 CREATE TABLE IF NOT EXISTS devices (
                     device_id TEXT PRIMARY KEY,
                     name TEXT NOT NULL,
                     token_hash TEXT NOT NULL UNIQUE,
                     token_hint TEXT NOT NULL,
                     created_at TEXT NOT NULL,
                     last_seen_at TEXT,
                     revoked_at TEXT
                 );

                 CREATE TABLE IF NOT EXISTS device_sessions (
                     token_hash TEXT PRIMARY KEY,
                     device_id TEXT NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
                     label TEXT NOT NULL,
                     created_at TEXT NOT NULL
                 );

                 CREATE TABLE IF NOT EXISTS pending_blob_deletes (
                     task_id INTEGER PRIMARY KEY AUTOINCREMENT,
                     stored_path TEXT NOT NULL,
                     trash_path TEXT,
                     renamed INTEGER NOT NULL DEFAULT 0
                 );

                 CREATE TABLE IF NOT EXISTS pending_mirror_deletes (
                     mirror_path TEXT PRIMARY KEY,
                     expected_size INTEGER,
                     expected_sha256 TEXT,
                     expected_file_id TEXT,
                     op_seq INTEGER NOT NULL DEFAULT 0,
                     expected_parent TEXT
                 );

                 CREATE TABLE IF NOT EXISTS pairing_codes (
                     code_hash TEXT PRIMARY KEY,
                     device_id TEXT NOT NULL,
                     expires_at INTEGER NOT NULL,
                     used INTEGER NOT NULL DEFAULT 0,
                     FOREIGN KEY(device_id) REFERENCES devices(device_id) ON DELETE CASCADE
                 );

                 CREATE TABLE IF NOT EXISTS transfers (
                     id TEXT PRIMARY KEY,
                     direction TEXT NOT NULL,
                     kind TEXT NOT NULL,
                     name TEXT NOT NULL,
                     mime_type TEXT NOT NULL,
                     size_bytes INTEGER NOT NULL,
                     sha256 TEXT NOT NULL,
                     stored_path TEXT NOT NULL,
                     exported_path TEXT,
                     exported_file_id TEXT,
                     has_preview INTEGER NOT NULL DEFAULT 0,
                     text_preview TEXT,
                     image_width INTEGER,
                     image_height INTEGER,
                     device_id TEXT,
                     device_name TEXT,
                     channel TEXT NOT NULL,
                     acknowledged_at TEXT,
                     pinned INTEGER NOT NULL DEFAULT 0,
                     rotation_deg INTEGER NOT NULL DEFAULT 0,
                     created_at TEXT NOT NULL,
                     archived_at TEXT
                 );",
            )
            .map_err(|e| format!("初始化数据库结构失败：{e}"))?;

            if had_transfers_table {
                let has_archive: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('transfers') WHERE name = 'archived_at')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if !has_archive {
                    tx.execute("ALTER TABLE transfers ADD COLUMN archived_at TEXT", [])
                        .map_err(|e| format!("升级归档字段失败：{e}"))?;
                }
                let has_exp_fid: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('transfers') WHERE name = 'exported_file_id')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if !has_exp_fid {
                    tx.execute("ALTER TABLE transfers ADD COLUMN exported_file_id TEXT", [])
                        .map_err(|e| format!("升级镜像身份字段失败：{e}"))?;
                }
                let has_pm_sha: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_mirror_deletes') WHERE name = 'expected_sha256')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if !has_pm_sha {
                    tx.execute(
                        "ALTER TABLE pending_mirror_deletes ADD COLUMN expected_sha256 TEXT",
                        [],
                    )
                    .map_err(|e| format!("升级镜像校验字段失败：{e}"))?;
                }
                let has_pm_fid: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_mirror_deletes') WHERE name = 'expected_file_id')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if !has_pm_fid {
                    tx.execute(
                        "ALTER TABLE pending_mirror_deletes ADD COLUMN expected_file_id TEXT",
                        [],
                    )
                    .map_err(|e| format!("升级镜像文件标识字段失败：{e}"))?;
                }
                let has_pm_seq: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_mirror_deletes') WHERE name = 'op_seq')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if !has_pm_seq {
                    tx.execute(
                        "ALTER TABLE pending_mirror_deletes ADD COLUMN op_seq INTEGER NOT NULL DEFAULT 0",
                        [],
                    )
                    .map_err(|e| format!("升级镜像序号字段失败：{e}"))?;
                }
                tx.execute_batch(
                    "DROP TRIGGER IF EXISTS trg_transfers_fts_ai;
                     DROP TRIGGER IF EXISTS trg_transfers_fts_ad;
                     DROP TRIGGER IF EXISTS trg_transfers_fts_au;
                     DROP TABLE IF EXISTS transfers_fts;",
                )
                .map_err(|e| format!("清理旧版索引触发器失败：{e}"))?;
            }

            let has_pm_parent: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_mirror_deletes') WHERE name = 'expected_parent')",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if !has_pm_parent {
                tx.execute(
                    "ALTER TABLE pending_mirror_deletes ADD COLUMN expected_parent TEXT",
                    [],
                )
                .map_err(|e| format!("升级导出回滚父目录字段失败：{e}"))?;
            }

            let has_pb_task_id: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_blob_deletes') WHERE name = 'task_id')",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if !has_pb_task_id {
                let has_pb_trash: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_blob_deletes') WHERE name = 'trash_path')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                tx.execute(
                    "ALTER TABLE pending_blob_deletes RENAME TO pending_blob_deletes_legacy",
                    [],
                )
                .map_err(|e| format!("重命名旧版待删原件表失败：{e}"))?;
                tx.execute_batch(
                    "CREATE TABLE pending_blob_deletes (
                         task_id INTEGER PRIMARY KEY AUTOINCREMENT,
                         stored_path TEXT NOT NULL,
                         trash_path TEXT,
                         renamed INTEGER NOT NULL DEFAULT 0
                     );",
                )
                .map_err(|e| format!("重建待删原件任务表失败：{e}"))?;
                if has_pb_trash {
                    tx.execute(
                        "INSERT INTO pending_blob_deletes (stored_path, trash_path, renamed)
                         SELECT stored_path,
                                CASE WHEN trash_path IS NOT NULL AND trash_path != '' THEN trash_path ELSE NULL END,
                                CASE WHEN trash_path IS NOT NULL AND trash_path != '' THEN 1 ELSE 0 END
                         FROM pending_blob_deletes_legacy",
                        [],
                    )
                    .map_err(|e| format!("迁移待删原件任务数据失败：{e}"))?;
                } else {
                    tx.execute(
                        "INSERT INTO pending_blob_deletes (stored_path, trash_path, renamed)
                         SELECT stored_path, NULL, 0 FROM pending_blob_deletes_legacy",
                        [],
                    )
                    .map_err(|e| format!("迁移旧版待删原件路径失败：{e}"))?;
                }
                tx.execute("DROP TABLE pending_blob_deletes_legacy", [])
                    .map_err(|e| format!("清理旧版待删原件临时表失败：{e}"))?;
            }

            tx.execute_batch(
                "DROP INDEX IF EXISTS idx_transfers_archived;
                 CREATE INDEX IF NOT EXISTS idx_pending_blob_deletes_stored_path ON pending_blob_deletes(stored_path);
                 CREATE INDEX IF NOT EXISTS idx_transfers_created ON transfers(created_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_transfers_direction ON transfers(direction, created_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_transfers_sha256 ON transfers(sha256);
                 CREATE INDEX IF NOT EXISTS idx_transfers_active_cursor ON transfers(pinned DESC, created_at DESC, id DESC) WHERE archived_at IS NULL;
                 CREATE INDEX IF NOT EXISTS idx_transfers_active_dir_cursor ON transfers(direction, pinned DESC, created_at DESC, id DESC) WHERE archived_at IS NULL;
                 CREATE INDEX IF NOT EXISTS idx_transfers_archived_cursor ON transfers(pinned DESC, created_at DESC, id DESC) WHERE archived_at IS NOT NULL;
                 CREATE INDEX IF NOT EXISTS idx_transfers_active_ack ON transfers(direction, acknowledged_at) WHERE archived_at IS NULL;
                 CREATE INDEX IF NOT EXISTS idx_transfers_outbound_unacked ON transfers(created_at DESC) WHERE archived_at IS NULL AND direction = 'outbound' AND acknowledged_at IS NULL;
                 CREATE INDEX IF NOT EXISTS idx_transfers_stored_path ON transfers(stored_path);
                 CREATE INDEX IF NOT EXISTS idx_transfers_active_exported_path ON transfers(exported_path) WHERE archived_at IS NULL AND exported_path IS NOT NULL;",
            )
            .map_err(|e| e.to_string())?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| format!("提交数据库迁移事务失败：{e}"))?;

            // One-time migration cleanup for any v6 `.gc-*.del` files that predated `trash_path` persistence
            let blobs_root = data_dir.join("blobs");
            if blobs_root.is_dir() {
                if let Ok(subdirs) = std::fs::read_dir(&blobs_root) {
                    for sub in subdirs.flatten() {
                        if let Ok(files) = std::fs::read_dir(sub.path()) {
                            for entry in files.flatten() {
                                if let Some(fname) = entry.file_name().to_str() {
                                    if fname.starts_with(".gc-") && fname.ends_with(".del") {
                                        let _ = std::fs::remove_file(entry.path());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // O(1) existence check only — physical recovery runs asynchronously in bounded cursor batches
        // via `TransferEngine` so startup latency never scales with backlog size!
        let has_pending_blobs: bool = conn
            .query_row("SELECT EXISTS(SELECT 1 FROM pending_blob_deletes)", [], |r| r.get(0))
            .unwrap_or(false);
        let has_pending_mirrors: bool = conn
            .query_row("SELECT EXISTS(SELECT 1 FROM pending_mirror_deletes)", [], |r| r.get(0))
            .unwrap_or(false);

        let prev_epoch: u64 = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'settings_epoch'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let now_us = Utc::now().timestamp_micros().max(1) as u64;
        let next_epoch = now_us.max(prev_epoch.saturating_add(1));
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('settings_epoch', ?1)",
            params![next_epoch.to_string()],
        )
        .map_err(|e| e.to_string())?;

        let db = Self {
            conn: Mutex::new(conn),
            settings_cache: RwLock::new(None),
            auth_cache: RwLock::new(HashMap::new()),
            status_counts_cache: RwLock::new(None),
            settings_rev: AtomicU64::new(0),
            startup_pending_blobs: AtomicBool::new(has_pending_blobs),
            startup_pending_mirrors: AtomicBool::new(has_pending_mirrors),
            settings_epoch: next_epoch,
            data_dir: data_dir.to_path_buf(),
            default_save_dir: default_save_dir.to_string_lossy().into_owned(),
        };
        let _ = db.get_settings()?;
        Ok(db)
    }

    pub fn take_startup_maintenance(&self) -> (bool, bool) {
        (
            self.startup_pending_blobs.swap(false, Ordering::AcqRel),
            self.startup_pending_mirrors.swap(false, Ordering::AcqRel),
        )
    }

    #[inline]
    fn clear_auth_cache(&self) {
        if let Ok(mut w) = self.auth_cache.write() {
            w.clear();
        }
    }

    #[inline]
    fn invalidate_status_counts(&self) {
        if let Ok(mut w) = self.status_counts_cache.write() {
            *w = None;
        }
    }

    pub fn get_settings(&self) -> Result<AppSettings, String> {
        self.get_settings_with_rev().map(|(_, s)| s)
    }

    pub fn get_settings_with_rev(&self) -> Result<(u64, AppSettings), String> {
        if let Ok(guard) = self.settings_cache.read() {
            if let Some((rev, ref cached)) = *guard {
                return Ok((rev, cached.clone()));
            }
        }

        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        // Double-check under `conn` lock so two concurrent cold callers never mint out-of-order revisions
        if let Ok(guard) = self.settings_cache.read() {
            if let Some((rev, ref cached)) = *guard {
                return Ok((rev, cached.clone()));
            }
        }
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'app_settings'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some(json_str) = raw {
            if let Ok(mut parsed) = serde_json::from_str::<AppSettings>(&json_str) {
                let saved_lang: Option<String> = conn
                    .query_row(
                        "SELECT value FROM settings WHERE key = 'ui_language'",
                        [],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| e.to_string())?;

                if !matches!(parsed.language.as_str(), "zh" | "en") {
                    parsed.language = match saved_lang.as_deref() {
                        Some("zh") => "zh".into(),
                        Some("en") => "en".into(),
                        _ => crate::win_shell::detect_system_ui_language().into(),
                    };
                    let serialized = serde_json::to_string(&parsed).map_err(|e| e.to_string())?;
                    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                    tx.execute(
                        "INSERT OR REPLACE INTO settings (key, value) VALUES ('app_settings', ?1)",
                        params![serialized],
                    )
                    .map_err(|e| e.to_string())?;
                    tx.execute(
                        "INSERT OR REPLACE INTO settings (key, value) VALUES ('ui_language', ?1)",
                        params![parsed.language],
                    )
                    .map_err(|e| e.to_string())?;
                    tx.commit().map_err(|e| e.to_string())?;
                } else if saved_lang.as_deref() != Some(parsed.language.as_str()) {
                    // Backfill `ui_language` sidecar key for existing v1.4.0 DBs atomically
                    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                    tx.execute(
                        "INSERT OR REPLACE INTO settings (key, value) VALUES ('ui_language', ?1)",
                        params![parsed.language],
                    )
                    .map_err(|e| e.to_string())?;
                    tx.commit().map_err(|e| e.to_string())?;
                }
                let rev = self.settings_rev.fetch_add(1, Ordering::SeqCst) + 1;
                if let Ok(mut w) = self.settings_cache.write() {
                    *w = Some((rev, parsed.clone()));
                }
                drop(conn);
                return Ok((rev, parsed));
            }
        }

        let detected_lang: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'ui_language'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .filter(|v| matches!(v.as_str(), "zh" | "en"))
            .unwrap_or_else(|| crate::win_shell::detect_system_ui_language().into());

        let defaults = AppSettings {
            listen_lan: true,
            port: 54880,
            capsule_banner: true,
            capsule_position: default_capsule_position(),
            auto_clipboard: true,
            auto_save_files: true,
            save_dir: self.default_save_dir.clone(),
            theme_mode: "system".into(),
            palette: "apple-blue".into(),
            language: detected_lang,
            bark_url: String::new(),
            tailscale_domain: String::new(),
            webdav_enabled: true,
        };
        let serialized = serde_json::to_string(&defaults).map_err(|e| e.to_string())?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('app_settings', ?1)",
            params![serialized],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('ui_language', ?1)",
            params![defaults.language],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        let rev = self.settings_rev.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut w) = self.settings_cache.write() {
            *w = Some((rev, defaults.clone()));
        }
        drop(conn);
        Ok((rev, defaults))
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<(), String> {
        self.save_settings_with_rev(settings).map(|_| ())
    }

    pub fn save_settings_with_rev(&self, settings: &AppSettings) -> Result<u64, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let serialized = serde_json::to_string(settings).map_err(|e| e.to_string())?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('app_settings', ?1)",
            params![serialized],
        )
        .map_err(|e| e.to_string())?;
        if matches!(settings.language.as_str(), "zh" | "en") {
            tx.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('ui_language', ?1)",
                params![settings.language],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        let rev = self.settings_rev.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut w) = self.settings_cache.write() {
            *w = Some((rev, settings.clone()));
        }
        drop(conn);
        Ok(rev)
    }

    pub fn create_device(&self, name: &str) -> Result<(DeviceRecord, String), String> {
        let cleaned = name.trim();
        if cleaned.is_empty() || cleaned.chars().count() > 80 {
            return Err("设备名称需在 1 到 80 个字符之间".into());
        }
        let device_id = Uuid::new_v4().to_string();
        let mut rng = rand::thread_rng();
        let raw_bytes: [u8; 18] = rng.gen();
        let token = format!("ab_{}", hex::encode(raw_bytes));
        let token_hash = sha256_hex(token.as_bytes());
        let token_hint = format!("{}…{}", &token[..7], &token[token.len() - 4..]);
        let created_at = now_iso();

        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO devices (device_id, name, token_hash, token_hint, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![device_id, cleaned, token_hash, token_hint, created_at],
        )
        .map_err(|e| format!("创建设备失败：{e}"))?;
        self.clear_auth_cache();
        self.invalidate_status_counts();

        Ok((
            DeviceRecord {
                device_id,
                name: cleaned.to_string(),
                token_hint,
                created_at,
                last_seen_at: None,
                revoked_at: None,
            },
            token,
        ))
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT device_id, name, token_hint, created_at, last_seen_at, revoked_at
                 FROM devices ORDER BY revoked_at IS NOT NULL ASC, created_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(DeviceRecord {
                    device_id: row.get(0)?,
                    name: row.get(1)?,
                    token_hint: row.get(2)?,
                    created_at: row.get(3)?,
                    last_seen_at: row.get(4)?,
                    revoked_at: row.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn issue_pairing_code(&self, device_id: &str, ttl_secs: i64) -> Result<(String, i64), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let active: Option<i32> = conn
            .query_row(
                "SELECT 1 FROM devices WHERE device_id = ?1 AND revoked_at IS NULL",
                params![device_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if active.is_none() {
            return Err("设备不存在或已吊销".into());
        }

        let now = Utc::now().timestamp();
        conn.execute(
            "DELETE FROM pairing_codes WHERE expires_at <= ?1 OR (used > 0 AND used + 90 <= ?1)",
            [now],
        ).map_err(|e| e.to_string())?;

        let expires_at = now + ttl_secs;
        loop {
            let code = format!("{:06}", rand::thread_rng().gen_range(100_000..1_000_000));
            let inserted = conn.execute(
                "INSERT INTO pairing_codes (code_hash, device_id, expires_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(code_hash) DO NOTHING",
                params![sha256_hex(code.as_bytes()), device_id, expires_at],
            ).map_err(|e| e.to_string())?;
            if inserted == 1 {
                return Ok((code, expires_at));
            }
        }
    }

    fn mint_session(conn: &Connection, device_id: &str, prefix: &str, label: &str) -> Result<String, String> {
        let token = format!("{prefix}{}", hex::encode(rand::thread_rng().gen::<[u8; 18]>()));
        let inserted = conn.execute(
            "INSERT INTO device_sessions (token_hash, device_id, label, created_at)
             SELECT ?1, device_id, ?3, ?4 FROM devices WHERE device_id = ?2 AND revoked_at IS NULL",
            params![sha256_hex(token.as_bytes()), device_id, label, now_iso()],
        ).map_err(|e| e.to_string())?;
        if inserted == 0 {
            return Err("设备不存在或已吊销".into());
        }
        Ok(token)
    }

    pub fn issue_shortcut_token(&self, device_id: &str) -> Result<String, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tok = Self::mint_session(&conn, device_id, "ab_sc_", "shortcut")?;
        self.clear_auth_cache();
        Ok(tok)
    }

    pub fn redeem_pairing_code(&self, code: &str) -> Result<(DeviceRecord, String), String> {
        let cleaned = code.trim();
        if cleaned.len() != 6 || !cleaned.chars().all(|c| c.is_ascii_digit()) {
            return Err("请输入 6 位数字配对码".into());
        }
        let code_hash = sha256_hex(cleaned.as_bytes());
        let now = Utc::now().timestamp();

        let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        let device_id: Option<String> = tx
            .query_row(
                "SELECT device_id FROM pairing_codes
                 WHERE code_hash = ?1 AND expires_at > ?2 AND (used = 0 OR used + 90 > ?2)",
                params![code_hash, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let Some(device_id) = device_id else {
            return Err("配对码无效或已过期，请在电脑端重新生成".into());
        };

        tx.execute(
            "UPDATE pairing_codes SET used = ?2 WHERE code_hash = ?1 AND used = 0",
            params![code_hash, now],
        )
        .map_err(|e| e.to_string())?;

        // used stores the first redemption timestamp. Old used=1 codes stay expired.
        let session_token = Self::mint_session(&tx, &device_id, "abs_", "browser")?;
        let now_str = now_iso();
        tx.execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE device_id = ?2",
            params![now_str, device_id],
        )
        .map_err(|e| e.to_string())?;

        let record = tx
            .query_row(
                "SELECT device_id, name, token_hint, created_at, last_seen_at, revoked_at
                 FROM devices WHERE device_id = ?1 AND revoked_at IS NULL",
                params![device_id],
                |row| {
                    Ok(DeviceRecord {
                        device_id: row.get(0)?,
                        name: row.get(1)?,
                        token_hint: row.get(2)?,
                        created_at: row.get(3)?,
                        last_seen_at: row.get(4)?,
                        revoked_at: row.get(5)?,
                    })
                },
            )
            .map_err(|_| "设备已吊销".to_string())?;

        tx.commit().map_err(|e| e.to_string())?;
        self.clear_auth_cache();
        self.invalidate_status_counts();
        Ok((record, session_token))
    }

    pub fn authenticate_token(&self, raw_token: &str) -> Result<DeviceRecord, String> {
        let cleaned = raw_token.trim();
        if cleaned.is_empty() {
            return Err("缺少设备访问凭据".into());
        }
        let token_hash = sha256_hex(cleaned.as_bytes());

        if let Ok(guard) = self.auth_cache.read() {
            if let Some(cached) = guard.get(&token_hash) {
                if cached.last_persisted.elapsed() < Duration::from_secs(30) {
                    return Ok(cached.device.clone());
                }
            }
        }

        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;

        // Check primary device token first
        let mut found: Option<DeviceRecord> = conn
            .prepare_cached(
                "SELECT device_id, name, token_hint, created_at, last_seen_at, revoked_at
                 FROM devices WHERE token_hash = ?1 AND revoked_at IS NULL",
            )
            .map_err(|e| e.to_string())?
            .query_row(params![token_hash], |row| {
                Ok(DeviceRecord {
                    device_id: row.get(0)?,
                    name: row.get(1)?,
                    token_hint: row.get(2)?,
                    created_at: row.get(3)?,
                    last_seen_at: row.get(4)?,
                    revoked_at: row.get(5)?,
                })
            })
            .optional()
            .map_err(|e| e.to_string())?;

        if found.is_none() {
            // Check redeemed browser/session tokens
            found = conn
                .prepare_cached(
                    "SELECT d.device_id, d.name, d.token_hint, d.created_at, d.last_seen_at, d.revoked_at
                     FROM device_sessions s
                     JOIN devices d ON d.device_id = s.device_id
                     WHERE s.token_hash = ?1 AND d.revoked_at IS NULL",
                )
                .map_err(|e| e.to_string())?
                .query_row(params![token_hash], |row| {
                    Ok(DeviceRecord {
                        device_id: row.get(0)?,
                        name: row.get(1)?,
                        token_hint: row.get(2)?,
                        created_at: row.get(3)?,
                        last_seen_at: row.get(4)?,
                        revoked_at: row.get(5)?,
                    })
                })
                .optional()
                .map_err(|e| e.to_string())?;
        }

        let Some(mut device) = found else {
            return Err("设备凭据无效或已吊销，请重新配对".into());
        };

        let was_unseen = device.last_seen_at.is_none();
        let now = now_iso();
        let persisted_ok = conn
            .prepare_cached("UPDATE devices SET last_seen_at = ?1 WHERE device_id = ?2")
            .and_then(|mut st| st.execute(params![&now, &device.device_id]))
            .is_ok();
        if persisted_ok {
            device.last_seen_at = Some(now);
            if was_unseen {
                self.invalidate_status_counts();
            }
            if let Ok(mut w) = self.auth_cache.write() {
                if w.len() >= 256 {
                    w.clear();
                }
                w.insert(
                    token_hash,
                    CachedAuth {
                        device: device.clone(),
                        last_persisted: Instant::now(),
                    },
                );
            }
        }
        Ok(device)
    }

    pub fn revoke_session_token(&self, raw_token: &str) -> Result<(), String> {
        let cleaned = raw_token.trim();
        if cleaned.is_empty() {
            return Ok(());
        }
        let token_hash = sha256_hex(cleaned.as_bytes());
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "DELETE FROM device_sessions WHERE token_hash = ?1 AND label = 'browser'",
            params![token_hash],
        )
        .map_err(|e| e.to_string())?;
        self.clear_auth_cache();
        Ok(())
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let now = now_iso();
        conn.execute(
            "UPDATE devices SET revoked_at = ?1 WHERE device_id = ?2 AND revoked_at IS NULL",
            params![now, device_id],
        )
        .map_err(|e| e.to_string())?;
        let _ = conn.execute("DELETE FROM pairing_codes WHERE device_id = ?1", params![device_id]);
        self.clear_auth_cache();
        self.invalidate_status_counts();
        Ok(())
    }

    pub fn delete_device_record(&self, device_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM devices WHERE device_id = ?1", params![device_id])
            .map_err(|e| e.to_string())?;
        self.clear_auth_cache();
        self.invalidate_status_counts();
        Ok(())
    }

    fn query_row_in_conn(conn: &Connection, id: &str) -> Result<Option<TransferItem>, String> {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                        exported_path, has_preview, text_preview, image_width, image_height,
                        device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
                 FROM transfers WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_row(params![id], Self::map_transfer_row)
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn get_transfer_row_only(&self, id: &str) -> Result<Option<TransferItem>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        Self::query_row_in_conn(&conn, id)
    }

    pub fn get_transfer(&self, id: &str) -> Result<Option<TransferItem>, String> {
        let mut opt = self.get_transfer_row_only(id)?;
        if let Some(ref mut it) = opt {
            Self::hydrate_inline_text(it);
        }
        Ok(opt)
    }

    pub fn insert_transfer(&self, item: &TransferItem) -> Result<(), String> {
        let exported_fid = item
            .exported_path
            .as_deref()
            .and_then(|p| crate::win_shell::win32_file_identity(Path::new(p)).map(|(fid, _)| fid));
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO transfers (
                    id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                    exported_path, exported_file_id, has_preview, text_preview, image_width, image_height,
                    device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            )
            .map_err(|e| format!("准备保存传输记录失败：{e}"))?;
        stmt.execute(params![
            item.id,
            item.direction,
            item.kind,
            item.name,
            item.mime_type,
            item.size_bytes,
            item.sha256,
            item.stored_path,
            item.exported_path,
            exported_fid,
            i32::from(item.has_preview),
            item.text_preview,
            item.image_width,
            item.image_height,
            item.device_id,
            item.device_name,
            item.channel,
            item.acknowledged_at,
            i32::from(item.pinned),
            item.rotation_deg,
            item.created_at,
            item.archived_at,
        ])
        .map_err(|e| format!("保存传输记录失败：{e}"))?;
        self.invalidate_status_counts();
        Ok(())
    }

    pub fn list_transfers(
        &self,
        direction: Option<&str>,
        kind: Option<&str>,
        query: Option<&str>,
        limit: usize,
        archived: Option<bool>,
    ) -> Result<Vec<TransferItem>, String> {
        self.list_transfers_paged(direction, kind, query, limit, 0, archived)
    }

    pub fn list_transfers_paged(
        &self,
        direction: Option<&str>,
        kind: Option<&str>,
        query: Option<&str>,
        limit: usize,
        offset: usize,
        archived: Option<bool>,
    ) -> Result<Vec<TransferItem>, String> {
        self.list_transfers_cursor(direction, kind, query, limit, offset, archived, None)
    }

    pub fn list_transfers_cursor(
        &self,
        direction: Option<&str>,
        kind: Option<&str>,
        query: Option<&str>,
        limit: usize,
        offset: usize,
        archived: Option<bool>,
        cursor: Option<(bool, &str, &str)>,
    ) -> Result<Vec<TransferItem>, String> {
        self.list_transfers_cursor_opts(
            direction, kind, query, limit, offset, archived, cursor, true,
        )
    }

    fn escape_like_literal(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len() + 4);
        for ch in raw.chars() {
            if matches!(ch, '\\' | '%' | '_') {
                out.push('\\');
            }
            out.push(ch);
        }
        out
    }

    fn build_list_transfers_query(
        direction: Option<&str>,
        kind: Option<&str>,
        query: Option<&str>,
        limit: usize,
        offset: usize,
        archived: Option<bool>,
        cursor: Option<(bool, &str, &str)>,
    ) -> (String, Vec<rusqlite::types::Value>) {
        let mut sql = String::from(
            "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                    exported_path, has_preview, text_preview, image_width, image_height,
                    device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
             FROM transfers WHERE 1=1",
        );
        let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();

        match archived {
            Some(true) => sql.push_str(" AND archived_at IS NOT NULL"),
            Some(false) => sql.push_str(" AND archived_at IS NULL"),
            None => {}
        }
        if let Some(dir) = direction.filter(|s| !s.is_empty() && *s != "all") {
            sql.push_str(" AND direction = ?");
            bind_vals.push(dir.to_string().into());
        }
        if let Some(k) = kind.filter(|s| !s.is_empty() && *s != "all") {
            match k {
                "text" => {
                    sql.push_str(" AND kind IN ('text', 'code')");
                }
                "other" => {
                    sql.push_str(" AND kind NOT IN ('image', 'video', 'pdf', 'text', 'code')");
                }
                _ => {
                    sql.push_str(" AND kind = ?");
                    bind_vals.push(k.to_string().into());
                }
            }
        }
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let q_ascii_lower = q.to_ascii_lowercase();
            let escaped = Self::escape_like_literal(&q_ascii_lower);
            let pat = format!("%{escaped}%");
            sql.push_str(" AND (name LIKE ? ESCAPE '\\' OR text_preview LIKE ? ESCAPE '\\')");
            bind_vals.push(pat.clone().into());
            bind_vals.push(pat.into());
        }
        if let Some((c_pinned, c_created, c_id)) = cursor {
            let p_val = i64::from(c_pinned);
            sql.push_str(" AND (pinned, created_at, id) < (?, ?, ?)");
            bind_vals.push(p_val.into());
            bind_vals.push(c_created.to_string().into());
            bind_vals.push(c_id.to_string().into());
        }

        sql.push_str(" ORDER BY pinned DESC, created_at DESC, id DESC LIMIT ? OFFSET ?");
        bind_vals.push((limit.min(500) as i64).into());
        bind_vals.push((if cursor.is_some() { 0 } else { offset } as i64).into());
        (sql, bind_vals)
    }

    pub fn explain_list_transfers_plan(
        &self,
        direction: Option<&str>,
        kind: Option<&str>,
        query: Option<&str>,
        limit: usize,
        offset: usize,
        archived: Option<bool>,
        cursor: Option<(bool, &str, &str)>,
    ) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let (sql, bind_vals) = Self::build_list_transfers_query(
            direction, kind, query, limit, offset, archived, cursor,
        );
        let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&explain_sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bind_vals), |r| r.get::<_, String>(3))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn list_transfers_cursor_opts(
        &self,
        direction: Option<&str>,
        kind: Option<&str>,
        query: Option<&str>,
        limit: usize,
        offset: usize,
        archived: Option<bool>,
        cursor: Option<(bool, &str, &str)>,
        hydrate_text: bool,
    ) -> Result<Vec<TransferItem>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let (sql, bind_vals) = Self::build_list_transfers_query(
            direction, kind, query, limit, offset, archived, cursor,
        );

        let mut list = {
            let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind_vals), Self::map_transfer_row)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };
        drop(conn);
        if hydrate_text {
            for item in &mut list {
                Self::hydrate_inline_text(item);
            }
        }
        Ok(list)
    }

    /// Unbounded active outbound query (never capped at 500) so directory migration handles arbitrary history sizes.
    pub fn list_all_active_outbound(&self) -> Result<Vec<(TransferItem, Option<String>)>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                        exported_path, has_preview, text_preview, image_width, image_height,
                        device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at,
                        exported_file_id
                 FROM transfers
                 WHERE archived_at IS NULL AND direction = 'outbound'
                 ORDER BY created_at DESC, rowid DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let item = Self::map_transfer_row(row)?;
                let exp_fid: Option<String> = row.get(21)?;
                Ok((item, exp_fid))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    /// Fast indexed lookup of active outbound items that currently hold an `exported_path` (used when `auto_save_files` is disabled).
    pub fn list_active_outbound_with_mirrors(&self) -> Result<Vec<(TransferItem, Option<String>)>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                        exported_path, has_preview, text_preview, image_width, image_height,
                        device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at,
                        exported_file_id
                 FROM transfers
                 WHERE archived_at IS NULL AND direction = 'outbound' AND exported_path IS NOT NULL
                 ORDER BY created_at DESC, rowid DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let item = Self::map_transfer_row(row)?;
                let exp_fid: Option<String> = row.get(21)?;
                Ok((item, exp_fid))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn next_unacknowledged_outbound_row_only(&self, latest_fallback: bool) -> Result<Option<TransferItem>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let unacked = conn
            .prepare_cached(
                "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                        exported_path, has_preview, text_preview, image_width, image_height,
                        device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
                 FROM transfers
                 WHERE archived_at IS NULL AND direction = 'outbound' AND acknowledged_at IS NULL
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
            )
            .map_err(|e| e.to_string())?
            .query_row([], Self::map_transfer_row)
            .optional()
            .map_err(|e| e.to_string())?;

        if unacked.is_some() || !latest_fallback {
            Ok(unacked)
        } else {
            conn.prepare_cached(
                "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                        exported_path, has_preview, text_preview, image_width, image_height,
                        device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
                 FROM transfers
                 WHERE archived_at IS NULL AND direction = 'outbound'
                 ORDER BY created_at DESC LIMIT 1",
            )
            .map_err(|e| e.to_string())?
            .query_row([], Self::map_transfer_row)
            .optional()
            .map_err(|e| e.to_string())
        }
    }

    pub fn next_unacknowledged_outbound(&self, latest_fallback: bool) -> Result<Option<TransferItem>, String> {
        let mut found = self.next_unacknowledged_outbound_row_only(latest_fallback)?;
        if let Some(ref mut it) = found {
            Self::hydrate_inline_text(it);
        }
        Ok(found)
    }

    pub fn is_blob_referenced(&self, stored_path: &Path) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM transfers WHERE stored_path = ?1)")
            .map_err(|e| e.to_string())?;
        let exists = stmt
            .query_row([stored_path.to_string_lossy().as_ref()], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        Ok(exists)
    }

    pub fn acknowledge_transfer(&self, id: &str) -> Result<Option<TransferItem>, String> {
        self.acknowledge_transfer_emitting(id, None)
    }

    pub fn acknowledge_transfer_emitting(
        &self,
        id: &str,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<Option<TransferItem>, String> {
        let now = now_iso();
        let mut item = {
            let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            let prev_unacked: Option<bool> = conn
                .query_row(
                    "SELECT acknowledged_at IS NULL FROM transfers WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if prev_unacked.is_none() {
                return Ok(None);
            }
            let mut stmt = conn
                .prepare_cached(
                    "UPDATE transfers
                     SET acknowledged_at = COALESCE(acknowledged_at, ?1)
                     WHERE id = ?2
                     RETURNING id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                               exported_path, has_preview, text_preview, image_width, image_height,
                               device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at",
                )
                .map_err(|e| e.to_string())?;
            let row = stmt
                .query_row(params![now, id], Self::map_transfer_row)
                .optional()
                .map_err(|e| e.to_string())?;
            if prev_unacked == Some(true) && row.is_some() {
                self.invalidate_status_counts();
            }
            if let (Some(ref r), Some(ev_tx)) = (&row, events) {
                let _ = ev_tx.send(RealtimeEvent::TransferUpdated(r.clone()));
            }
            row
        };
        if let Some(ref mut it) = item {
            Self::hydrate_inline_text(it);
        }
        Ok(item)
    }

    pub fn acknowledge_outbound_snapshot(
        &self,
        id: &str,
        sha256: &str,
        created_at: &str,
    ) -> Result<Option<TransferItem>, String> {
        self.acknowledge_outbound_snapshot_emitting(id, sha256, created_at, None)
    }

    pub fn acknowledge_outbound_snapshot_emitting(
        &self,
        id: &str,
        sha256: &str,
        created_at: &str,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<Option<TransferItem>, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare_cached(
                "UPDATE transfers
                 SET acknowledged_at = ?1
                 WHERE id = ?2
                   AND sha256 = ?3
                   AND created_at = ?4
                   AND direction = 'outbound'
                   AND archived_at IS NULL
                   AND acknowledged_at IS NULL
                 RETURNING id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                           exported_path, has_preview, text_preview, image_width, image_height,
                           device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at",
            )
            .map_err(|e| e.to_string())?;
        let updated = stmt
            .query_row(params![now, id, sha256, created_at], Self::map_transfer_row)
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(ref row) = updated {
            self.invalidate_status_counts();
            if let Some(ev_tx) = events {
                let _ = ev_tx.send(RealtimeEvent::TransferUpdated(row.clone()));
            }
        }
        Ok(updated)
    }

    pub fn set_transfer_exported_path(&self, id: &str, exported_path: Option<&str>) -> Result<(), String> {
        let exported_fid = exported_path
            .and_then(|p| crate::win_shell::win32_file_identity(Path::new(p)).map(|(fid, _)| fid));
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE transfers SET exported_path = ?1, exported_file_id = ?2 WHERE id = ?3",
            params![exported_path, exported_fid, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Atomically compare-and-swaps `exported_path` and enqueues any retired previous mirror in the SAME SQLite transaction,
    /// strictly bound to `(id, sha256, created_at, direction='outbound', archived_at IS NULL)`!
    #[allow(clippy::too_many_arguments)]
    pub fn set_transfer_exported_path_cas_retiring_old(
        &self,
        id: &str,
        expected_old: Option<&str>,
        new_path: Option<&str>,
        new_file_id: Option<&str>,
        item_size: i64,
        item_sha256: &str,
        item_created_at: &str,
    ) -> Result<ExportCasOutcome, String> {
        self.set_transfer_exported_path_cas_retiring_old_announce(
            id,
            expected_old,
            new_path,
            new_file_id,
            item_size,
            item_sha256,
            item_created_at,
            ExportCasAnnounce::None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_transfer_exported_path_cas_retiring_old_announce(
        &self,
        id: &str,
        expected_old: Option<&str>,
        new_path: Option<&str>,
        new_file_id: Option<&str>,
        item_size: i64,
        item_sha256: &str,
        item_created_at: &str,
        announce: ExportCasAnnounce<'_>,
    ) -> Result<ExportCasOutcome, String> {
        let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        #[allow(clippy::type_complexity)]
        let current: Option<(
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            String,
            String,
        )> = tx
            .query_row(
                "SELECT exported_path, exported_file_id, archived_at, sha256, created_at, direction
                 FROM transfers WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((cur_exp, cur_fid, archived_at, cur_sha, cur_created, cur_dir)) = current else {
            return Ok(ExportCasOutcome::RecordInvalidated);
        };
        if archived_at.is_some()
            || cur_dir != "outbound"
            || !constant_time_eq(&cur_sha, item_sha256)
            || cur_created != item_created_at
        {
            return Ok(ExportCasOutcome::RecordInvalidated);
        }
        if cur_exp.as_deref().unwrap_or("") != expected_old.unwrap_or("") {
            if let ExportCasAnnounce::Added(base_item, ev_tx) = announce {
                if let Ok(Some(mut row)) = Self::query_row_in_conn(&tx, id) {
                    row.text_content = base_item.text_content.clone();
                    let _ = ev_tx.send(RealtimeEvent::TransferAdded(row));
                }
            }
            return Ok(ExportCasOutcome::OldPathMismatch);
        }
        let changed = tx
            .execute(
                "UPDATE transfers
                 SET exported_path = ?1, exported_file_id = ?2
                 WHERE id = ?3 AND sha256 = ?4 AND created_at = ?5 AND direction = 'outbound' AND archived_at IS NULL",
                params![new_path, new_file_id, id, item_sha256, item_created_at],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Ok(ExportCasOutcome::RecordInvalidated);
        }

        if let Some(old_p) = cur_exp.as_deref().filter(|p| !p.is_empty()) {
            if Some(old_p) != new_path {
                let seq = next_op_seq();
                tx.execute(
                    "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![old_p, item_size, Some(item_sha256), cur_fid.as_deref(), seq],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        match announce {
            ExportCasAnnounce::None => {}
            ExportCasAnnounce::Added(base_item, ev_tx) => {
                if let Ok(Some(mut row)) = Self::query_row_in_conn(&conn, id) {
                    row.text_content = base_item.text_content.clone();
                    let _ = ev_tx.send(RealtimeEvent::TransferAdded(row));
                }
            }
            ExportCasAnnounce::Updated(ev_tx) => {
                if let Ok(Some(row)) = Self::query_row_in_conn(&conn, id) {
                    let _ = ev_tx.send(RealtimeEvent::TransferUpdated(row));
                }
            }
        }
        Ok(ExportCasOutcome::Committed)
    }

    pub fn enqueue_pending_mirror_delete_only(
        &self,
        mirror_path: &str,
        expected_size: i64,
        expected_sha256: Option<&str>,
        expected_file_id: Option<&str>,
    ) {
        if mirror_path.is_empty() {
            return;
        }
        let seq = next_op_seq();
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![mirror_path, expected_size, expected_sha256, expected_file_id, seq],
            );
        }
    }

    /// Persists an unreferenced inbound export rollback target when single-handle deletion hits a transient sharing violation (`RetryLater`).
    pub fn enqueue_pending_export_rollback_with_parent(
        &self,
        export_path: &str,
        expected_parent: &str,
        expected_size: i64,
        expected_sha256: Option<&str>,
        expected_file_id: Option<&str>,
    ) -> Result<(), String> {
        self.enqueue_pending_export_rollback_with_parent_seq(
            export_path,
            expected_parent,
            expected_size,
            expected_sha256,
            expected_file_id,
            next_op_seq(),
        )
    }

    pub fn enqueue_pending_export_rollback_with_parent_seq(
        &self,
        export_path: &str,
        expected_parent: &str,
        expected_size: i64,
        expected_sha256: Option<&str>,
        expected_file_id: Option<&str>,
        op_seq: i64,
    ) -> Result<(), String> {
        if export_path.is_empty() || expected_parent.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO pending_mirror_deletes
                 (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq, expected_parent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(mirror_path) DO UPDATE SET
                 expected_size = excluded.expected_size,
                 expected_sha256 = excluded.expected_sha256,
                 expected_file_id = excluded.expected_file_id,
                 op_seq = excluded.op_seq,
                 expected_parent = excluded.expected_parent
             WHERE excluded.op_seq >= COALESCE(pending_mirror_deletes.op_seq, 0)",
            params![
                export_path,
                expected_size,
                expected_sha256,
                expected_file_id,
                op_seq,
                expected_parent
            ],
        )
        .map_err(|e| format!("写入待回滚导出记录失败：{e}"))?;
        Ok(())
    }

    /// Conditional background retry persistence: inserts when absent, or refreshes `op_seq` ONLY when
    /// `op_seq` is not older and the existing row at `mirror_path` still belongs to the exact same
    /// `(expected_file_id, expected_sha256, expected_size, expected_parent)`.
    /// Returns `Ok(false)` without overwriting if a newer file generation `B` has already persisted at `mirror_path`!
    pub fn enqueue_pending_export_rollback_if_absent_or_same(
        &self,
        export_path: &str,
        expected_parent: &str,
        expected_size: i64,
        expected_sha256: Option<&str>,
        expected_file_id: Option<&str>,
        op_seq: Option<i64>,
    ) -> Result<bool, String> {
        if export_path.is_empty() || expected_parent.is_empty() {
            return Ok(true);
        }
        let seq = op_seq.unwrap_or_else(next_op_seq);
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "INSERT INTO pending_mirror_deletes
                     (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq, expected_parent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(mirror_path) DO UPDATE SET
                     op_seq = excluded.op_seq
                 WHERE excluded.op_seq >= COALESCE(pending_mirror_deletes.op_seq, 0)
                   AND COALESCE(pending_mirror_deletes.expected_file_id, '') = COALESCE(excluded.expected_file_id, '')
                   AND COALESCE(pending_mirror_deletes.expected_sha256, '') = COALESCE(excluded.expected_sha256, '')
                   AND COALESCE(pending_mirror_deletes.expected_size, -1) = COALESCE(excluded.expected_size, -1)
                   AND COALESCE(pending_mirror_deletes.expected_parent, '') = COALESCE(excluded.expected_parent, '')",
                params![
                    export_path,
                    expected_size,
                    expected_sha256,
                    expected_file_id,
                    seq,
                    expected_parent
                ],
            )
            .map_err(|e| format!("条件写入待回滚导出记录失败：{e}"))?;
        Ok(changed > 0)
    }

    /// Compare-and-swap inbound `exported_path` strictly bound to `(id, sha256, created_at, direction='inbound', archived_at IS NULL)`.
    pub fn set_transfer_exported_path_cas(
        &self,
        id: &str,
        expected_old: Option<&str>,
        new_path: Option<&str>,
        new_file_id: Option<&str>,
        expected_sha256: &str,
        expected_created_at: &str,
    ) -> Result<ExportCasOutcome, String> {
        self.set_transfer_exported_path_cas_announce(
            id,
            expected_old,
            new_path,
            new_file_id,
            expected_sha256,
            expected_created_at,
            ExportCasAnnounce::None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_transfer_exported_path_cas_announce(
        &self,
        id: &str,
        expected_old: Option<&str>,
        new_path: Option<&str>,
        new_file_id: Option<&str>,
        expected_sha256: &str,
        expected_created_at: &str,
        announce: ExportCasAnnounce<'_>,
    ) -> Result<ExportCasOutcome, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let updated = conn
            .execute(
                "UPDATE transfers
                 SET exported_path = ?1, exported_file_id = ?2
                 WHERE id = ?3
                   AND sha256 = ?4
                   AND created_at = ?5
                   AND direction = 'inbound'
                   AND archived_at IS NULL
                   AND COALESCE(exported_path, '') = COALESCE(?6, '')",
                params![
                    new_path,
                    new_file_id,
                    id,
                    expected_sha256,
                    expected_created_at,
                    expected_old
                ],
            )
            .map_err(|e| e.to_string())?;
        if updated > 0 {
            match announce {
                ExportCasAnnounce::None => {}
                ExportCasAnnounce::Added(base_item, ev_tx) => {
                    if let Ok(Some(mut row)) = Self::query_row_in_conn(&conn, id) {
                        row.text_content = base_item.text_content.clone();
                        let _ = ev_tx.send(RealtimeEvent::TransferAdded(row));
                    }
                }
                ExportCasAnnounce::Updated(ev_tx) => {
                    if let Ok(Some(row)) = Self::query_row_in_conn(&conn, id) {
                        let _ = ev_tx.send(RealtimeEvent::TransferUpdated(row));
                    }
                }
            }
            return Ok(ExportCasOutcome::Committed);
        }
        let existing: Option<(String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT sha256, created_at, direction, archived_at FROM transfers WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        match existing {
            Some((cur_sha, cur_created, cur_dir, None))
                if cur_dir == "inbound"
                    && constant_time_eq(&cur_sha, expected_sha256)
                    && cur_created == expected_created_at =>
            {
                if let ExportCasAnnounce::Added(base_item, ev_tx) = announce {
                    if let Ok(Some(mut row)) = Self::query_row_in_conn(&conn, id) {
                        row.text_content = base_item.text_content.clone();
                        let _ = ev_tx.send(RealtimeEvent::TransferAdded(row));
                    }
                }
                Ok(ExportCasOutcome::OldPathMismatch)
            }
            _ => Ok(ExportCasOutcome::RecordInvalidated),
        }
    }

    /// Atomically verifies `(id, sha256, created_at, direction, archived_at IS NULL)` and enqueues `TransferAdded`
    /// while holding `self.conn`, guaranteeing strict serialization with `TransferDeleted` / `TransfersBatchChanged`!
    pub fn announce_transfer_added_if_active(
        &self,
        base_item: &TransferItem,
        expected_direction: &str,
        events: &tokio::sync::broadcast::Sender<RealtimeEvent>,
    ) -> Option<TransferItem> {
        let conn = self.conn.lock().ok()?;
        let mut row = Self::query_row_in_conn(&conn, &base_item.id).ok().flatten()?;
        if row.archived_at.is_some()
            || row.direction != expected_direction
            || !constant_time_eq(&row.sha256, &base_item.sha256)
            || row.created_at != base_item.created_at
        {
            return None;
        }
        row.text_content = base_item.text_content.clone();
        let _ = events.send(RealtimeEvent::TransferAdded(row.clone()));
        Some(row)
    }

    pub fn is_transfer_snapshot_active(
        &self,
        id: &str,
        sha256: &str,
        created_at: &str,
        direction: &str,
    ) -> bool {
        let Ok(conn) = self.conn.lock() else {
            return false;
        };
        let Ok(mut stmt) = conn.prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM transfers
                WHERE id = ?1 AND sha256 = ?2 AND created_at = ?3 AND direction = ?4 AND archived_at IS NULL
            )",
        ) else {
            return false;
        };
        stmt.query_row(params![id, sha256, created_at, direction], |r| r.get::<_, bool>(0))
            .unwrap_or(false)
    }

    pub fn queue_mirror_cleanup(
        &self,
        mirror_path: &str,
        expected_size: i64,
        expected_sha256: Option<&str>,
        expected_file_id: Option<&str>,
    ) {
        self.queue_mirror_cleanup_seq(
            mirror_path,
            expected_size,
            expected_sha256,
            expected_file_id,
            next_op_seq(),
        );
    }

    pub fn queue_mirror_cleanup_seq(
        &self,
        mirror_path: &str,
        expected_size: i64,
        expected_sha256: Option<&str>,
        expected_file_id: Option<&str>,
        op_seq: i64,
    ) {
        if mirror_path.is_empty() {
            return;
        }
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "INSERT INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(mirror_path) DO UPDATE SET
                     expected_size = excluded.expected_size,
                     expected_sha256 = excluded.expected_sha256,
                     expected_file_id = excluded.expected_file_id,
                     op_seq = excluded.op_seq,
                     expected_parent = NULL
                 WHERE excluded.op_seq >= COALESCE(pending_mirror_deletes.op_seq, 0)",
                params![mirror_path, expected_size, expected_sha256, expected_file_id, op_seq],
            );
        }
        self.flush_pending_mirrors();
    }

    /// Runs single-handle Win32 verified deletions OUTSIDE `self.conn` mutex and dequeues strictly by `(mirror_path, op_seq)`!
    pub fn flush_pending_mirrors(&self) {
        let pending = {
            let Ok(conn) = self.conn.lock() else {
                return;
            };
            let Ok(mut stmt) = conn.prepare_cached(
                "SELECT p.mirror_path, p.expected_size, p.expected_sha256, p.expected_file_id, COALESCE(p.op_seq, 0),
                        p.expected_parent,
                        EXISTS(SELECT 1 FROM transfers t WHERE t.exported_path = p.mirror_path AND t.archived_at IS NULL AND t.exported_path IS NOT NULL)
                 FROM pending_mirror_deletes p",
            ) else {
                return;
            };
            let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, bool>(6)?,
                ))
            }) else {
                return;
            };
            let Ok(collected) = rows.collect::<Result<Vec<_>, _>>() else {
                return;
            };
            collected
        };

        if pending.is_empty() {
            return;
        }

        let mut completed: Vec<(String, i64)> = Vec::new();
        for (
            raw,
            expected_sz,
            expected_sha,
            expected_fid,
            op_seq,
            expected_parent,
            still_referenced,
        ) in pending
        {
            if still_referenced {
                completed.push((raw, op_seq));
                continue;
            }
            let path = Path::new(&raw);
            let res = if let Some(parent_dir) = expected_parent.filter(|s| !s.is_empty()) {
                crate::win_shell::delete_verified_in_parent_single_handle(
                    path,
                    Some(Path::new(&parent_dir)),
                    expected_sz,
                    expected_sha.as_deref(),
                    expected_fid.as_deref(),
                )
            } else {
                let is_mirror_dir = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    == Some(crate::transfer::OUTBOX_MIRROR_SUBDIR);
                if !is_mirror_dir {
                    completed.push((raw, op_seq));
                    continue;
                }
                crate::win_shell::delete_verified_mirror_single_handle(
                    path,
                    expected_sz,
                    expected_sha.as_deref(),
                    expected_fid.as_deref(),
                )
            };
            if res == crate::win_shell::MirrorCleanupResult::Dequeue {
                completed.push((raw, op_seq));
            }
        }

        if !completed.is_empty() {
            if let Ok(conn) = self.conn.lock() {
                for (raw, op_seq) in completed {
                    let _ = conn.execute(
                        "DELETE FROM pending_mirror_deletes WHERE mirror_path = ?1 AND COALESCE(op_seq, 0) = ?2",
                        params![raw, op_seq],
                    );
                }
            }
        }
    }

    pub fn update_transfer_meta(
        &self,
        id: &str,
        pinned: Option<bool>,
        rotation_deg: Option<i32>,
        name: Option<&str>,
        archived: Option<bool>,
    ) -> Result<Option<TransferItem>, String> {
        self.update_transfer_meta_emitting(id, pinned, rotation_deg, name, archived, None)
    }

    pub fn update_transfer_meta_emitting(
        &self,
        id: &str,
        pinned: Option<bool>,
        rotation_deg: Option<i32>,
        name: Option<&str>,
        archived: Option<bool>,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<Option<TransferItem>, String> {
        match self.update_transfer_meta_snapshot_emitting(
            id,
            pinned,
            rotation_deg,
            name,
            archived,
            None,
            events,
        )? {
            UpdateMetaOutcome::Updated(item) => Ok(Some(item)),
            UpdateMetaOutcome::NotFound | UpdateMetaOutcome::SnapshotConflict => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_transfer_meta_snapshot_emitting(
        &self,
        id: &str,
        pinned: Option<bool>,
        rotation_deg: Option<i32>,
        name: Option<&str>,
        archived: Option<bool>,
        expected_snapshot: Option<(&str, &str)>,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<UpdateMetaOutcome, String> {
        let mut outcome = {
            let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            let current_meta: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT name, sha256, created_at FROM transfers WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let Some((old_name, cur_sha, cur_created)) = current_meta else {
                return Ok(UpdateMetaOutcome::NotFound);
            };
            if let Some((exp_sha, exp_created)) = expected_snapshot {
                if !constant_time_eq(&cur_sha, exp_sha) || cur_created != exp_created {
                    return Ok(UpdateMetaOutcome::SnapshotConflict);
                }
            }
            if archived == Some(true) {
                let seq = next_op_seq();
                tx.execute(
                    "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                     SELECT exported_path, size_bytes, sha256, exported_file_id, ?2
                     FROM transfers
                     WHERE id = ?1 AND sha256 = ?3 AND created_at = ?4
                       AND direction = 'outbound' AND exported_path IS NOT NULL",
                    params![id, seq, &cur_sha, &cur_created],
                )
                .map_err(|e| e.to_string())?;
            }
            let clean_name = if let Some(raw_n) = name.map(str::trim).filter(|s| !s.is_empty()) {
                let fallback_ext = Path::new(&old_name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(String::from)
                    .unwrap_or_else(|| "dat".to_string());
                Some(crate::transfer::sanitize_filename(raw_n, "file", &fallback_ext))
            } else {
                None
            };
            let changed = tx.execute(
                "UPDATE transfers SET pinned = COALESCE(?1, pinned),
                    rotation_deg = COALESCE(?2, rotation_deg), name = COALESCE(?3, name),
                    archived_at = CASE ?4 WHEN 1 THEN COALESCE(archived_at, ?5) WHEN 0 THEN NULL ELSE archived_at END,
                    exported_path = CASE WHEN ?4 = 1 AND direction = 'outbound' THEN NULL ELSE exported_path END,
                    exported_file_id = CASE WHEN ?4 = 1 AND direction = 'outbound' THEN NULL ELSE exported_file_id END
                 WHERE id = ?6 AND sha256 = ?7 AND created_at = ?8",
                params![
                    pinned,
                    rotation_deg.map(|v| v.rem_euclid(360)),
                    clean_name,
                    archived,
                    now_iso(),
                    id,
                    &cur_sha,
                    &cur_created
                ],
            )
            .map_err(|e| e.to_string())?;
            if changed == 0 {
                return Ok(UpdateMetaOutcome::SnapshotConflict);
            }
            tx.commit().map_err(|e| e.to_string())?;
            if archived.is_some() {
                self.invalidate_status_counts();
            }
            let updated_row = Self::query_row_in_conn(&conn, id)?;
            if let (Some(ref row), Some(ev_tx)) = (&updated_row, events) {
                let _ = ev_tx.send(RealtimeEvent::TransferUpdated(row.clone()));
            }
            match updated_row {
                Some(r) => UpdateMetaOutcome::Updated(r),
                None => UpdateMetaOutcome::NotFound,
            }
        };
        if archived == Some(true) {
            self.flush_pending_mirrors();
        }
        if let UpdateMetaOutcome::Updated(ref mut it) = outcome {
            Self::hydrate_inline_text(it);
        }
        Ok(outcome)
    }

    /// Single-statement atomic delta rotation in SQLite (`(((rotation_deg + delta) % 360) + 360) % 360`),
    /// eliminating lost updates under concurrent rotation requests AND avoiding a separate pre-read `SELECT`!
    pub fn rotate_transfer_delta_snapshot_emitting(
        &self,
        id: &str,
        delta: i32,
        expected_snapshot: Option<(&str, &str)>,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<UpdateMetaOutcome, String> {
        let mut outcome = {
            let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            let (exp_sha, exp_created) = match expected_snapshot {
                Some((s, c)) => (Some(s), Some(c)),
                None => (None, None),
            };
            let mut stmt = conn
                .prepare_cached(
                    "UPDATE transfers
                     SET rotation_deg = (((rotation_deg + ?1) % 360) + 360) % 360
                     WHERE id = ?2
                       AND (?3 IS NULL OR (sha256 = ?3 AND created_at = ?4))
                     RETURNING id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                               exported_path, has_preview, text_preview, image_width, image_height,
                               device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at",
                )
                .map_err(|e| e.to_string())?;
            let updated_row = stmt
                .query_row(
                    params![delta, id, exp_sha, exp_created],
                    Self::map_transfer_row,
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some(row) = updated_row {
                if let Some(ev_tx) = events {
                    let _ = ev_tx.send(RealtimeEvent::TransferUpdated(row.clone()));
                }
                UpdateMetaOutcome::Updated(row)
            } else {
                let exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM transfers WHERE id = ?1)",
                        params![id],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if exists {
                    UpdateMetaOutcome::SnapshotConflict
                } else {
                    UpdateMetaOutcome::NotFound
                }
            }
        };
        if let UpdateMetaOutcome::Updated(ref mut it) = outcome {
            Self::hydrate_inline_text(it);
        }
        Ok(outcome)
    }

    /// Atomically deletes a single transfer row (optionally bound to `(sha256, created_at)`) and enqueues
    /// `RealtimeEvent::TransferDeleted { id, sha256, created_at }` BEFORE releasing `self.conn`!
    pub(crate) fn delete_single_transfer_db_only(
        &self,
        id: &str,
        expected_snapshot: Option<(&str, &str)>,
        recycle_inbound: bool,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<Option<(String, String, RecyclePlan)>, String> {
        let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        #[allow(clippy::type_complexity)]
        let current: Option<(
            String,
            String,
            String,
            Option<String>,
            i64,
            Option<String>,
            String,
        )> = tx
            .query_row(
                "SELECT sha256, created_at, direction, exported_path, size_bytes, exported_file_id, stored_path
                 FROM transfers WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((cur_sha, cur_created, cur_dir, cur_exp, cur_size, cur_fid, cur_stored)) = current
        else {
            return Ok(None);
        };
        if let Some((exp_sha, exp_created)) = expected_snapshot {
            if !constant_time_eq(&cur_sha, exp_sha) || cur_created != exp_created {
                return Ok(None);
            }
        }
        if cur_dir == "outbound" {
            if let Some(exp_p) = cur_exp.as_deref().filter(|s| !s.is_empty()) {
                let seq = next_op_seq();
                tx.execute(
                    "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![exp_p, cur_size, Some(cur_sha.as_str()), cur_fid.as_deref(), seq],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        tx.execute(
            "INSERT INTO pending_blob_deletes (stored_path) VALUES (?1)",
            params![cur_stored],
        )
        .map_err(|e| e.to_string())?;
        let deleted = tx
            .execute("DELETE FROM transfers WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        if deleted == 0 {
            return Ok(None);
        }
        let mut files = Vec::new();
        if recycle_inbound && expected_snapshot.is_some() && cur_dir == "inbound" {
            if let Some(path) = cur_exp.filter(|s| !s.is_empty()) {
                files.push(ExportCandidate {
                    path, file_id: cur_fid, size: cur_size, sha256: cur_sha.clone(),
                });
            }
        }
        let plan = plan_recycle(&tx, files)?;
        tx.commit().map_err(|e| e.to_string())?;
        self.invalidate_status_counts();
        if let Some(ev_tx) = events {
            let _ = ev_tx.send(RealtimeEvent::TransferDeleted {
                id: id.to_string(),
                sha256: cur_sha.clone(),
                created_at: cur_created.clone(),
            });
        }
        Ok(Some((cur_sha, cur_created, plan)))
    }

    pub fn batch_transfers_db_only(&self, action: BatchAction, ids: &[String]) -> Result<usize, String> {
        self.batch_transfers_db_only_emitting(action, ids, None)
    }

    pub fn batch_transfers_db_only_emitting(
        &self,
        action: BatchAction,
        ids: &[String],
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<usize, String> {
        let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = now_iso();
        let mut count = 0;
        if action == BatchAction::ArchiveCompleted {
            let seq = next_op_seq();
            tx.execute(
                "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                 SELECT exported_path, size_bytes, sha256, exported_file_id, ?1 FROM transfers
                 WHERE pinned = 0 AND archived_at IS NULL
                   AND direction = 'outbound' AND acknowledged_at IS NOT NULL
                   AND exported_path IS NOT NULL",
                params![seq],
            )
            .map_err(|e| e.to_string())?;
            count = tx
                .execute(
                    "UPDATE transfers SET archived_at = ?1,
                        exported_path = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_path END,
                        exported_file_id = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_file_id END
                     WHERE pinned = 0 AND archived_at IS NULL
                     AND (direction = 'inbound' OR acknowledged_at IS NOT NULL)",
                    [&now],
                )
                .map_err(|e| e.to_string())?;
        } else {
            let sql = match action {
                BatchAction::Archive => "UPDATE transfers SET archived_at = ?2, exported_path = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_path END, exported_file_id = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_file_id END WHERE id = ?1 AND archived_at IS NULL",
                BatchAction::Unarchive => "UPDATE transfers SET archived_at = NULL WHERE id = ?1 AND archived_at IS NOT NULL",
                BatchAction::Ack => "UPDATE transfers SET acknowledged_at = ?2 WHERE id = ?1 AND acknowledged_at IS NULL",
                BatchAction::Delete => "DELETE FROM transfers WHERE id = ?1",
                BatchAction::ArchiveCompleted => unreachable!(),
            };
            let mut stmt = tx.prepare_cached(sql).map_err(|e| e.to_string())?;
            for id in ids {
                if matches!(action, BatchAction::Archive | BatchAction::Delete) {
                    let seq = next_op_seq();
                    tx.prepare_cached(
                        "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                         SELECT exported_path, size_bytes, sha256, exported_file_id, ?2 FROM transfers
                         WHERE id = ?1 AND direction = 'outbound' AND exported_path IS NOT NULL",
                    )
                    .map_err(|e| e.to_string())?
                    .execute(params![id, seq])
                    .map_err(|e| e.to_string())?;
                }
                if action == BatchAction::Delete {
                    tx.prepare_cached(
                        "INSERT INTO pending_blob_deletes (stored_path) SELECT stored_path FROM transfers WHERE id = ?1",
                    )
                    .map_err(|e| e.to_string())?
                    .execute([id])
                    .map_err(|e| e.to_string())?;
                }
                count += if stmt.parameter_count() == 2 {
                    stmt.execute(params![id, now])
                } else {
                    stmt.execute([id])
                }
                .map_err(|e| e.to_string())?;
            }
            drop(stmt);
        }
        tx.commit().map_err(|e| e.to_string())?;
        if count > 0 {
            self.invalidate_status_counts();
        }
        if let Some(ev_tx) = events {
            let _ = ev_tx.send(RealtimeEvent::TransfersBatchChanged);
        }
        Ok(count)
    }

    /// Snapshot-bound batch mutation (`items: &[TransferSnapshotRef]`): mirror retirement, blob staging,
    /// and row UPDATE/DELETE all enforce `(id, sha256, created_at)` inside one SQLite transaction so a replacement
    /// record `B` reusing the same ID is NEVER deleted or mutated!
    pub(crate) fn batch_transfer_snapshots_db_only_emitting(
        &self,
        action: BatchAction,
        items: &[TransferSnapshotRef],
        recycle_inbound: bool,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<(usize, RecyclePlan), String> {
        if action == BatchAction::ArchiveCompleted {
            return self.batch_transfers_db_only_emitting(action, &[], events)
                .map(|n| (n, RecyclePlan::default()));
        }
        let mut files = Vec::new();
        let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = now_iso();
        let mut count = 0;
        let sql = match action {
            BatchAction::Archive => {
                "UPDATE transfers
                 SET archived_at = ?4,
                     exported_path = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_path END,
                     exported_file_id = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_file_id END
                 WHERE id = ?1 AND sha256 = ?2 AND created_at = ?3 AND archived_at IS NULL"
            }
            BatchAction::Unarchive => {
                "UPDATE transfers
                 SET archived_at = NULL
                 WHERE id = ?1 AND sha256 = ?2 AND created_at = ?3 AND archived_at IS NOT NULL"
            }
            BatchAction::Ack => {
                "UPDATE transfers
                 SET acknowledged_at = ?4
                 WHERE id = ?1 AND sha256 = ?2 AND created_at = ?3 AND acknowledged_at IS NULL"
            }
            BatchAction::Delete => "DELETE FROM transfers WHERE id = ?1 AND sha256 = ?2 AND created_at = ?3
                RETURNING direction, exported_path, exported_file_id, size_bytes, sha256",
            BatchAction::ArchiveCompleted => unreachable!(),
        };
        let mut stmt = tx.prepare_cached(sql).map_err(|e| e.to_string())?;
        for snap in items {
            if matches!(action, BatchAction::Archive | BatchAction::Delete) {
                let seq = next_op_seq();
                tx.prepare_cached(
                    "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                     SELECT exported_path, size_bytes, sha256, exported_file_id, ?4 FROM transfers
                     WHERE id = ?1 AND sha256 = ?2 AND created_at = ?3
                       AND direction = 'outbound' AND exported_path IS NOT NULL",
                )
                .map_err(|e| e.to_string())?
                .execute(params![&snap.id, &snap.sha256, &snap.created_at, seq])
                .map_err(|e| e.to_string())?;
            }
            if action == BatchAction::Delete {
                tx.prepare_cached(
                    "INSERT INTO pending_blob_deletes (stored_path)
                     SELECT stored_path FROM transfers
                     WHERE id = ?1 AND sha256 = ?2 AND created_at = ?3",
                )
                .map_err(|e| e.to_string())?
                .execute(params![&snap.id, &snap.sha256, &snap.created_at])
                .map_err(|e| e.to_string())?;
                let mut rows = stmt.query(params![&snap.id, &snap.sha256, &snap.created_at])
                    .map_err(|e| e.to_string())?;
                if let Some(row) = rows.next().map_err(|e| e.to_string())? {
                    count += 1;
                    if recycle_inbound && row.get::<_, String>(0).map_err(|e| e.to_string())? == "inbound" {
                        if let Some(path) = row.get::<_, Option<String>>(1)
                            .map_err(|e| e.to_string())?.filter(|s| !s.is_empty())
                        {
                            files.push(ExportCandidate {
                                path,
                                file_id: row.get(2).map_err(|e| e.to_string())?,
                                size: row.get(3).map_err(|e| e.to_string())?,
                                sha256: row.get(4).map_err(|e| e.to_string())?,
                            });
                        }
                    }
                }
                // Finish the RETURNING statement before committing or checking references.
                rows.next().map_err(|e| e.to_string())?;
                continue;
            }
            count += if stmt.parameter_count() == 4 {
                stmt.execute(params![&snap.id, &snap.sha256, &snap.created_at, &now])
            } else {
                stmt.execute(params![&snap.id, &snap.sha256, &snap.created_at])
            }
            .map_err(|e| e.to_string())?;
        }
        drop(stmt);
        let plan = plan_recycle(&tx, files)?;
        tx.commit().map_err(|e| e.to_string())?;
        if count > 0 {
            self.invalidate_status_counts();
        }
        if let Some(ev_tx) = events {
            let _ = ev_tx.send(RealtimeEvent::TransfersBatchChanged);
        }
        Ok((count, plan))
    }

    pub fn mark_transfer_preview_ready(
        &self,
        id: &str,
        sha256: &str,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<Option<TransferItem>, String> {
        self.mark_transfer_preview_ready_emitting(id, sha256, width, height, None)
    }

    pub fn mark_transfer_preview_ready_emitting(
        &self,
        id: &str,
        sha256: &str,
        width: Option<u32>,
        height: Option<u32>,
        events: Option<&tokio::sync::broadcast::Sender<RealtimeEvent>>,
    ) -> Result<Option<TransferItem>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let w_i64 = width.map(|v| v as i64);
        let h_i64 = height.map(|v| v as i64);
        let mut stmt = conn
            .prepare_cached(
                "UPDATE transfers
                 SET has_preview = 1,
                     image_width = COALESCE(image_width, ?3),
                     image_height = COALESCE(image_height, ?4)
                 WHERE id = ?1
                   AND sha256 = ?2
                   AND (has_preview = 0
                        OR (image_width IS NULL AND ?3 IS NOT NULL)
                        OR (image_height IS NULL AND ?4 IS NOT NULL))
                 RETURNING id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                           exported_path, has_preview, text_preview, image_width, image_height,
                           device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at",
            )
            .map_err(|e| e.to_string())?;
        let res = stmt
            .query_row(params![id, sha256, w_i64, h_i64], Self::map_transfer_row)
            .optional()
            .map_err(|e| e.to_string())?;
        if let (Some(ref row), Some(ev_tx)) = (&res, events) {
            let _ = ev_tx.send(RealtimeEvent::TransferUpdated(row.clone()));
        }
        Ok(res)
    }

    pub fn batch_transfers(&self, action: BatchAction, ids: &[String]) -> Result<usize, String> {
        let changed = self.batch_transfers_db_only(action, ids)?;
        if action == BatchAction::Delete {
            let mut cursor = 0i64;
            loop {
                let batch = self.stage_pending_blobs_for_unlink(cursor, 64);
                if batch.scanned == 0 {
                    break;
                }
                cursor = batch.max_task_id;
                if batch.ready.is_empty() {
                    continue;
                }
                let mut done = Vec::with_capacity(batch.ready.len());
                for (task_id, trash) in batch.ready {
                    match std::fs::remove_file(&trash) {
                        Ok(()) => done.push(task_id),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => done.push(task_id),
                        Err(_) => {}
                    }
                }
                self.finish_unlinked_blob_deletes(&done);
            }
        }
        if matches!(action, BatchAction::Archive | BatchAction::ArchiveCompleted | BatchAction::Delete) {
            self.flush_pending_mirrors();
        }
        Ok(changed)
    }

    /// Bounded cursor batch (`after_task_id`, `limit`) staging of unreferenced blobs:
    /// - Monotonic `task_id` avoids generation collisions (deleting Gen 2 while Gen 1 is unlinking)
    ///   and advances past temporarily locked or still-referenced rows without head-of-line blocking!
    /// - Two-phase crash-proof staging persists `(trash_path, renamed=0)` BEFORE `std::fs::rename`
    ///   and `renamed=1` AFTER `std::fs::rename`, then confirms strictly by `task_id` after unlink!
    pub fn stage_pending_blobs_for_unlink(&self, after_task_id: i64, limit: usize) -> StagedBlobBatch {
        let Ok(conn) = self.conn.lock() else {
            return StagedBlobBatch::default();
        };
        let pending = {
            let Ok(mut stmt) = conn.prepare_cached(
                "SELECT p.task_id, p.stored_path, p.trash_path, p.renamed, EXISTS (
                    SELECT 1 FROM transfers t WHERE t.stored_path = p.stored_path
                )
                FROM pending_blob_deletes p
                WHERE p.task_id > ?1
                ORDER BY p.task_id ASC
                LIMIT ?2",
            ) else {
                return StagedBlobBatch::default();
            };
            let Ok(rows) = stmt.query_map(params![after_task_id, limit.max(1) as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i32>(3)? != 0,
                    r.get::<_, bool>(4)?,
                ))
            }) else {
                return StagedBlobBatch::default();
            };
            rows.flatten().collect::<Vec<_>>()
        };
        if pending.is_empty() {
            return StagedBlobBatch::default();
        }
        let scanned = pending.len();
        let max_task_id = pending.last().map(|r| r.0).unwrap_or(after_task_id);

        let Ok(mut del_stmt) = conn.prepare_cached("DELETE FROM pending_blob_deletes WHERE task_id = ?1") else {
            return StagedBlobBatch::default();
        };
        let Ok(mut pre_trash_stmt) = conn.prepare_cached(
            "UPDATE pending_blob_deletes SET trash_path = ?2, renamed = 0 WHERE task_id = ?1",
        ) else {
            return StagedBlobBatch::default();
        };
        let Ok(mut mark_renamed_stmt) = conn.prepare_cached(
            "UPDATE pending_blob_deletes SET renamed = 1 WHERE task_id = ?1",
        ) else {
            return StagedBlobBatch::default();
        };
        let Ok(mut clear_trash_stmt) = conn.prepare_cached(
            "UPDATE pending_blob_deletes SET trash_path = NULL, renamed = 0 WHERE task_id = ?1",
        ) else {
            return StagedBlobBatch::default();
        };

        let mut ready = Vec::new();
        for (task_id, path_str, existing_trash, mut is_renamed, referenced) in pending {
            let trash_nonempty = existing_trash.filter(|s| !s.is_empty());
            if is_renamed {
                if let Some(tp) = trash_nonempty {
                    ready.push((task_id, PathBuf::from(tp)));
                } else {
                    let _ = del_stmt.execute([task_id]);
                }
                continue;
            }
            if let Some(tp) = trash_nonempty {
                let tp_buf = PathBuf::from(&tp);
                match std::fs::metadata(&tp_buf) {
                    Ok(_) => {
                        // Process exited right after OS `rename` succeeded and before `renamed = 1` committed!
                        let _ = mark_renamed_stmt.execute([task_id]);
                        ready.push((task_id, tp_buf));
                        continue;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        // OS `rename` definitively did not happen before exit; reset and re-evaluate below
                        let _ = clear_trash_stmt.execute([task_id]);
                        is_renamed = false;
                    }
                    Err(_) => {
                        // Transient sharing or I/O error inspecting `trash_path`: preserve row intact for next pass!
                        continue;
                    }
                }
            }
            let _ = is_renamed;
            if referenced {
                let _ = del_stmt.execute([task_id]);
                continue;
            }
            let src = PathBuf::from(&path_str);
            let parent = src.parent().map(Path::to_path_buf).unwrap_or_else(|| self.data_dir.clone());
            let trash = parent.join(format!(".gc-{}.del", Uuid::new_v4()));
            let trash_str = trash.to_string_lossy().into_owned();
            // Persist allocated `trash_path` BEFORE calling `fs::rename` so any crash after `rename` can locate it!
            if pre_trash_stmt.execute(params![task_id, &trash_str]).is_err() {
                continue;
            }
            match std::fs::rename(&src, &trash) {
                Ok(()) => {
                    let _ = mark_renamed_stmt.execute([task_id]);
                    ready.push((task_id, trash));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let _ = del_stmt.execute([task_id]);
                }
                Err(_) => {
                    // File is temporarily open/locked on Windows; clear `trash_path` and keep `task_id` for future retry
                    let _ = clear_trash_stmt.execute([task_id]);
                }
            }
        }
        StagedBlobBatch {
            scanned,
            max_task_id,
            ready,
        }
    }

    pub fn finish_unlinked_blob_deletes(&self, completed_task_ids: &[i64]) {
        if completed_task_ids.is_empty() {
            return;
        }
        let Ok(conn) = self.conn.lock() else {
            return;
        };
        let Ok(mut del_stmt) = conn.prepare_cached("DELETE FROM pending_blob_deletes WHERE task_id = ?1") else {
            return;
        };
        for &tid in completed_task_ids {
            let _ = del_stmt.execute([tid]);
        }
    }

    pub fn status_summary(&self) -> Result<StatusSummaryCounts, String> {
        if let Ok(guard) = self.status_counts_cache.read() {
            if let Some(cached) = *guard {
                return Ok(cached);
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        if let Ok(guard) = self.status_counts_cache.read() {
            if let Some(cached) = *guard {
                return Ok(cached);
            }
        }
        let mut stmt = conn
            .prepare_cached(
                "SELECT
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NULL),
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NULL AND direction = 'inbound'),
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NULL AND direction = 'outbound' AND acknowledged_at IS NULL),
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NOT NULL),
                    (SELECT COUNT(*) FROM devices WHERE revoked_at IS NULL),
                    (SELECT COUNT(*) FROM devices WHERE revoked_at IS NULL AND last_seen_at IS NOT NULL)",
            )
            .map_err(|e| e.to_string())?;
        let summary = stmt
            .query_row([], |row| {
                Ok(StatusSummaryCounts {
                    active_total: row.get(0)?,
                    inbound: row.get(1)?,
                    outbound_pending: row.get(2)?,
                    archived: row.get(3)?,
                    active_devices: row.get(4)?,
                    paired_devices: row.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        if let Ok(mut w) = self.status_counts_cache.write() {
            *w = Some(summary);
        }
        Ok(summary)
    }

    pub fn counts(&self) -> Result<(usize, usize, usize, usize), String> {
        let s = self.status_summary()?;
        Ok((s.active_total, s.inbound, s.outbound_pending, s.archived))
    }

    fn hydrate_inline_text(item: &mut TransferItem) {
        if matches!(item.kind.as_str(), "text" | "code")
            && (0..=INLINE_TEXT_LIMIT as i64).contains(&item.size_bytes)
        {
            item.text_content = std::fs::read_to_string(&item.stored_path)
                .ok()
                .filter(|s| s.len() as i64 == item.size_bytes);
        }
    }

    fn map_transfer_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TransferItem> {
        Ok(TransferItem {
            id: row.get(0)?,
            direction: row.get(1)?,
            kind: row.get(2)?,
            name: row.get(3)?,
            mime_type: row.get(4)?,
            size_bytes: row.get(5)?,
            sha256: row.get(6)?,
            stored_path: row.get(7)?,
            text_content: None,
            archived_at: row.get(20)?,
            exported_path: row.get(8)?,
            has_preview: row.get::<_, i32>(9)? != 0,
            text_preview: row.get(10)?,
            image_width: row.get(11)?,
            image_height: row.get(12)?,
            device_id: row.get(13)?,
            device_name: row.get(14)?,
            channel: row.get(15)?,
            acknowledged_at: row.get(16)?,
            pinned: row.get::<_, i32>(17)? != 0,
            rotation_deg: row.get(18)?,
            created_at: row.get(19)?,
        })
    }
}
