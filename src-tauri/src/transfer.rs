use crate::db::{constant_time_eq, now_iso, sha256_hex, Database};
use crate::models::{BatchAction, DeviceRecord, RealtimeEvent, TransferItem, INLINE_TEXT_LIMIT};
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

pub struct TransferEngine {
    pub db: Arc<Database>,
    blob_commit: tokio::sync::Mutex<()>,
    mirror_commit_gate: std::sync::Mutex<()>,
    migration_gen: AtomicU64,
    recent_texts: std::sync::Mutex<Vec<RecentTextEntry>>,
    pub events: broadcast::Sender<RealtimeEvent>,
    pub on_inbound_hooks: Option<Arc<dyn Fn(TransferItem) + Send + Sync>>,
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

impl TransferEngine {
    pub fn new(
        db: Arc<Database>,
        events: broadcast::Sender<RealtimeEvent>,
        on_inbound_hooks: Option<Arc<dyn Fn(TransferItem) + Send + Sync>>,
    ) -> Self {
        Self {
            db,
            blob_commit: tokio::sync::Mutex::new(()),
            mirror_commit_gate: std::sync::Mutex::new(()),
            migration_gen: AtomicU64::new(0),
            recent_texts: std::sync::Mutex::new(Vec::new()),
            events,
            on_inbound_hooks,
        }
    }

    pub fn bump_migration_gen(&self) -> u64 {
        let _gate = self.mirror_commit_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.migration_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_migration_gen(&self) -> u64 {
        self.migration_gen.load(Ordering::SeqCst)
    }

    // Uploads stage independently. Publishing a blob and its reference must exclude deletion.
    pub async fn batch_transfers(&self, action: BatchAction, ids: &[String]) -> Result<usize, String> {
        let _guard = if action == BatchAction::Delete { Some(self.blob_commit.lock().await) } else { None };
        let changed = self.db.batch_transfers(action, ids)?;
        if action == BatchAction::Delete && !ids.is_empty() {
            let mut recent = self.recent_texts.lock().unwrap_or_else(|e| e.into_inner());
            recent.retain(|e| !ids.contains(&e.id));
        }
        if action == BatchAction::Unarchive && changed > 0 {
            for id in ids {
                if let Ok(Some(item)) = self.db.get_transfer(id) {
                    if item.direction == "outbound" && item.archived_at.is_none() {
                        self.ensure_outbound_mirror_for_item(&item).await;
                    }
                }
            }
        }
        Ok(changed)
    }

    pub async fn update_transfer_meta(
        &self,
        id: &str,
        pinned: Option<bool>,
        rotation_deg: Option<i32>,
        name: Option<&str>,
        archived: Option<bool>,
    ) -> Result<Option<TransferItem>, String> {
        let Some(mut item) = self.db.update_transfer_meta(id, pinned, rotation_deg, name, archived)? else {
            return Ok(None);
        };
        if archived == Some(false) && item.direction == "outbound" && item.archived_at.is_none() {
            if let Some(new_exp) = self.ensure_outbound_mirror_for_item(&item).await {
                item.exported_path = Some(new_exp);
            }
        }
        Ok(Some(item))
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
        self.ensure_outbound_mirror_for_item_with_gen(item, None).await
    }

    pub async fn ensure_outbound_mirror_for_item_with_gen(
        &self,
        item: &TransferItem,
        pinned_gen: Option<u64>,
    ) -> Option<String> {
        if item.direction != "outbound" || item.archived_at.is_some() {
            return item.exported_path.clone();
        }
        let gen_at_start = pinned_gen.unwrap_or_else(|| self.current_migration_gen());
        let settings = self.db.get_settings().ok()?;
        if !settings.auto_save_files || settings.save_dir.trim().is_empty() {
            return None;
        }
        let target_save_root = settings.save_dir.trim().to_string();
        let expected_dir = PathBuf::from(&target_save_root).join(OUTBOX_MIRROR_SUBDIR);
        let blob_path = Path::new(&item.stored_path);
        if let Some(existing) = item.exported_path.as_deref() {
            if Self::is_valid_independent_mirror(Path::new(existing), &expected_dir, blob_path) {
                return Some(existing.to_string());
            }
        }
        if !blob_path.exists() {
            return None;
        }
        let clean_base = sanitize_filename(&item.name, "文件", "txt");
        let mirror_name = if item.kind == "text" && Path::new(&clean_base).extension().is_none() {
            format!("{clean_base}.txt")
        } else {
            clean_base
        };
        let (created, staged_fid) = self
            .export_to_explicit_root(blob_path, &mirror_name, "outbound", Path::new(&target_save_root))
            .await?;

        self.commit_or_rollback_outbound_mirror(
            item,
            &target_save_root,
            gen_at_start,
            created,
            staged_fid,
        )
        .await
    }

    /// Atomically verifies `migration_gen` + `save_dir` + active row state under `mirror_commit_gate`,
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
        let committed = {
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
                    .set_transfer_exported_path_cas_retiring_old(
                        &item.id,
                        item.exported_path.as_deref(),
                        Some(&created),
                        staged_fid.as_deref(),
                        item.size_bytes,
                        &item.sha256,
                    )
                    .unwrap_or(false)
            } else {
                false
            }
        };

        if committed {
            self.db.flush_pending_mirrors();
            Some(created)
        } else {
            // Safe verified rollback: preserves `created` if user or SMB client already edited/replaced it,
            // and persists retry in SQLite if temporarily locked!
            self.db.queue_mirror_cleanup(
                &created,
                item.size_bytes,
                Some(&item.sha256),
                staged_fid.as_deref(),
            );
            None
        }
    }

    pub async fn export_inbound_for_item(&self, item: &TransferItem) -> Option<String> {
        if item.direction != "inbound" || item.archived_at.is_some() {
            return item.exported_path.clone();
        }
        let gen_at_start = self.current_migration_gen();
        let settings = self.db.get_settings().ok()?;
        if !settings.auto_save_files || settings.save_dir.trim().is_empty() {
            return None;
        }
        let target_save_root = settings.save_dir.trim().to_string();
        let blob_path = Path::new(&item.stored_path);
        if !blob_path.exists() {
            return None;
        }
        let (created, staged_fid) = self
            .export_to_explicit_root(blob_path, &item.name, "inbound", Path::new(&target_save_root))
            .await?;

        self.commit_or_rollback_inbound_export(
            item,
            &target_save_root,
            gen_at_start,
            created,
            staged_fid,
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
        let committed = {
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
                    .set_transfer_exported_path_cas(
                        &item.id,
                        item.exported_path.as_deref(),
                        Some(&created),
                        staged_fid.as_deref(),
                    )
                    .unwrap_or(false)
            } else {
                false
            }
        };

        if committed {
            Some(created)
        } else {
            let root_buf = PathBuf::from(target_save_root);
            let created_buf = PathBuf::from(&created);
            let exp_size = item.size_bytes;
            let exp_sha = item.sha256.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = crate::win_shell::delete_verified_in_parent_single_handle(
                    &created_buf,
                    Some(&root_buf),
                    Some(exp_size),
                    Some(&exp_sha),
                    staged_fid.as_deref(),
                );
            })
            .await;
            None
        }
    }

    pub async fn sync_outbound_mirrors(&self) {
        let my_gen = self.bump_migration_gen();
        let Ok(settings) = self.db.get_settings() else {
            return;
        };
        let Ok(active_outbound) = self.db.list_all_active_outbound() else {
            return;
        };
        if !settings.auto_save_files || settings.save_dir.trim().is_empty() {
            for (item, _exp_fid) in active_outbound {
                if self.migration_gen.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                if let Some(old_exp) = item.exported_path.as_deref() {
                    let retired = {
                        let _gate = self.mirror_commit_gate.lock().unwrap_or_else(|e| e.into_inner());
                        if self.migration_gen.load(Ordering::SeqCst) != my_gen {
                            return;
                        }
                        self.db
                            .set_transfer_exported_path_cas_retiring_old(
                                &item.id,
                                Some(old_exp),
                                None,
                                None,
                                item.size_bytes,
                                &item.sha256,
                            )
                            .unwrap_or(false)
                    };
                    if retired {
                        self.db.flush_pending_mirrors();
                    }
                }
            }
            return;
        }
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

    pub async fn ingest_text(
        &self,
        text: &str,
        direction: &str,
        title_hint: Option<&str>,
        device: Option<DeviceRecord>,
        channel: &str,
    ) -> Result<(TransferItem, bool), String> {
        let trimmed = text.trim();
        let is_en = self
            .db
            .get_settings()
            .map(|s| s.language == "en")
            .unwrap_or(false);
        if trimmed.is_empty() {
            return Err(if is_en {
                "Text content cannot be empty".into()
            } else {
                "文本内容不能为空".into()
            });
        }
        let bytes = text.as_bytes();
        let sha = sha256_hex(bytes);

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

        let guard = self.blob_commit.lock().await;
        // Deduplicate rapid accidental double-taps within 5 seconds strictly against `ingest_text` calls
        // (zero collision with uploaded `.txt` or WebDAV files, and language-invariant when `custom_title_opt` is `None`).
        let matched = {
            let mut recent = self.recent_texts.lock().unwrap_or_else(|e| e.into_inner());
            recent.retain(|e| e.created.elapsed() < std::time::Duration::from_secs(5));
            recent
                .iter()
                .rev()
                .find(|e| {
                    e.direction == direction
                        && e.sha256 == sha
                        && e.custom_title == custom_title_opt
                })
                .map(|e| (e.id.clone(), e.created_at_iso.clone()))
        };
        if let Some((prev_id, prev_iso)) = matched {
            if let Some(existing) = self.db.get_transfer(&prev_id)? {
                if existing.archived_at.is_none()
                    && existing.kind == "text"
                    && existing.direction == direction
                    && existing.sha256 == sha
                    && existing.created_at == prev_iso
                {
                    return Ok((existing, true));
                }
            }
        }

        let blobs = self.blobs_dir().join(&sha[..2]);
        let blob_path = blobs.join(format!("{sha}.txt"));
        let blob_path_str = blob_path.to_string_lossy().into_owned();

        tokio::fs::create_dir_all(&blobs)
            .await
            .map_err(|e| format!("创建存储目录失败：{e}"))?;
        if !blob_path.exists() {
            tokio::fs::write(&blob_path, bytes)
                .await
                .map_err(|e| format!("写入文本失败：{e}"))?;
        }

        let preview_snippet: String = text.chars().take(280).collect();
        let mut item = TransferItem {
            id: Uuid::new_v4().to_string(),
            direction: direction.to_string(),
            kind: "text".into(),
            name: auto_title,
            mime_type: "text/plain; charset=utf-8".into(),
            size_bytes: bytes.len() as i64,
            sha256: sha.clone(),
            stored_path: blob_path_str,
            exported_path: None,
            has_preview: false,
            text_preview: Some(preview_snippet),
            text_content: (bytes.len() <= INLINE_TEXT_LIMIT).then(|| text.to_owned()),
            image_width: None,
            image_height: None,
            device_id: device.as_ref().map(|d| d.device_id.clone()),
            device_name: device.as_ref().map(|d| d.name.clone()),
            channel: channel.to_string(),
            acknowledged_at: None,
            archived_at: None,
            pinned: false,
            rotation_deg: 0,
            created_at: now_iso(),
        };

        self.db.insert_transfer(&item)?;
        {
            let mut recent = self.recent_texts.lock().unwrap_or_else(|e| e.into_inner());
            recent.push(RecentTextEntry {
                direction: direction.to_string(),
                sha256: sha,
                custom_title: custom_title_opt,
                created: std::time::Instant::now(),
                created_at_iso: item.created_at.clone(),
                id: item.id.clone(),
            });
        }
        drop(guard);

        // Export mirror OUTSIDE `blob_commit` so slow SMB/network drives never stall text sends or DB writes!
        if direction == "outbound" {
            if let Some(exp) = self.ensure_outbound_mirror_for_item(&item).await {
                item.exported_path = Some(exp);
            }
        }

        let _ = self.events.send(RealtimeEvent::TransferAdded(item.clone()));
        if direction == "inbound" {
            if let Some(hook) = &self.on_inbound_hooks {
                hook(item.clone());
            }
        }
        Ok((item, false))
    }

    pub async fn ingest_stream<R: AsyncRead + Unpin>(
        &self,
        mut reader: R,
        meta: IngestMeta,
    ) -> Result<(TransferItem, bool), String> {
        let transfer_id = meta
            .requested_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
            .map(String::from)
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let staging = self.staging_dir();
        tokio::fs::create_dir_all(&staging)
            .await
            .map_err(|e| format!("创建暂存目录失败：{e}"))?;
        let temp_path = staging.join(format!("upload-{}.part", Uuid::new_v4()));

        let mut file = tokio::fs::File::create(&temp_path)
            .await
            .map_err(|e| format!("创建暂存文件失败：{e}"))?;

        let mut hasher = Sha256::new();
        let mut total_bytes: u64 = 0;
        let mut head = Vec::with_capacity(512);
        let mut buf = vec![0u8; 256 * 1024];

        let stream_res: Result<(), String> = async {
            loop {
                let n = reader
                    .read(&mut buf)
                    .await
                    .map_err(|e| format!("读取上传数据流中断：{e}"))?;
                if n == 0 {
                    break;
                }
                if head.len() < 512 {
                    let take = (512 - head.len()).min(n);
                    head.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                file.write_all(&buf[..n])
                    .await
                    .map_err(|e| format!("写入暂存文件失败：{e}"))?;
                total_bytes += n as u64;
            }
            file.flush().await.map_err(|e| format!("刷新文件缓冲失败：{e}"))?;
            Ok(())
        }
        .await;

        drop(file);
        if let Err(err) = stream_res {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(err);
        }

        if total_bytes == 0 {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err("上传文件为空（0 字节）".into());
        }

        if let Some(expected_sz) = meta.expected_size {
            if total_bytes != expected_sz {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(format!("文件大小不匹配：期望 {expected_sz} 字节，实际接收 {total_bytes} 字节"));
            }
        }

        let actual_sha = hex::encode(hasher.finalize());
        if let Some(exp_sha) = meta.expected_sha256.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let norm = exp_sha.to_ascii_lowercase();
            if !constant_time_eq(&actual_sha, &norm) {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err("文件 SHA-256 完整性校验失败，请重试".into());
            }
        }

        // Fast pre-check for idempotent replay before doing preview decoding or file export
        if let Some(existing) = self.db.get_transfer(&transfer_id)? {
            let _ = tokio::fs::remove_file(&temp_path).await;
            if constant_time_eq(&existing.sha256, &actual_sha) {
                return Ok((existing, true));
            } else {
                return Err(" conflict: 相同传输 ID 对应了不同的文件内容".into());
            }
        }

        let provisional_name = meta.original_name.as_deref().unwrap_or("");
        let (mut kind, mut mime_type, mut inferred_ext) =
            sniff_format_and_kind(provisional_name, meta.content_type_hint.as_deref(), &head);

        let anonymous = provisional_name.is_empty();
        let generic_type = matches!(meta.content_type_hint.as_deref().unwrap_or("").split(';').next(),
            Some("" | "application/octet-stream" | "text/plain"));
        let small_text = if total_bytes <= INLINE_TEXT_LIMIT as u64
            && (matches!(kind.as_str(), "text" | "code") || (anonymous && generic_type && kind == "other"))
        {
            tokio::fs::read_to_string(&temp_path).await.ok()
        } else {
            None
        };
        if anonymous && generic_type && matches!(kind.as_str(), "text" | "other") {
            if small_text.as_deref().is_some_and(|s| !s.is_empty() && s.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))) {
                kind = "text".into();
                mime_type = "text/plain; charset=utf-8".into();
                inferred_ext = "txt";
            } else if mime_type == "application/octet-stream" {
                kind = "other".into();
            }
        }
        if anonymous && inferred_ext == "bin" {
            if let Some(exts) = mime_guess::get_mime_extensions_str(mime_type.split(';').next().unwrap_or("")) {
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
            .prepare_image_preview(&kind, &temp_path, &actual_sha, meta.preview_bytes.as_deref())
            .await;

        let text_preview = if matches!(kind.as_str(), "text" | "code") && total_bytes <= 2 * 1024 * 1024 {
            Self::read_utf8_preview(&temp_path, 1120).await.map(|s| s.chars().take(280).collect())
        } else {
            None
        };

        let guard = self.blob_commit.lock().await;
        if let Some(existing) = self.db.get_transfer(&transfer_id)? {
            let _ = tokio::fs::remove_file(&temp_path).await;
            if constant_time_eq(&existing.sha256, &actual_sha) {
                return Ok((existing, true));
            } else {
                return Err(" conflict: 相同传输 ID 对应了不同的文件内容".into());
            }
        }

        let blob_subdir = self.blobs_dir().join(&actual_sha[..2]);
        tokio::fs::create_dir_all(&blob_subdir)
            .await
            .map_err(|e| format!("创建存储目录失败：{e}"))?;
        let blob_path = blob_subdir.join(format!("{actual_sha}.{ext}"));

        if blob_path.exists() {
            let _ = tokio::fs::remove_file(&temp_path).await;
        } else if tokio::fs::rename(&temp_path, &blob_path).await.is_err() {
            tokio::fs::copy(&temp_path, &blob_path)
                .await
                .map_err(|e| format!("落盘存储文件失败：{e}"))?;
            let _ = tokio::fs::remove_file(&temp_path).await;
        }

        let text_content = if matches!(kind.as_str(), "text" | "code") { small_text } else { None };
        let mut item = TransferItem {
            text_content,
            id: transfer_id,
            direction: meta.direction.clone(),
            kind,
            name: clean_name,
            mime_type,
            size_bytes: total_bytes as i64,
            sha256: actual_sha,
            stored_path: blob_path.to_string_lossy().into_owned(),
            exported_path: None,
            has_preview,
            text_preview,
            image_width,
            image_height,
            device_id: meta.device.as_ref().map(|d| d.device_id.clone()),
            device_name: meta.device.as_ref().map(|d| d.name.clone()),
            channel: meta.channel,
            acknowledged_at: None,
            archived_at: None,
            pinned: false,
            rotation_deg: 0,
            created_at: now_iso(),
        };

        self.db.insert_transfer(&item)?;
        drop(guard);

        // Unified post-commit export/mirror with CAS writeback & save_dir verification!
        let exported = if meta.direction == "outbound" {
            self.ensure_outbound_mirror_for_item(&item).await
        } else {
            self.export_inbound_for_item(&item).await
        };
        if let Some(exp) = exported {
            item.exported_path = Some(exp);
        }

        let _ = self.events.send(RealtimeEvent::TransferAdded(item.clone()));

        if meta.direction == "inbound" {
            if let Some(hook) = &self.on_inbound_hooks {
                hook(item.clone());
            }
        }
        Ok((item, false))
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
                        let final_fid = staged_fid.or_else(|| {
                            crate::win_shell::win32_file_identity(&target).map(|(fid, _)| fid)
                        });
                        break Some((target.to_string_lossy().into_owned(), final_fid));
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

    async fn read_utf8_preview(path: &Path, max_bytes: usize) -> Option<String> {
        let mut f = tokio::fs::File::open(path).await.ok()?;
        let mut buf = vec![0u8; max_bytes];
        let mut read_total = 0;
        while read_total < max_bytes {
            let n = f.read(&mut buf[read_total..]).await.ok()?;
            if n == 0 {
                break;
            }
            read_total += n;
        }
        buf.truncate(read_total);
        if buf.contains(&0) {
            return None;
        }
        match String::from_utf8(buf) {
            Ok(s) => Some(s),
            Err(e) => {
                let valid = e.utf8_error().valid_up_to();
                if valid > 0 {
                    String::from_utf8(e.into_bytes()[..valid].to_vec()).ok()
                } else {
                    None
                }
            }
        }
    }

    async fn prepare_image_preview(
        &self,
        kind: &str,
        blob_path: &Path,
        sha256: &str,
        sidecar_bytes: Option<&[u8]>,
    ) -> (bool, Option<u32>, Option<u32>) {
        if kind != "image" {
            return (false, None, None);
        }
        let previews = self.previews_dir();
        if tokio::fs::create_dir_all(&previews).await.is_err() {
            return (false, None, None);
        }
        let preview_path = self.preview_path_for(sha256);
        let thumb_path = self.thumb_path_for(sha256);
        let blob_owned = blob_path.to_path_buf();
        let sidecar_owned = sidecar_bytes.map(|b| b.to_vec());

        tokio::task::spawn_blocking(move || {
            let save_both = |img: image::DynamicImage| -> bool {
                let thumb = if img.width() > 320 || img.height() > 320 {
                    img.thumbnail(320, 320)
                } else {
                    img.clone()
                };
                let _ = thumb.save(&thumb_path);
                let resized = if img.width() > 1600 || img.height() > 1600 {
                    img.thumbnail(1600, 1600)
                } else {
                    img
                };
                resized.save(&preview_path).is_ok()
            };

            // If preview already exists, ensure thumb exists and return dimensions
            if preview_path.exists() {
                if !thumb_path.exists() {
                    if let Ok(reader) = ImageReader::open(&preview_path) {
                        if let Ok(img) = reader.decode() {
                            let thumb = if img.width() > 320 || img.height() > 320 {
                                img.thumbnail(320, 320)
                            } else {
                                img
                            };
                            let _ = thumb.save(&thumb_path);
                        }
                    }
                }
                if let Ok(reader) = ImageReader::open(&preview_path) {
                    if let Ok((w, h)) = reader.into_dimensions() {
                        return (true, Some(w), Some(h));
                    }
                }
            }

            // 1. Try sidecar bytes if provided (e.g. Shortcut SDR PNG/JPEG for HEIC)
            if let Some(raw_sidecar) = sidecar_owned {
                if let Ok(reader) = ImageReader::new(Cursor::new(raw_sidecar)).with_guessed_format() {
                    if let Ok(img) = reader.decode() {
                        let (orig_w, orig_h) = (img.width(), img.height());
                        if save_both(img) {
                            return (true, Some(orig_w), Some(orig_h));
                        }
                    }
                }
            }

            // 2. Try standard pure-Rust `image` crate (PNG, JPEG, WebP, GIF, BMP, ICO)
            if let Ok(reader) = ImageReader::open(&blob_owned) {
                if let Ok(reader) = reader.with_guessed_format() {
                    if let Ok(img) = reader.decode() {
                        let (orig_w, orig_h) = (img.width(), img.height());
                        if save_both(img) {
                            return (true, Some(orig_w), Some(orig_h));
                        }
                    }
                }
            }

            // 3. Fallback to Windows Native WIC (IWICImagingFactory) for HEIC / TIFF / JXR
            if let Ok((rgba, w, h)) = crate::win_shell::decode_image_with_wic(&blob_owned) {
                if let Some(buf) = image::RgbaImage::from_raw(w, h, rgba) {
                    let dyn_img = image::DynamicImage::ImageRgba8(buf);
                    if save_both(dyn_img) {
                        return (true, Some(w), Some(h));
                    }
                }
            }

            // SVG does not need raster preview to display in WebView
            if blob_owned
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
            {
                return (true, None, None);
            }

            (false, None, None)
        })
        .await
        .unwrap_or((false, None, None))
    }
}
