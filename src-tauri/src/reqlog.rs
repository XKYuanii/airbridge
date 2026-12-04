use axum::http::HeaderMap;
use chrono::Local;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct RequestLogger {
    path: PathBuf,
    lock: Mutex<()>,
}

impl RequestLogger {
    pub fn new(data_dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(data_dir);
        let path = data_dir.join("requests.log");
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn log_line(&self, msg: &str) {
        let Ok(_guard) = self.lock.lock() else {
            return;
        };
        // Rotate if log exceeds 5 MiB
        if let Ok(meta) = std::fs::metadata(&self.path) {
            if meta.len() > 5 * 1024 * 1024 {
                let bak = self.path.with_extension("log.1");
                let _ = std::fs::rename(&self.path, bak);
            }
        }
        let stamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = writeln!(f, "[{stamp}] {msg}");
            let _ = f.flush();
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
        let Ok(mut f) = File::open(&self.path) else {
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
