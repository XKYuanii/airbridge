use crate::models::{default_capsule_position, AppSettings, BatchAction, DeviceRecord, TransferItem, INLINE_TEXT_LIMIT};
use chrono::Utc;
use hmac::{Hmac, Mac};
use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use uuid::Uuid;

static NEXT_MIRROR_OP_SEQ: AtomicI64 = AtomicI64::new(1);

fn next_op_seq() -> i64 {
    let base = Utc::now().timestamp_micros();
    let seq = NEXT_MIRROR_OP_SEQ.fetch_add(1, Ordering::Relaxed);
    base.wrapping_add(seq)
}

pub struct Database {
    conn: Mutex<Connection>,
    settings_cache: RwLock<Option<(u64, AppSettings)>>,
    settings_rev: AtomicU64,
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
             PRAGMA busy_timeout = 5000;

             CREATE TABLE IF NOT EXISTS settings (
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
                 stored_path TEXT PRIMARY KEY
             );

             CREATE TABLE IF NOT EXISTS pending_mirror_deletes (
                 mirror_path TEXT PRIMARY KEY,
                 expected_size INTEGER,
                 expected_sha256 TEXT,
                 expected_file_id TEXT,
                 op_seq INTEGER NOT NULL DEFAULT 0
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
                 created_at TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_transfers_created ON transfers(created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_transfers_direction ON transfers(direction, created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_transfers_sha256 ON transfers(sha256);",
        )
        .map_err(|e| format!("初始化数据库结构失败：{e}"))?;

        let has_archive: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('transfers') WHERE name = 'archived_at')",
            [], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if !has_archive {
            conn.execute("ALTER TABLE transfers ADD COLUMN archived_at TEXT", [])
                .map_err(|e| format!("升级归档字段失败：{e}"))?;
        }
        let has_exp_fid: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('transfers') WHERE name = 'exported_file_id')",
            [], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if !has_exp_fid {
            conn.execute("ALTER TABLE transfers ADD COLUMN exported_file_id TEXT", [])
                .map_err(|e| format!("升级镜像身份字段失败：{e}"))?;
        }
        let has_pm_sha: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_mirror_deletes') WHERE name = 'expected_sha256')",
            [], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if !has_pm_sha {
            let _ = conn.execute("ALTER TABLE pending_mirror_deletes ADD COLUMN expected_sha256 TEXT", []);
        }
        let has_pm_fid: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_mirror_deletes') WHERE name = 'expected_file_id')",
            [], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if !has_pm_fid {
            let _ = conn.execute("ALTER TABLE pending_mirror_deletes ADD COLUMN expected_file_id TEXT", []);
        }
        let has_pm_seq: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_mirror_deletes') WHERE name = 'op_seq')",
            [], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if !has_pm_seq {
            let _ = conn.execute("ALTER TABLE pending_mirror_deletes ADD COLUMN op_seq INTEGER NOT NULL DEFAULT 0", []);
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_transfers_archived ON transfers(archived_at, created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_transfers_active_cursor ON transfers(pinned DESC, created_at DESC, id DESC) WHERE archived_at IS NULL;
             CREATE INDEX IF NOT EXISTS idx_transfers_active_dir_cursor ON transfers(direction, pinned DESC, created_at DESC, id DESC) WHERE archived_at IS NULL;
             CREATE INDEX IF NOT EXISTS idx_transfers_archived_cursor ON transfers(pinned DESC, created_at DESC, id DESC) WHERE archived_at IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_transfers_active_ack ON transfers(direction, acknowledged_at) WHERE archived_at IS NULL;",
        )
        .map_err(|e| e.to_string())?;
        // A previous process may have exited after committing a delete.
        let _ = Self::clean_pending_blobs(&conn);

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
            settings_rev: AtomicU64::new(0),
            settings_epoch: next_epoch,
            data_dir: data_dir.to_path_buf(),
            default_save_dir: default_save_dir.to_string_lossy().into_owned(),
        };
        let _ = db.get_settings()?;
        db.flush_pending_mirrors();
        Ok(db)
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
        Self::mint_session(&conn, device_id, "ab_sc_", "shortcut")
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
        Ok((record, session_token))
    }

    pub fn authenticate_token(&self, raw_token: &str) -> Result<DeviceRecord, String> {
        let cleaned = raw_token.trim();
        if cleaned.is_empty() {
            return Err("缺少设备访问凭据".into());
        }
        let token_hash = sha256_hex(cleaned.as_bytes());
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;

        // Check primary device token first
        let mut found: Option<DeviceRecord> = conn
            .query_row(
                "SELECT device_id, name, token_hint, created_at, last_seen_at, revoked_at
                 FROM devices WHERE token_hash = ?1 AND revoked_at IS NULL",
                params![token_hash],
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
            .optional()
            .map_err(|e| e.to_string())?;

        if found.is_none() {
            // Check redeemed browser/session tokens if table exists
                found = conn
                    .query_row(
                        "SELECT d.device_id, d.name, d.token_hint, d.created_at, d.last_seen_at, d.revoked_at
                         FROM device_sessions s
                         JOIN devices d ON d.device_id = s.device_id
                         WHERE s.token_hash = ?1 AND d.revoked_at IS NULL",
                        params![token_hash],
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
                    .optional()
                    .map_err(|e| e.to_string())?;
        }

        let Some(mut device) = found else {
            return Err("设备凭据无效或已吊销，请重新配对".into());
        };

        let now = now_iso();
        let _ = conn.execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE device_id = ?2",
            params![now, device.device_id],
        );
        device.last_seen_at = Some(now);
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
        Ok(())
    }

    pub fn delete_device_record(&self, device_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM devices WHERE device_id = ?1", params![device_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_transfer_row_only(&self, id: &str) -> Result<Option<TransferItem>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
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
        conn.execute(
            "INSERT INTO transfers (
                id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                exported_path, exported_file_id, has_preview, text_preview, image_width, image_height,
                device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            params![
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
            ],
        )
        .map_err(|e| format!("保存传输记录失败：{e}"))?;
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
            sql.push_str(" AND (LOWER(name) LIKE ? OR LOWER(COALESCE(text_preview, '')) LIKE ?)");
            let pat = format!("%{}%", q.to_lowercase());
            bind_vals.push(pat.clone().into());
            bind_vals.push(pat.into());
        }
        if let Some((c_pinned, c_created, c_id)) = cursor {
            let p_val = i64::from(c_pinned);
            sql.push_str(
                " AND (pinned < ? OR (pinned = ? AND (created_at < ? OR (created_at = ? AND id < ?))))",
            );
            bind_vals.push(p_val.into());
            bind_vals.push(p_val.into());
            bind_vals.push(c_created.to_string().into());
            bind_vals.push(c_created.to_string().into());
            bind_vals.push(c_id.to_string().into());
        }

        sql.push_str(" ORDER BY pinned DESC, created_at DESC, id DESC LIMIT ? OFFSET ?");
        bind_vals.push((limit.min(500) as i64).into());
        bind_vals.push((if cursor.is_some() { 0 } else { offset } as i64).into());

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

    pub fn next_unacknowledged_outbound(&self, latest_fallback: bool) -> Result<Option<TransferItem>, String> {
        let mut found = {
            let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            let unacked = conn
                .query_row(
                    "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                            exported_path, has_preview, text_preview, image_width, image_height,
                            device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
                     FROM transfers
                     WHERE archived_at IS NULL AND direction = 'outbound' AND acknowledged_at IS NULL
                     ORDER BY created_at DESC, rowid DESC LIMIT 1",
                    [],
                    Self::map_transfer_row,
                )
                .optional()
                .map_err(|e| e.to_string())?;

            if unacked.is_some() || !latest_fallback {
                unacked
            } else {
                conn.query_row(
                    "SELECT id, direction, kind, name, mime_type, size_bytes, sha256, stored_path,
                            exported_path, has_preview, text_preview, image_width, image_height,
                            device_id, device_name, channel, acknowledged_at, pinned, rotation_deg, created_at, archived_at
                     FROM transfers
                     WHERE archived_at IS NULL AND direction = 'outbound'
                     ORDER BY created_at DESC LIMIT 1",
                    [],
                    Self::map_transfer_row,
                )
                .optional()
                .map_err(|e| e.to_string())?
            }
        };
        if let Some(ref mut it) = found {
            Self::hydrate_inline_text(it);
        }
        Ok(found)
    }

    pub fn acknowledge_transfer(&self, id: &str) -> Result<Option<TransferItem>, String> {
        let now = now_iso();
        {
            let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            conn.execute(
                "UPDATE transfers SET acknowledged_at = COALESCE(acknowledged_at, ?1) WHERE id = ?2",
                params![now, id],
            )
            .map_err(|e| e.to_string())?;
        }
        self.get_transfer(id)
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

    /// Atomically compare-and-swaps `exported_path` and enqueues any retired previous mirror in the SAME SQLite transaction!
    pub fn set_transfer_exported_path_cas_retiring_old(
        &self,
        id: &str,
        expected_old: Option<&str>,
        new_path: Option<&str>,
        new_file_id: Option<&str>,
        item_size: i64,
        item_sha256: &str,
    ) -> Result<bool, String> {
        let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let current: Option<(Option<String>, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT exported_path, exported_file_id, archived_at FROM transfers WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((cur_exp, cur_fid, archived_at)) = current else {
            return Ok(false);
        };
        if archived_at.is_some() || cur_exp.as_deref().unwrap_or("") != expected_old.unwrap_or("") {
            return Ok(false);
        }
        tx.execute(
            "UPDATE transfers SET exported_path = ?1, exported_file_id = ?2 WHERE id = ?3",
            params![new_path, new_file_id, id],
        )
        .map_err(|e| e.to_string())?;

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
        Ok(true)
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

    /// Compare-and-swap exported_path only if the record is still active and its old exported_path matches.
    pub fn set_transfer_exported_path_cas(
        &self,
        id: &str,
        expected_old: Option<&str>,
        new_path: Option<&str>,
        new_file_id: Option<&str>,
    ) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let updated = conn
            .execute(
                "UPDATE transfers
                 SET exported_path = ?1, exported_file_id = ?2
                 WHERE id = ?3 AND archived_at IS NULL AND COALESCE(exported_path, '') = COALESCE(?4, '')",
                params![new_path, new_file_id, id, expected_old],
            )
            .map_err(|e| e.to_string())?;
        Ok(updated > 0)
    }

    pub fn queue_mirror_cleanup(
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
        self.flush_pending_mirrors();
    }

    /// Runs single-handle Win32 verified deletions OUTSIDE `self.conn` mutex and dequeues strictly by `(mirror_path, op_seq)`!
    pub fn flush_pending_mirrors(&self) {
        let pending = {
            let Ok(conn) = self.conn.lock() else {
                return;
            };
            let Ok(mut stmt) = conn.prepare(
                "SELECT p.mirror_path, p.expected_size, p.expected_sha256, p.expected_file_id, COALESCE(p.op_seq, 0),
                        EXISTS(SELECT 1 FROM transfers t WHERE t.exported_path = p.mirror_path AND t.archived_at IS NULL)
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
                    r.get::<_, bool>(5)?,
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
        for (raw, expected_sz, expected_sha, expected_fid, op_seq, still_referenced) in pending {
            if still_referenced {
                completed.push((raw, op_seq));
                continue;
            }
            let path = Path::new(&raw);
            let is_mirror_dir = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                == Some(crate::transfer::OUTBOX_MIRROR_SUBDIR);
            if !is_mirror_dir {
                completed.push((raw, op_seq));
                continue;
            }

            let res = crate::win_shell::delete_verified_mirror_single_handle(
                path,
                expected_sz,
                expected_sha.as_deref(),
                expected_fid.as_deref(),
            );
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
        {
            let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            if archived == Some(true) {
                let seq = next_op_seq();
                tx.execute(
                    "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                     SELECT exported_path, size_bytes, sha256, exported_file_id, ?2
                     FROM transfers
                     WHERE id = ?1 AND direction = 'outbound' AND exported_path IS NOT NULL",
                    params![id, seq],
                )
                .map_err(|e| e.to_string())?;
            }
            tx.execute(
                "UPDATE transfers SET pinned = COALESCE(?1, pinned),
                    rotation_deg = COALESCE(?2, rotation_deg), name = COALESCE(?3, name),
                    archived_at = CASE ?4 WHEN 1 THEN COALESCE(archived_at, ?5) WHEN 0 THEN NULL ELSE archived_at END,
                    exported_path = CASE WHEN ?4 = 1 AND direction = 'outbound' THEN NULL ELSE exported_path END,
                    exported_file_id = CASE WHEN ?4 = 1 AND direction = 'outbound' THEN NULL ELSE exported_file_id END
                 WHERE id = ?6",
                params![pinned, rotation_deg.map(|v| v.rem_euclid(360)),
                        name.map(str::trim).filter(|s| !s.is_empty()), archived, now_iso(), id],
            ).map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        if archived == Some(true) {
            self.flush_pending_mirrors();
        }
        self.get_transfer(id)
    }

    pub fn batch_transfers(&self, action: BatchAction, ids: &[String]) -> Result<usize, String> {
        let changed = {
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
                count = tx.execute(
                    "UPDATE transfers SET archived_at = ?1,
                        exported_path = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_path END,
                        exported_file_id = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_file_id END
                     WHERE pinned = 0 AND archived_at IS NULL
                     AND (direction = 'inbound' OR acknowledged_at IS NOT NULL)", [&now],
                ).map_err(|e| e.to_string())?;
            } else {
                let sql = match action {
                    BatchAction::Archive => "UPDATE transfers SET archived_at = ?2, exported_path = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_path END, exported_file_id = CASE WHEN direction = 'outbound' THEN NULL ELSE exported_file_id END WHERE id = ?1 AND archived_at IS NULL",
                    BatchAction::Unarchive => "UPDATE transfers SET archived_at = NULL WHERE id = ?1 AND archived_at IS NOT NULL",
                    BatchAction::Ack => "UPDATE transfers SET acknowledged_at = ?2 WHERE id = ?1 AND acknowledged_at IS NULL",
                    BatchAction::Delete => "DELETE FROM transfers WHERE id = ?1",
                    BatchAction::ArchiveCompleted => unreachable!(),
                };
                let mut stmt = tx.prepare(sql).map_err(|e| e.to_string())?;
                for id in ids {
                    if matches!(action, BatchAction::Archive | BatchAction::Delete) {
                        let seq = next_op_seq();
                        tx.execute(
                            "INSERT OR REPLACE INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id, op_seq)
                             SELECT exported_path, size_bytes, sha256, exported_file_id, ?2 FROM transfers
                             WHERE id = ?1 AND direction = 'outbound' AND exported_path IS NOT NULL",
                            params![id, seq],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    if action == BatchAction::Delete {
                        tx.execute("INSERT OR IGNORE INTO pending_blob_deletes SELECT stored_path FROM transfers WHERE id = ?1", [id])
                            .map_err(|e| e.to_string())?;
                    }
                    count += if stmt.parameter_count() == 2 {
                        stmt.execute(params![id, now])
                    } else {
                        stmt.execute([id])
                    }.map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
            if action == BatchAction::Delete {
                Self::clean_pending_blobs(&conn)?;
            }
            count
        };
        if matches!(action, BatchAction::Archive | BatchAction::ArchiveCompleted | BatchAction::Delete) {
            self.flush_pending_mirrors();
        }
        Ok(changed)
    }

    fn clean_pending_blobs(conn: &Connection) -> Result<(), String> {
        let mut stmt = conn.prepare("SELECT p.stored_path, EXISTS (
            SELECT 1 FROM transfers t WHERE t.stored_path = p.stored_path
        ) FROM pending_blob_deletes p").map_err(|e| e.to_string())?;
        let pending = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
            .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        for (path, referenced) in pending {
            if !referenced {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("清理存储文件失败：{e}")),
                }
            }
            conn.execute("DELETE FROM pending_blob_deletes WHERE stored_path = ?1", [path])
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn counts(&self) -> Result<(usize, usize, usize, usize), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NULL),
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NULL AND direction = 'inbound'),
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NULL AND direction = 'outbound' AND acknowledged_at IS NULL),
                    (SELECT COUNT(*) FROM transfers WHERE archived_at IS NOT NULL)",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_row([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .map_err(|e| e.to_string())
    }

    fn hydrate_inline_text(item: &mut TransferItem) {
        if matches!(item.kind.as_str(), "text" | "code")
            && (0..=INLINE_TEXT_LIMIT as i64).contains(&item.size_bytes)
        {
            item.text_content = std::fs::read_to_string(&item.stored_path).ok();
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
