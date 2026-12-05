use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransferItem {
    pub id: String,
    /// "inbound" (iPhone -> Windows) | "outbound" (Windows -> iPhone)
    pub direction: String,
    /// "image" | "video" | "audio" | "pdf" | "text" | "code" | "archive" | "other"
    pub kind: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    #[serde(skip_serializing)]
    pub stored_path: String,
    pub exported_path: Option<String>,
    pub has_preview: bool,
    pub text_content: Option<String>,
    pub text_preview: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    /// "shortcut" | "webdav" | "pwa" | "desktop"
    pub channel: String,
    pub acknowledged_at: Option<String>,
    pub archived_at: Option<String>,
    pub pinned: bool,
    pub rotation_deg: i32,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub listen_lan: bool,
    pub port: u16,
    pub capsule_banner: bool,
    #[serde(default = "default_capsule_position")]
    pub capsule_position: String,
    pub auto_clipboard: bool,
    pub auto_save_files: bool,
    pub save_dir: String,
    /// "system" | "light" | "dark"
    pub theme_mode: String,
    /// Color palette (6 options): "apple-blue" | "apple-space" | "warm-paper" | "classic-cobalt" | "celadon-slate" | "ink-graphite"
    #[serde(default = "default_palette")]
    pub palette: String,
    /// UI language ("zh" | "en"); empty/null on legacy DB triggers one-time OS UI language detection & persist
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub language: String,
    pub bark_url: String,
    pub tailscale_domain: String,
    pub webdav_enabled: bool,
}

fn deserialize_null_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

pub fn default_capsule_position() -> String {
    "bottom-right".into()
}

pub const INLINE_TEXT_LIMIT: usize = 65_536;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BatchAction {
    Archive,
    Unarchive,
    Delete,
    Ack,
    ArchiveCompleted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransferSnapshotRef {
    pub id: String,
    pub sha256: String,
    pub created_at: String,
}

pub fn default_palette() -> String {
    "apple-blue".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: String,
    pub name: String,
    pub token_hint: String,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeInfo {
    pub backend_url: String,
    pub instance_token: String,
    pub app_version: &'static str,
    pub data_dir: PathBuf,
    pub save_dir: String,
    pub language: String,
    pub mdns_host: String,
    pub is_tauri: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerStatus {
    pub listening_lan: bool,
    pub port: u16,
    pub lan_ips: Vec<String>,
    pub mdns_host: String,
    pub mdns_active: bool,
    pub webdav_enabled: bool,
    pub webdav_url: String,
    pub drop_url: String,
    pub quick_send_url: String,
    pub quick_pull_url: String,
    pub active_devices: usize,
    pub paired_devices: usize,
    pub active_total_count: usize,
    pub archived_count: usize,
    pub inbound_count: usize,
    pub outbound_pending_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapsulePayload {
    pub notice_id: u64,
    #[serde(flatten)]
    pub item: TransferItem,
    pub theme_mode: String,
    pub palette: String,
    pub language: String,
    pub auto_clipboard: bool,
    pub clipboard_copied: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum RealtimeEvent {
    TransferAdded(TransferItem),
    TransferUpdated(TransferItem),
    TransferDeleted {
        id: String,
        sha256: String,
        created_at: String,
    },
    TransfersBatchChanged,
    DeviceChanged,
    SettingsChanged,
}
