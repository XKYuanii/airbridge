use axum::http::HeaderMap;
use chrono::Local;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;
const FILE_SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;

struct LoggerState {
    file: Option<File>,
    file_id: Option<String>,
    written: u64,
    ops: u32,
    rotate_backoff_left: u8,
}

pub struct RequestLogger {
    path: PathBuf,
    state: Mutex<LoggerState>,
}

impl RequestLogger {
    pub fn new(data_dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(data_dir);
        let path = data_dir.join("requests.log");
        Self {
            path,
            state: Mutex::new(LoggerState {
                file: None,
                file_id: None,
                written: 0,
                ops: 0,
                rotate_backoff_left: 0,
            }),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn open_append_handle(path: &Path) -> Option<(File, Option<String>, u64)> {
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .share_mode(FILE_SHARE_ALL)
            .open(path)
            .ok()?;
        let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
        let fid = crate::win_shell::win32_file_identity_from_file(&f).map(|(id, _)| id);
        Some((f, fid, sz))
    }

    pub fn log_line(&self, msg: &str) {
        let stamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let mut line = String::with_capacity(28 + msg.len());
        use std::fmt::Write as _;
        let _ = writeln!(&mut line, "[{stamp}] {msg}");

        let Ok(mut guard) = self.state.lock() else {
            return;
        };

        guard.ops = guard.ops.wrapping_add(1);
        if guard.rotate_backoff_left > 0 {
            guard.rotate_backoff_left -= 1;
        }
        if guard.file.is_some() && (guard.ops & 63 == 0) {
            let disk_len = std::fs::metadata(&self.path).map(|m| m.len()).ok();
            let disk_fid = crate::win_shell::win32_file_identity(&self.path).map(|(id, _)| id);
            match (disk_fid, disk_len) {
                (Some(fid), Some(len)) => {
                    if guard.file_id.as_deref() != Some(fid.as_str()) || len < guard.written {
                        guard.file = None;
                        guard.file_id = None;
                        guard.written = 0;
                    } else {
                        guard.written = len;
                    }
                }
                _ => {
                    guard.file = None;
                    guard.file_id = None;
                    guard.written = 0;
                }
            }
        }

        if guard.file.is_none() {
            if let Some((f, fid, sz)) = Self::open_append_handle(&self.path) {
                guard.file = Some(f);
                guard.file_id = fid;
                guard.written = sz;
            }
        }

        if guard.written > LOG_ROTATE_BYTES && guard.rotate_backoff_left == 0 {
            // Close handle before rename on Windows so rotation never hits self-sharing conflicts
            guard.file = None;
            guard.file_id = None;
            guard.written = 0;
            let bak = self.path.with_extension("log.1");
            if std::fs::rename(&self.path, bak).is_err() {
                guard.rotate_backoff_left = 64;
            }
            if let Some((f, fid, sz)) = Self::open_append_handle(&self.path) {
                guard.file = Some(f);
                guard.file_id = fid;
                guard.written = sz;
            }
        }

        let bytes = line.as_bytes();
        let mut wrote_ok = false;
        if let Some(ref mut f) = guard.file {
            if f.write_all(bytes).is_ok() {
                guard.written = guard.written.saturating_add(bytes.len() as u64);
                wrote_ok = true;
            }
        }
        if !wrote_ok {
            guard.file = None;
            guard.file_id = None;
            if let Some((mut f, fid, sz)) = Self::open_append_handle(&self.path) {
                if f.write_all(bytes).is_ok() {
                    guard.written = sz.saturating_add(bytes.len() as u64);
                    guard.file_id = fid;
                    guard.file = Some(f);
                }
            }
        }
    }

    pub fn log_incoming(
        &self,
        req_id: &str,
        peer: Option<SocketAddr>,
        method: &str,
        uri: &str,
        headers: &HeaderMap,
    ) {
        let uri = masked_uri(uri);
        let peer_str = peer
            .map(|p| p.to_string())
            .unwrap_or_else(|| "unknown".into());
        let mut hdr_summary = Vec::with_capacity(headers.len());
        for (name, val) in headers.iter() {
            let key = name.as_str();
            let raw_bytes = val.as_bytes();
            let rendered = if key.ends_with("device-token") || key.eq_ignore_ascii_case("referer") || key.eq_ignore_ascii_case("x-airbridge-instance")
                || key.eq_ignore_ascii_case("authorization")
                || key.eq_ignore_ascii_case("cookie")
            {
                mask_secret_header(raw_bytes)
            } else {
                String::from_utf8_lossy(raw_bytes).into_owned()
            };
            hdr_summary.push(format!("{key}={rendered:?}"));
        }
        self.log_line(&format!(
            "[{req_id}] >>> {method} {uri} from {peer_str} | headers: [{}]",
            hdr_summary.join(", ")
        ));
    }

    pub fn read_tail(&self, max_bytes: usize) -> String {
        let Ok(mut f) = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_ALL)
            .open(&self.path)
        else {
            return String::new();
        };
        use std::io::{Read, Seek, SeekFrom};
        let len = f.metadata().map(|m| m.len() as usize).unwrap_or(0);
        if len > max_bytes {
            let _ = f.seek(SeekFrom::Start((len - max_bytes) as u64));
        }
        let mut buf = Vec::new();
        let _ = f.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    }
}

pub fn masked_uri(uri: &str) -> String {
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    let mut safe = if let Some(rest) = path.strip_prefix("/api/s/") {
        let suffix = rest.split_once('/').map(|(_, suffix)| suffix).unwrap_or("");
        format!("/api/s/***/{suffix}")
    } else {
        path.to_string()
    };
    // Query strings can carry legacy tokens and pairing codes.
    if !query.is_empty() {
        safe.push_str("?…");
    }
    safe
}

fn mask_secret_header(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let trimmed = s.trim();
    let ws_warn = if s.len() != trimmed.len() {
        " (HAS_WHITESPACE!)"
    } else {
        ""
    };
    if trimmed.len() <= 12 {
        format!("***(len={}){ws_warn}", raw.len())
    } else {
        let prefix: String = trimmed.chars().take(7).collect();
        let suffix: String = trimmed
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{prefix}...{suffix}(len={}){ws_warn}", raw.len())
    }
}
