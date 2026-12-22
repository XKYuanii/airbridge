use crate::bark::notify_bark_async;
use crate::db::Database;
use crate::mdns::MdnsHandle;
use crate::models::{AppSettings, BatchAction, DeviceRecord, RealtimeEvent, ServerStatus, TransferItem};
use crate::qr::render_svg_qr;
use crate::reqlog::RequestLogger;
use crate::transfer::{is_heif_magic, IngestError, IngestMeta, TransferEngine};
use crate::webdav;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use futures_util::StreamExt;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::Deserialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, oneshot};
use tokio_util::io::{ReaderStream, StreamReader};
use uuid::Uuid;

/// Preserve `-`, `_`, `.`, `~` unencoded in RFC 5987 `filename*=UTF-8''...` so iOS Shortcuts & Safari
/// always recognize file extensions like `.pdf`, `.png`, `.heic`!
const FILENAME_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

const ALLOWED_TAURI_ORIGINS: &[&str] = &[
    "http://tauri.localhost",
    "https://tauri.localhost",
    "tauri://localhost",
    "http://127.0.0.1:5175",
    "http://localhost:5175",
];

pub type AssetLookup = Arc<dyn Fn(&str) -> Option<(Vec<u8>, String)> + Send + Sync>;
pub type ClipboardWriter = Arc<dyn Fn(&str, bool) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    pub engine: Arc<TransferEngine>,
    pub events: broadcast::Sender<RealtimeEvent>,
    pub instance_token: String,
    pub mdns_host: String,
    pub frontend_dist: Option<PathBuf>,
    pub asset_lookup: Option<AssetLookup>,
    pub clipboard_writer: Option<ClipboardWriter>,
    pub controller: Arc<ServerController>,
    pub logger: Arc<RequestLogger>,
}

pub struct ServerController {
    inner: Mutex<Option<RunningListener>>,
    mdns: Mutex<Option<MdnsHandle>>,
    pub settings_lock: tokio::sync::Mutex<()>,
}

struct RunningListener {
    shutdown: Option<oneshot::Sender<()>>,
    shutdown_v6: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
    task_v6: Option<tokio::task::JoinHandle<()>>,
    mdns_watch_task: Option<tokio::task::JoinHandle<()>>,
    listening_lan: bool,
    port: u16,
}

impl ServerController {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            mdns: Mutex::new(None),
            settings_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn stop_now(&self) {
        if let Ok(mut mdns_guard) = self.mdns.lock() {
            if let Some(old_mdns) = mdns_guard.take() {
                old_mdns.shutdown();
            }
        }
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(mut running) = guard.take() {
                if let Some(w) = running.mdns_watch_task.take() {
                    w.abort();
                }
                if let Some(tx) = running.shutdown.take() {
                    let _ = tx.send(());
                }
                if let Some(tx6) = running.shutdown_v6.take() {
                    let _ = tx6.send(());
                }
                if let Some(task) = running.task.take() {
                    task.abort();
                }
                if let Some(task6) = running.task_v6.take() {
                    task6.abort();
                }
            }
        }
    }

    pub fn current_binding(&self) -> (bool, u16) {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|r| (r.listening_lan, r.port)))
            .unwrap_or((false, 54880))
    }

    pub fn mdns_active(&self) -> bool {
        self.mdns
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|h| h.is_active()))
            .unwrap_or(false)
    }

    pub async fn start_or_reload(&self, state: AppState, listen_lan: bool, preferred_port: u16) -> Result<u16, String> {
        let old_running = self
            .inner
            .lock()
            .map_err(|_| "服务锁异常".to_string())?
            .take();
        if let Some(mut r) = old_running {
            if let Some(w) = r.mdns_watch_task.take() {
                w.abort();
            }
            if let Some(tx) = r.shutdown.take() {
                let _ = tx.send(());
            }
            if let Some(tx6) = r.shutdown_v6.take() {
                let _ = tx6.send(());
            }
            if let Some(mut task) = r.task.take() {
                if tokio::time::timeout(std::time::Duration::from_millis(120), &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                }
            }
            if let Some(mut task6) = r.task_v6.take() {
                if tokio::time::timeout(std::time::Duration::from_millis(60), &mut task6)
                    .await
                    .is_err()
                {
                    task6.abort();
                }
            }
        }

        let bind_ip = if listen_lan {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };

        let mut bound = None;
        let attempts = if preferred_port == 0 { 1 } else { 8 };
        for i in 0..attempts {
            match tokio::net::TcpListener::bind(SocketAddr::new(bind_ip, preferred_port)).await {
                Ok(l) => {
                    bound = Some(l);
                    break;
                }
                Err(_) if i + 1 < attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                Err(_) => {}
            }
        }
        let listener = match bound {
            Some(l) => l,
            None => tokio::net::TcpListener::bind(SocketAddr::new(bind_ip, 0))
                .await
                .map_err(|e| format!("无法绑定本地传输端口：{e}"))?,
        };
        let actual_port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let bind_v6 = if listen_lan {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        } else {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        };
        let listener_v6 = tokio::net::TcpListener::bind(SocketAddr::new(bind_v6, actual_port))
            .await
            .ok();

        crate::mdns::invalidate_lan_ip_cache();
        let lan_ips = crate::mdns::detect_lan_ipv4s();
        let mdns_ips = crate::mdns::detect_mdns_ipv4s();

        // Manage mDNS advertisement strictly on physical gateway IPv4(s) (never Hyper-V / WSL vEthernet!)
        {
            if let Ok(mut mdns_guard) = self.mdns.lock() {
                if let Some(old_mdns) = mdns_guard.take() {
                    old_mdns.shutdown();
                }
                if listen_lan {
                    if let Ok(handle) = MdnsHandle::register(&state.mdns_host, actual_port, &mdns_ips) {
                        *mdns_guard = Some(handle);
                    }
                }
            }
        }

        state.logger.log_line(&format!(
            "[SERVER] Listening on {bind_ip}:{actual_port} (v6={}, listen_lan={listen_lan}, lan_ips={lan_ips:?}, mdns_ips={mdns_ips:?}, host={})",
            listener_v6.is_some(),
            state.mdns_host
        ));

        // Watch physical gateway IP every 15s (zero packets sent) so router DHCP renewals or Wi-Fi/sleep switches
        // automatically update mDNS without restarting AirBridge!
        let mdns_watch_task = if listen_lan {
            let ctrl_weak = Arc::downgrade(&state.controller);
            let host_for_watch = state.mdns_host.clone();
            let logger_for_watch = state.logger.clone();
            let mut last_mdns_ips = mdns_ips;
            Some(tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let Some(ctrl) = ctrl_weak.upgrade() else {
                        break;
                    };
                    let current = crate::mdns::detect_mdns_ipv4s();
                    if !current.is_empty() && current != last_mdns_ips {
                        crate::mdns::invalidate_lan_ip_cache();
                        logger_for_watch.log_line(&format!(
                            "[MDNS] Physical LAN IP changed {last_mdns_ips:?} -> {current:?}; refreshing {host_for_watch}:{actual_port}"
                        ));
                        if let Ok(mut mg) = ctrl.mdns.lock() {
                            if let Some(old_m) = mg.take() {
                                old_m.shutdown();
                            }
                            if let Ok(new_m) = MdnsHandle::register(&host_for_watch, actual_port, &current) {
                                *mg = Some(new_m);
                                last_mdns_ips = current;
                            }
                        }
                    }
                }
            }))
        } else {
            None
        };

        let router = build_router(state);
        let (tx, rx) = oneshot::channel::<()>();

        let router_v4 = router.clone();
        let srv_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router_v4.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .tcp_nodelay(true)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
        });

        let (shutdown_v6, task_v6) = if let Some(l6) = listener_v6 {
            let (tx6, rx6) = oneshot::channel::<()>();
            let t6 = tokio::spawn(async move {
                let _ = axum::serve(
                    l6,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .tcp_nodelay(true)
                .with_graceful_shutdown(async {
                    let _ = rx6.await;
                })
                .await;
            });
            (Some(tx6), Some(t6))
        } else {
            (None, None)
        };

        let mut guard = self.inner.lock().map_err(|_| "服务锁异常".to_string())?;
        *guard = Some(RunningListener {
            shutdown: Some(tx),
            shutdown_v6,
            task: Some(srv_task),
            task_v6,
            mdns_watch_task,
            listening_lan: listen_lan,
            port: actual_port,
        });

        Ok(actual_port)
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/status", get(api_status))
        .route("/api/events", get(api_events))
        .route("/api/debug/logs", get(api_debug_logs))
        .route("/api/settings", get(api_get_settings).put(api_put_settings).patch(api_patch_settings))
        .route("/api/devices", get(api_list_devices).post(api_create_device))
        .route("/api/devices/:id", delete(api_revoke_device))
        .route("/api/devices/:id/record", delete(api_delete_device_record))
        .route("/api/devices/:id/pairing-code", post(api_issue_pairing_code))
        .route("/api/devices/:id/qr", get(api_device_qr))
        .route("/api/devices/exchange", post(api_exchange_code))
        .route("/api/devices/:id/shortcut-token", post(api_issue_shortcut_token))
        .route("/api/shortcuts/my-urls", get(api_my_shortcut_urls))
        .route("/api/s/:token/send", post(api_shortcut_send))
        .route("/api/s/:token/send/", post(api_shortcut_send))
        .route("/api/s/:token/clipboard", post(api_shortcut_clipboard))
        .route("/api/s/:token/clipboard/", post(api_shortcut_clipboard))
        .route("/api/s/:token/pull", get(api_shortcut_pull))
        .route("/api/s/:token/pull/", get(api_shortcut_pull))
        .route("/api/transfers/batch", post(api_batch_transfers))
        .route("/api/session", get(api_session))
        .route("/api/logout", post(api_logout))
        .route("/api/shortcuts/guide", get(api_shortcuts_guide))
        .route("/api/quick-send", post(api_quick_send))
        .route("/api/quick-send/", post(api_quick_send))
        .route("/api/capture", post(api_quick_send))
        .route("/api/capture/", post(api_quick_send))
        .route("/api/files", post(api_quick_send))
        .route("/api/files/", post(api_quick_send))
        .route("/api/quick-pull", get(api_quick_pull))
        .route("/api/quick-pull/", get(api_quick_pull))
        .route("/api/transfers", get(api_list_transfers))
        .route("/api/transfers/text", post(api_send_text))
        .route("/api/transfers/upload", post(api_upload_files))
        .route(
            "/api/transfers/:id",
            get(api_get_transfer)
                .patch(api_update_transfer)
                .delete(api_delete_transfer),
        )
        .route("/api/transfers/:id/ack", post(api_ack_transfer))
        .route("/api/transfers/:id/rotate", post(api_rotate_transfer))
        .route("/api/transfers/:id/raw", get(api_transfer_raw))
        .route("/api/transfers/:id/preview", get(api_transfer_preview))
        .route("/api/transfers/:id/pdf-info", get(api_transfer_pdf_info))
        .route("/api/transfers/:id/pdf-page/:page", get(api_transfer_pdf_page))
        .route("/dav", any(webdav::handle_webdav_root))
        .route("/dav/", any(webdav::handle_webdav_root))
        .route("/dav/*path", any(webdav::handle_webdav_subpath))
        .fallback(serve_frontend)
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(state.clone(), cors_and_logging_middleware))
        .with_state(state)
}

fn should_log_request(peer: Option<SocketAddr>, path: &str, method: &Method) -> bool {
    // Log EVERY request from external LAN/remote devices (e.g. iPhone!)
    if let Some(addr) = peer {
        if !addr.ip().is_loopback() {
            return true;
        }
    }
    // Also log transfer/shortcut/dav/pairing endpoints on loopback
    path.starts_with("/api/s/") || path.starts_with("/api/quick-")
        || path.starts_with("/api/capture")
        || path.starts_with("/dav")
        || path == "/api/transfers/upload"
        || path == "/api/transfers/text"
        || path == "/api/devices/exchange"
        || (*method != Method::GET && path.starts_with("/api/"))
}

async fn cors_and_logging_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let started = Instant::now();
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let method = req.method().clone();
    let uri_str = req.uri().to_string();
    let path = req.uri().path().to_string();
    let trace_this = should_log_request(peer, &path, &method);
    let req_tag = if trace_this {
        let id = Uuid::new_v4().simple().to_string()[..8].to_string();
        state
            .logger
            .log_incoming(&id, peer, method.as_str(), &uri_str, req.headers());
        Some(id)
    } else {
        None
    };

    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    let allowed_origin = origin
        .as_deref()
        .filter(|o| ALLOWED_TAURI_ORIGINS.contains(o))
        .map(String::from);

    if method == Method::OPTIONS && !path.starts_with("/dav") {
        let mut res = StatusCode::NO_CONTENT.into_response();
        if let Some(orig) = allowed_origin {
            let h = res.headers_mut();
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, orig.parse().unwrap());
            h.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                "GET, POST, PUT, PATCH, DELETE, OPTIONS".parse().unwrap(),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                "Content-Type, Authorization, X-Device-Token, X-AirBridge-Instance, X-File-Name, X-Transfer-Id, X-Expected-Sha256"
                    .parse()
                    .unwrap(),
            );
            h.insert(header::ACCESS_CONTROL_MAX_AGE, "86400".parse().unwrap());
        }
        if let Some(id) = req_tag {
            state.logger.log_line(&format!(
                "[{id}] <<< OPTIONS 204 elapsed={}ms",
                started.elapsed().as_millis()
            ));
        }
        return res;
    }

    let mut res = next.run(req).await;
    let h = res.headers_mut();
    if let Some(orig) = allowed_origin {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, orig.parse().unwrap());
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "X-AirBridge-Id, X-AirBridge-Kind, X-AirBridge-Name, X-AirBridge-Sha256, X-AirBridge-Created-At, X-Settings-Rev"
                .parse()
                .unwrap(),
        );
    }
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }

    if let Some(id) = req_tag {
        let path = crate::reqlog::masked_uri(&path);
        state.logger.log_line(&format!(
            "[{id}] <<< {} {path} -> status={} elapsed={}ms",
            method.as_str(),
            res.status().as_u16(),
            started.elapsed().as_millis()
        ));
    }
    res
}

pub fn is_direct_loopback(peer: Option<SocketAddr>, headers: &HeaderMap) -> bool {
    let Some(addr) = peer else {
        return false;
    };
    if !addr.ip().is_loopback() {
        return false;
    }
    let proxied = headers.keys().any(|k| {
        let s = k.as_str();
        s == "forwarded"
            || s == "x-real-ip"
            || s.starts_with("x-forwarded-")
            || s.starts_with("tailscale-")
    });
    !proxied
}

pub fn require_local_admin(
    state: &AppState,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    if !is_direct_loopback(peer, headers) {
        return Err(json_err(StatusCode::FORBIDDEN, "仅允许在 Windows 本机执行管理操作"));
    }
    if let Some(inst) = headers.get("x-airbridge-instance").and_then(|v| v.to_str().ok()) {
        if inst == state.instance_token {
            return Ok(());
        }
    }
    if let Some(orig) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if ALLOWED_TAURI_ORIGINS.contains(&orig) {
            return Ok(());
        }
    }
    let no_foreign_origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|o| {
            ALLOWED_TAURI_ORIGINS.contains(&o)
                || o.starts_with("http://127.0.0.1:")
                || o.starts_with("http://localhost:")
        })
        .unwrap_or(true);
    if no_foreign_origin {
        Ok(())
    } else {
        Err(json_err(StatusCode::FORBIDDEN, "拒绝跨源本机管理请求"))
    }
}

fn clean_token_str(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '\u{200b}' | '\u{feff}' | '\u{200e}' | '\u{200f}'))
        .collect()
}

pub fn extract_raw_token(headers: &HeaderMap) -> Option<String> {
    // 1. Direct X-Device-Token (or tolerant header key matching `device-token`)
    for (k, v) in headers.iter() {
        let key_lc = k.as_str().trim().to_ascii_lowercase();
        if key_lc == "x-device-token" || key_lc == "device-token" || key_lc.ends_with("device-token") {
            let s = String::from_utf8_lossy(v.as_bytes());
            let cleaned = clean_token_str(&s);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }

    // 2. Authorization: Bearer / Basic / raw ab_ token
    if let Some(auth_val) = headers.get(header::AUTHORIZATION) {
        let auth = String::from_utf8_lossy(auth_val.as_bytes());
        let auth_trim = auth.trim();
        if let Some(bearer) = auth_trim
            .strip_prefix("Bearer ")
            .or_else(|| auth_trim.strip_prefix("bearer "))
        {
            let cleaned = clean_token_str(bearer);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
        if let Some(basic_b64) = auth_trim
            .strip_prefix("Basic ")
            .or_else(|| auth_trim.strip_prefix("basic "))
        {
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(basic_b64.trim()) {
                if let Ok(cred) = String::from_utf8(decoded) {
                    if let Some((user, pass)) = cred.split_once(':') {
                        let p = clean_token_str(pass);
                        let u = clean_token_str(user);
                        if !p.is_empty() {
                            return Some(p);
                        } else if u.starts_with("ab") {
                            return Some(u);
                        }
                    }
                }
            }
        }
        let raw_clean = clean_token_str(auth_trim);
        if raw_clean.starts_with("ab_") || raw_clean.starts_with("abs_") {
            return Some(raw_clean);
        }
    }

    // 3. Session Cookie
    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for pair in cookie_hdr.split(';') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                if k.trim() == "airbridge_session" {
                    let cleaned = clean_token_str(v);
                    if !cleaned.is_empty() {
                        return Some(cleaned);
                    }
                }
            }
        }
    }
    None
}

pub fn authenticate_or_local_with_query(
    state: &AppState,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<Option<DeviceRecord>, (StatusCode, Json<serde_json::Value>)> {
    let candidate = extract_raw_token(headers).or_else(|| {
        query_token
            .map(clean_token_str)
            .filter(|s| !s.is_empty())
    });

    if let Some(token) = candidate {
        match state.db.authenticate_token(&token) {
            Ok(dev) => return Ok(Some(dev)),
            Err(e) => {
                state.logger.log_line(&format!(
                    "[AUTH FAIL] peer={peer:?} token_len={} err={e}",
                    token.len()
                ));
                return Err(json_err(StatusCode::UNAUTHORIZED, &e));
            }
        }
    }
    if require_local_admin(state, peer, headers).is_ok() {
        return Ok(None);
    }
    state.logger.log_line(&format!(
        "[AUTH MISSING] peer={peer:?} no X-Device-Token / Authorization / Cookie / ?token provided"
    ));
    Err(json_err(
        StatusCode::UNAUTHORIZED,
        "设备尚未配对或缺少 X-Device-Token 请求头",
    ))
}

pub fn authenticate_or_local(
    state: &AppState,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
) -> Result<Option<DeviceRecord>, (StatusCode, Json<serde_json::Value>)> {
    authenticate_or_local_with_query(state, peer, headers, None)
}

fn json_err(status: StatusCode, detail: &str) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(serde_json::json!({ "detail": detail })))
}

fn preferred_base_url(state: &AppState, port: u16, lan_ips: &[String], settings: &AppSettings) -> String {
    let ts = settings.tailscale_domain.trim().trim_end_matches('/');
    if !settings.listen_lan && !ts.is_empty() {
        if ts.starts_with("http://") || ts.starts_with("https://") {
            return ts.to_string();
        }
        return format!("https://{ts}");
    }
    if let Some(ip) = lan_ips.first() {
        return format!("http://{ip}:{port}");
    }
    format!("http://{}:{port}", state.mdns_host)
}

async fn api_debug_logs(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let content = state.logger.read_tail(64 * 1024);
    Ok(Json(serde_json::json!({
        "log_path": state.logger.path().to_string_lossy(),
        "content": content,
    })))
}

async fn api_status(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<ServerStatus>, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let settings = state
        .db
        .get_settings()
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let (listening_lan, port) = state.controller.current_binding();
    let lan_ips = crate::mdns::detect_lan_ipv4s();
    let summary = state
        .db
        .status_summary()
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let base = preferred_base_url(&state, port, &lan_ips, &settings);
    let externally_reachable = listening_lan || !settings.tailscale_domain.trim().is_empty();

    Ok(Json(ServerStatus {
        listening_lan,
        port,
        lan_ips,
        mdns_host: format!("http://{}:{port}", state.mdns_host),
        mdns_active: state.controller.mdns_active(),
        webdav_enabled: settings.webdav_enabled,
        webdav_url: if externally_reachable { format!("{base}/dav") } else { String::new() },
        drop_url: if externally_reachable { format!("{base}/drop") } else { String::new() },
        quick_send_url: format!("{base}/api/quick-send"),
        quick_pull_url: format!("{base}/api/quick-pull"),
        active_devices: summary.active_devices,
        paired_devices: summary.paired_devices,
        active_total_count: summary.active_total,
        archived_count: summary.archived,
        inbound_count: summary.inbound,
        outbound_pending_count: summary.outbound_pending,
    }))
}

async fn api_events(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let mut rx = state.events.subscribe();
    let stream = async_stream_from_broadcast(&mut rx, state.events.subscribe());
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn async_stream_from_broadcast(
    _unused: &mut broadcast::Receiver<RealtimeEvent>,
    rx: broadcast::Receiver<RealtimeEvent>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    futures_util::stream::unfold(rx, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(ev) => {
                    let json = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
                    return Some((Ok(Event::default().data(json)), receiver));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let json = serde_json::to_string(&RealtimeEvent::TransfersBatchChanged)
                        .unwrap_or_else(|_| "{}".into());
                    return Some((Ok(Event::default().data(json)), receiver));
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
}

async fn api_get_settings(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let (rev, s) = state
        .db
        .get_settings_with_rev()
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let mut res = Json(s).into_response();
    if let Ok(val) = format!("{}:{rev}", state.db.settings_epoch).parse() {
        res.headers_mut().insert("X-Settings-Rev", val);
    }
    Ok(res)
}

pub async fn update_settings_serialized<F>(
    state: &AppState,
    mutate: F,
) -> Result<AppSettings, (StatusCode, Json<serde_json::Value>)>
where
    F: FnOnce(&AppSettings) -> Result<AppSettings, (StatusCode, Json<serde_json::Value>)>,
{
    update_settings_serialized_with_rev(state, mutate)
        .await
        .map(|(_, s)| s)
}

pub async fn update_settings_serialized_with_rev<F>(
    state: &AppState,
    mutate: F,
) -> Result<(u64, AppSettings), (StatusCode, Json<serde_json::Value>)>
where
    F: FnOnce(&AppSettings) -> Result<AppSettings, (StatusCode, Json<serde_json::Value>)>,
{
    let _guard = state.controller.settings_lock.lock().await;
    let prev = state
        .db
        .get_settings()
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let mut next = mutate(&prev)?;

    if !matches!(next.capsule_position.as_str(), "bottom-right" | "top-right") {
        return Err(json_err(StatusCode::BAD_REQUEST, "胶囊位置应为 bottom-right 或 top-right"));
    }
    if next.port != 0 && next.port < 1024 {
        next.port = 54880;
    }
    if !matches!(next.theme_mode.as_str(), "system" | "light" | "dark") {
        next.theme_mode = "system".into();
    }
    if !matches!(
        next.palette.as_str(),
        "apple-blue"
            | "apple-space"
            | "warm-paper"
            | "classic-cobalt"
            | "celadon-slate"
            | "ink-graphite"
    ) {
        next.palette = "apple-blue".into();
    }
    if !matches!(next.language.as_str(), "zh" | "en") {
        next.language = if matches!(prev.language.as_str(), "zh" | "en") {
            prev.language.clone()
        } else {
            crate::win_shell::detect_system_ui_language().into()
        };
    }

    let need_rebind = prev.listen_lan != next.listen_lan || prev.port != next.port;
    if need_rebind {
        let actual_port = state
            .controller
            .start_or_reload(state.clone(), next.listen_lan, next.port)
            .await
            .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
        if next.port != 0 {
            next.port = actual_port;
        }
    }

    let rev = state
        .db
        .save_settings_with_rev(&next)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let need_mirror_sync = prev.save_dir != next.save_dir || prev.auto_save_files != next.auto_save_files;
    if need_mirror_sync {
        // Immediately bump `migration_gen` under `mirror_commit_gate` BEFORE releasing `settings_lock`
        // so any concurrent in-flight export targeting the previous `save_dir` rolls back cleanly!
        state.engine.bump_migration_gen();
    }
    // Release `settings_lock` BEFORE running mirror migration so unrelated settings toggles never block!
    drop(_guard);
    let _ = state.events.send(RealtimeEvent::SettingsChanged);
    if need_mirror_sync {
        state.engine.sync_outbound_mirrors().await;
    }
    Ok((rev, next))
}

async fn api_put_settings(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(next): Json<AppSettings>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let (rev, updated) = update_settings_serialized_with_rev(&state, |_| Ok(next)).await?;
    let mut res = Json(updated).into_response();
    if let Ok(val) = format!("{}:{rev}", state.db.settings_epoch).parse() {
        res.headers_mut().insert("X-Settings-Rev", val);
    }
    Ok(res)
}

async fn api_patch_settings(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(patch): Json<serde_json::Value>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let (rev, updated) = update_settings_serialized_with_rev(&state, |prev| {
        let mut merged = serde_json::to_value(prev)
            .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
        if let (Some(dst), Some(src)) = (merged.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        serde_json::from_value(merged)
            .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("设置字段格式错误：{e}")))
    })
    .await?;
    let mut res = Json(updated).into_response();
    if let Ok(val) = format!("{}:{rev}", state.db.settings_epoch).parse() {
        res.headers_mut().insert("X-Settings-Rev", val);
    }
    Ok(res)
}

async fn api_list_devices(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let devices = state.db.list_devices().map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let lan_ips = crate::mdns::detect_lan_ipv4s();
    let (_, port) = state.controller.current_binding();
    Ok(Json(serde_json::json!({
        "devices": devices,
        "lan_ips": lan_ips,
        "mdns_host": format!("http://{}:{port}", state.mdns_host),
        "port": port,
    })))
}

#[derive(Deserialize)]
struct CreateDeviceReq {
    name: String,
}

async fn api_create_device(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CreateDeviceReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let (device, token) = state
        .db
        .create_device(&req.name)
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?;
    let (code, expires_at) = state
        .db
        .issue_pairing_code(&device.device_id, 600)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let _ = state.events.send(RealtimeEvent::DeviceChanged);
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "device": device,
            "token": token,
            "pairing_code": code,
            "expires_at": expires_at,
        })),
    ))
}

async fn api_revoke_device(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    state.db.revoke_device(&id).map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?;
    let _ = state.events.send(RealtimeEvent::DeviceChanged);
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn api_delete_device_record(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    state
        .db
        .delete_device_record(&id)
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?;
    let _ = state.events.send(RealtimeEvent::DeviceChanged);
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn api_issue_pairing_code(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let (code, expires_at) = state
        .db
        .issue_pairing_code(&id, 600)
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?;
    Ok(Json(serde_json::json!({
        "code": code,
        "expires_at": expires_at,
    })))
}

async fn api_device_qr(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let code = if let Some(c) = q.get("code").filter(|s| s.len() == 6) {
        c.clone()
    } else {
        let (c, _) = state
            .db
            .issue_pairing_code(&id, 600)
            .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?;
        c
    };

    let settings = state.db.get_settings().map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let (_, port) = state.controller.current_binding();
    let lan_ips = crate::mdns::detect_lan_ipv4s();
    let base = q
        .get("base")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| preferred_base_url(&state, port, &lan_ips, &settings));

    let target_url = format!("{base}/drop?code={code}");
    let svg = render_svg_qr(&target_url).map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    Ok((
        [(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")],
        svg,
    )
        .into_response())
}

#[derive(Deserialize)]
struct ExchangeReq {
    code: String,
}

async fn api_exchange_code(
    State(state): State<AppState>,
    Json(req): Json<ExchangeReq>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let (device, session_token) = state
        .db
        .redeem_pairing_code(&req.code)
        .map_err(|e| json_err(StatusCode::UNAUTHORIZED, &e))?;
    let _ = state.events.send(RealtimeEvent::DeviceChanged);

    let cookie = format!(
        "airbridge_session={session_token}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax"
    );
    let body = Json(serde_json::json!({
        "device": device,
        "token": session_token,
    }));
    Ok(([(header::SET_COOKIE, cookie)], body).into_response())
}

async fn api_session(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let dev = authenticate_or_local(&state, Some(peer), &headers)?;
    let maybe_cookie = extract_raw_token(&headers).map(|tok| {
        format!("airbridge_session={tok}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax")
    });
    let json = Json(serde_json::json!({
        "authenticated": true,
        "device": dev,
    }));
    if let Some(c) = maybe_cookie {
        Ok(([(header::SET_COOKIE, c)], json).into_response())
    } else {
        Ok(json.into_response())
    }
}

async fn api_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Some(tok) = extract_raw_token(&headers) {
        let _ = state.db.revoke_session_token(&tok);
    }
    let clear_cookie = "airbridge_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax";
    (
        [(header::SET_COOKIE, clear_cookie)],
        Json(serde_json::json!({ "ok": true })),
    )
        .into_response()
}

type ApiError = (StatusCode, Json<serde_json::Value>);
type SendResult = Result<(StatusCode, Json<serde_json::Value>), ApiError>;

fn shortcut_base(state: &AppState) -> Result<String, ApiError> {
    let settings = state.db.get_settings().map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let (listening_lan, port) = state.controller.current_binding();
    let ts = settings.tailscale_domain.trim().trim_end_matches('/');
    if !listening_lan && !ts.is_empty() {
        return Ok(if ts.starts_with("http://") || ts.starts_with("https://") {
            ts.to_string()
        } else {
            format!("https://{ts}")
        });
    }
    // Prefer dedicated pollution-free `.local` mDNS hostname for persistent iOS Shortcut URLs
    // so router DHCP IP changes NEVER break saved iPhone Shortcuts!
    if listening_lan && state.controller.mdns_active() && !state.mdns_host.trim().is_empty() {
        return Ok(format!("http://{}:{port}", state.mdns_host));
    }
    Ok(preferred_base_url(state, port, &crate::mdns::detect_lan_ipv4s(), &settings))
}

async fn api_issue_shortcut_token(
    State(state): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap, AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_local_admin(&state, Some(peer), &headers)?;
    let base = shortcut_base(&state)?;
    let token = state.db.issue_shortcut_token(&id).map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?;
    let (_, port) = state.controller.current_binding();
    let mdns = format!("http://{}:{port}", state.mdns_host);
    Ok(Json(serde_json::json!({
        "token": token,
        "send_url": format!("{base}/api/s/{token}/send"),
        "clipboard_url": format!("{base}/api/s/{token}/clipboard"),
        "pull_url": format!("{base}/api/s/{token}/pull"),
        "send_mdns_url": format!("{mdns}/api/s/{token}/send"),
        "pull_mdns_url": format!("{mdns}/api/s/{token}/pull"),
    })))
}

async fn api_my_shortcut_urls(
    State(state): State<AppState>, headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = extract_raw_token(&headers).ok_or_else(|| json_err(StatusCode::UNAUTHORIZED, "请先配对"))?;
    state.db.authenticate_token(&token).map_err(|e| json_err(StatusCode::UNAUTHORIZED, &e))?;
    let base = shortcut_base(&state)?;
    Ok(Json(serde_json::json!({
        "send_url": format!("{base}/api/s/{token}/send"),
        "clipboard_url": format!("{base}/api/s/{token}/clipboard"),
        "pull_url": format!("{base}/api/s/{token}/pull"),
    })))
}

async fn api_shortcuts_guide(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let settings = state.db.get_settings().map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let (_, port) = state.controller.current_binding();
    let lan_ips = crate::mdns::detect_lan_ipv4s();
    let lan_base = preferred_base_url(&state, port, &lan_ips, &settings);
    let mdns_base = format!("http://{}:{port}", state.mdns_host);

    // Primary recommended endpoints use direct LAN IP; secondary uses native Windows COMPUTERNAME.local
    let smb_endpoint = lan_ips
        .first()
        .map(|ip| format!("smb://{ip}"))
        .unwrap_or_else(|| format!("smb://{}", state.mdns_host));
    Ok(Json(serde_json::json!({
        "instructions": include_str!("../../shortcuts/README.md"),
        "mdns_base": mdns_base,
        "lan_base": lan_base,
        "tailscale_domain": settings.tailscale_domain,
        "quick_send_endpoint": format!("{lan_base}/api/quick-send"),
        "quick_send_lan_endpoint": format!("{lan_base}/api/quick-send"),
        "quick_send_mdns_endpoint": format!("{mdns_base}/api/quick-send"),
        "quick_pull_endpoint": format!("{lan_base}/api/quick-pull"),
        "quick_pull_lan_endpoint": format!("{lan_base}/api/quick-pull"),
        "quick_pull_mdns_endpoint": format!("{mdns_base}/api/quick-pull"),
        "smb_endpoint": smb_endpoint,
        "webdav_endpoint": format!("{lan_base}/dav"),
        "webdav_mdns_endpoint": format!("{mdns_base}/dav"),
        "webdav_username": "airbridge",
    })))
}

struct WireTap {
    total_bytes: usize,
    head_preview: Vec<u8>,
    fallback_chunks: Option<Vec<Bytes>>,
    fallback_tail: Vec<u8>,
    fallback_bytes: usize,
    saw_stream_error: bool,
}

const MAX_FALLBACK_BUFFER: usize = 64 * 1024 * 1024;
const MAX_FALLBACK_CHUNKS: usize = 8192;
const FALLBACK_COALESCE_SLAB: usize = 64 * 1024;
const FALLBACK_COMPACT_SLAB: usize = 1024 * 1024;

impl WireTap {
    fn record_chunk(&mut self, bytes: &Bytes, already_committed: bool) {
        self.total_bytes += bytes.len();
        if self.head_preview.len() < 2048 {
            let take = (2048 - self.head_preview.len()).min(bytes.len());
            self.head_preview.extend_from_slice(&bytes[..take]);
        }
        if already_committed {
            self.fallback_chunks = None;
            self.fallback_tail.clear();
            self.fallback_bytes = 0;
            return;
        }
        let next_fb = self.fallback_bytes.saturating_add(bytes.len());
        if next_fb > MAX_FALLBACK_BUFFER || self.fallback_chunks.is_none() {
            self.fallback_chunks = None;
            self.fallback_tail.clear();
            self.fallback_bytes = 0;
            return;
        }
        if let Some(ref mut chunks) = self.fallback_chunks {
            let slab_target = if chunks.len() >= MAX_FALLBACK_CHUNKS / 2 {
                FALLBACK_COMPACT_SLAB
            } else {
                FALLBACK_COALESCE_SLAB
            };
            if bytes.len() >= 4096
                && chunks.len() < MAX_FALLBACK_CHUNKS / 2
                && self.fallback_tail.is_empty()
            {
                chunks.push(bytes.clone());
            } else {
                self.fallback_tail.extend_from_slice(bytes);
                if self.fallback_tail.len() >= slab_target {
                    if chunks.len() + 1 < MAX_FALLBACK_CHUNKS {
                        let slab = std::mem::take(&mut self.fallback_tail);
                        chunks.push(Bytes::from(slab));
                    } else {
                        self.fallback_chunks = None;
                        self.fallback_tail.clear();
                        self.fallback_bytes = 0;
                        return;
                    }
                }
            }
            self.fallback_bytes = next_fb;
        }
    }

    fn record_error(&mut self) {
        self.saw_stream_error = true;
        self.fallback_chunks = None;
        self.fallback_tail.clear();
        self.fallback_bytes = 0;
    }
}

struct ReturnableBodyStream<S> {
    inner: Option<S>,
    return_slot: Arc<Mutex<Option<S>>>,
}

impl<S: futures_util::Stream + Unpin> futures_util::Stream for ReturnableBodyStream<S> {
    type Item = S::Item;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.inner.as_mut() {
            Some(s) => std::pin::Pin::new(s).poll_next(cx),
            None => std::task::Poll::Ready(None),
        }
    }
}

impl<S> Drop for ReturnableBodyStream<S> {
    fn drop(&mut self) {
        if let Some(s) = self.inner.take() {
            if let Ok(mut guard) = self.return_slot.lock() {
                *guard = Some(s);
            }
        }
    }
}

async fn api_quick_send(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let device = authenticate_or_local_with_query(&state, Some(peer), &headers, q.get("token").map(String::as_str))?;
    receive_shortcut(state, device, headers, req, false).await
}

async fn api_shortcut_send(
    State(state): State<AppState>, AxumPath(token): AxumPath<String>, headers: HeaderMap, req: Request<Body>,
) -> SendResult {
    let device = state.db.authenticate_token(&token).map_err(|e| json_err(StatusCode::UNAUTHORIZED, &e))?;
    receive_shortcut(state, Some(device), headers, req, true).await
}

#[derive(Deserialize)]
struct ClipboardText {
    text: String,
}

// This is a paste action, not an inbox transfer. Never log the body or deduplicate
// a repeated copy: the user may have overwritten the Windows clipboard in between.
async fn api_shortcut_clipboard(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
    req: Request<Body>,
) -> SendResult {
    state.db.authenticate_token(&token).map_err(|e| json_err(StatusCode::UNAUTHORIZED, &e))?;
    let content_type = req.headers().get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or("").trim();
    if !content_type.eq_ignore_ascii_case("application/json") {
        return Err(json_err(StatusCode::UNSUPPORTED_MEDIA_TYPE, "请将快捷指令的请求体设为 JSON"));
    }
    let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024).await
        .map_err(|_| json_err(StatusCode::PAYLOAD_TOO_LARGE, "剪贴板请求过大或不完整，最大 1 MiB"))?;
    let ClipboardText { text } = serde_json::from_slice(&bytes)
        .map_err(|_| json_err(StatusCode::BAD_REQUEST, "请将 JSON 的 text 字段设为剪贴板文本"))?;
    if text.trim().is_empty() || text.contains('\0') {
        return Err(json_err(StatusCode::UNPROCESSABLE_ENTITY, "剪贴板为空或含有无效字符"));
    }
    let settings = state.db.get_settings().map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    if !settings.auto_clipboard {
        return Err(json_err(StatusCode::FORBIDDEN, "请在电脑设置中开启「手机来件自动写入剪贴板」"));
    }
    let write = state.clipboard_writer.ok_or_else(|| {
        json_err(StatusCode::SERVICE_UNAVAILABLE, "电脑剪贴板暂不可用")
    })?;
    tokio::task::spawn_blocking(move || write(&text, settings.language == "en"))
        .await
        .map_err(|_| json_err(StatusCode::INTERNAL_SERVER_ERROR, "剪贴板任务失败"))?
        .map_err(|e| json_err(StatusCode::SERVICE_UNAVAILABLE, &e))?;
    Ok((StatusCode::OK, Json(serde_json::json!({ "copied": true }))))
}

async fn receive_shortcut(
    state: AppState, device: Option<DeviceRecord>, headers: HeaderMap, req: Request<Body>, path_token: bool,
) -> SendResult {
    let dev_label = device
        .as_ref()
        .map(|d| format!("{}({})", d.name, d.device_id))
        .unwrap_or_else(|| "local-admin".into());

    let raw_ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let ct_lower = raw_ct.to_ascii_lowercase();

    state.logger.log_line(&format!(
        "[QUICK-SEND] auth_ok device={dev_label} content_type={raw_ct:?}"
    ));

    if ct_lower.starts_with("multipart/form-data") {
        let boundary = extract_multipart_boundary(&raw_ct).ok_or_else(|| {
            state
                .logger
                .log_line(&format!("[QUICK-SEND ERROR] missing boundary in {raw_ct:?}"));
            json_err(StatusCode::BAD_REQUEST, "multipart/form-data 缺少 boundary 参数")
        })?;

        let committed_parts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recoverable_header_err = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tap = Arc::new(Mutex::new(WireTap {
            total_bytes: 0,
            head_preview: Vec::with_capacity(2048),
            fallback_chunks: Some(Vec::with_capacity(64)),
            fallback_tail: Vec::new(),
            fallback_bytes: 0,
            saw_stream_error: false,
        }));
        let tap_for_stream = tap.clone();
        let committed_for_stream = committed_parts.clone();

        let tapped_data_stream = req.into_body().into_data_stream().map(move |chunk_res| {
            match chunk_res {
                Ok(ref bytes) => {
                    if let Ok(mut g) = tap_for_stream.lock() {
                        let done = committed_for_stream.load(std::sync::atomic::Ordering::Relaxed) > 0;
                        g.record_chunk(bytes, done);
                    }
                }
                Err(_) => {
                    if let Ok(mut g) = tap_for_stream.lock() {
                        g.record_error();
                    }
                }
            }
            chunk_res
        });

        let return_slot = Arc::new(Mutex::new(None));
        let body_stream = ReturnableBodyStream {
            inner: Some(tapped_data_stream),
            return_slot: return_slot.clone(),
        };

        let multer_mp = multer::Multipart::new(body_stream, boundary.clone());
        match handle_multer_ingest(
            &state,
            multer_mp,
            "inbound",
            device.clone(),
            "shortcut",
            path_token,
            Some(&committed_parts),
            Some(&recoverable_header_err),
        )
        .await
        {
            Ok(ok_res) => {
                let total = tap.lock().map(|g| g.total_bytes).unwrap_or(0);
                state.logger.log_line(&format!(
                    "[QUICK-SEND OK] multipart ingested raw_stream_bytes={total} status={}",
                    ok_res.0.as_u16()
                ));
                return Ok(ok_res);
            }
            Err((status, err_json)) => {
                let already_committed = committed_parts.load(std::sync::atomic::Ordering::SeqCst);
                let syntax_recoverable = recoverable_header_err.load(std::sync::atomic::Ordering::SeqCst);
                let head_str = tap
                    .lock()
                    .map(|g| escape_wire_preview(&g.head_preview))
                    .unwrap_or_default();

                // Attempt tolerant raw byte-boundary fallback ONLY on genuine header syntax rejection from multer
                // BEFORE committing any item: first bounded-drain any unpolled tail of `return_slot`, then validate
                // complete RFC 2046 boundary structure + full integrity metadata!
                if already_committed == 0 && syntax_recoverable {
                    let rem_opt = return_slot.lock().ok().and_then(|mut g| g.take());
                    if let Some(mut rem_stream) = rem_opt {
                        while let Some(chunk_res) = rem_stream.next().await {
                            if chunk_res.is_err() {
                                break;
                            }
                            let over_cap = tap
                                .lock()
                                .map(|g| g.fallback_chunks.is_none() || g.saw_stream_error)
                                .unwrap_or(true);
                            if over_cap {
                                break;
                            }
                        }
                    }
                }

                let (total, fallback_chunks, fallback_tail, fb_len, stream_err) = {
                    let mut g = tap.lock().unwrap();
                    (
                        g.total_bytes,
                        g.fallback_chunks.take(),
                        std::mem::take(&mut g.fallback_tail),
                        g.fallback_bytes,
                        g.saw_stream_error,
                    )
                };
                state.logger.log_line(&format!(
                    "[QUICK-SEND MULTIPART WARN] status={} err={} raw_bytes={total} committed={already_committed} syntax_rec={syntax_recoverable} head=\"{head_str}\"",
                    status.as_u16(),
                    err_json.0
                ));

                if already_committed == 0 && syntax_recoverable && !stream_err {
                    if let Some(chunks) = fallback_chunks.filter(|_| fb_len > 0) {
                        let mut raw_all = Vec::with_capacity(fb_len);
                        for c in chunks {
                            raw_all.extend_from_slice(&c);
                        }
                        raw_all.extend_from_slice(&fallback_tail);
                        match fallback_parse_multipart(
                            &state, &raw_all, &boundary, "inbound", device, "shortcut", path_token,
                        )
                        .await
                        {
                            Ok(recovered) => {
                                state.logger.log_line(&format!(
                                    "[QUICK-SEND RECOVERED] fallback boundary parser succeeded! raw_bytes={total}"
                                ));
                                return Ok(recovered);
                            }
                            Err(FallbackParseError::Client(api_err)) => {
                                return Err(api_err);
                            }
                            Err(FallbackParseError::Framing) => {}
                        }
                    }
                }
                return Err((status, err_json));
            }
        }
    }

    let raw_name = headers
        .get("x-file-name")
        .map(|v| {
            let raw_str = String::from_utf8_lossy(v.as_bytes());
            percent_decode_str(raw_str.trim()).decode_utf8_lossy().into_owned()
        })
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            headers
                .get(header::CONTENT_DISPOSITION)
                .map(|v| v.as_bytes())
                .and_then(|b| extract_part_disposition_bytes(b).1)
        });

    let raw_req_id = match headers.get("x-transfer-id") {
        Some(v) => {
            let s = v
                .to_str()
                .map_err(|_| json_err(StatusCode::BAD_REQUEST, "X-Transfer-Id 头包含非法字符"))?
                .trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        None => None,
    };
    let raw_exp_sha = match headers.get("x-expected-sha256") {
        Some(v) => {
            let s = v
                .to_str()
                .map_err(|_| json_err(StatusCode::BAD_REQUEST, "X-Expected-Sha256 头包含非法字符"))?
                .trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        None => None,
    };
    let raw_exp_size = match headers.get("x-expected-size") {
        Some(v) => {
            let s = v
                .to_str()
                .map_err(|_| json_err(StatusCode::BAD_REQUEST, "X-Expected-Size 头包含非法字符"))?;
            parse_expected_size_field(s)?
        }
        None => None,
    };
    let has_raw_meta = raw_req_id.is_some() || raw_exp_sha.is_some() || raw_exp_size.is_some();

    if raw_name.is_none() && ct_lower.starts_with("application/json") {
        let bytes = axum::body::to_bytes(req.into_body(), 8 * 1024 * 1024)
            .await
            .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取请求失败：{e}")))?;
        state.logger.log_line(&format!("[QUICK-SEND JSON] len={}", bytes.len()));
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            if let Some(text) = val
                .get("text")
                .or_else(|| val.get("content"))
                .or_else(|| val.get("value"))
                .and_then(|v| v.as_str())
            {
                let title = val.get("title").and_then(|v| v.as_str());
                let json_tid = val
                    .get("transfer_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let (item, replayed) = state
                    .engine
                    .ingest_text_with_meta_typed(
                        text,
                        "inbound",
                        title,
                        device,
                        "shortcut",
                        raw_req_id.or(json_tid),
                        raw_exp_sha,
                        raw_exp_size,
                    )
                    .await
                    .map_err(map_ingest_err)?;
                return Ok((
                    if replayed { StatusCode::OK } else { StatusCode::CREATED },
                    Json(serde_json::json!({ "item": item, "items": [item], "replayed": replayed })),
                ));
            }
        }
        if !path_token {
            return Err(json_err(StatusCode::BAD_REQUEST, "无效的 JSON 格式或缺少 text 字段"));
        }
        // On /api/s/:token/send, if an actual .json file without a `text` key was uploaded as raw body, store it as a file!
        let (item, replayed) = state
            .engine
            .ingest_stream_typed(
                std::io::Cursor::new(bytes.to_vec()),
                IngestMeta {
                    requested_id: raw_req_id,
                    direction: "inbound".into(),
                    original_name: None,
                    content_type_hint: Some(ct_lower),
                    expected_sha256: raw_exp_sha,
                    expected_size: raw_exp_size,
                    device,
                    channel: "shortcut".into(),
                    preview_bytes: None,
                },
            )
            .await
            .map_err(map_ingest_err)?;
        return Ok((
            if replayed { StatusCode::OK } else { StatusCode::CREATED },
            Json(serde_json::json!({ "item": item, "items": [item], "replayed": replayed })),
        ));
    }

    if path_token && ct_lower.starts_with("application/x-www-form-urlencoded") {
        use axum::extract::FromRequest;
        let axum::Form(fields) = axum::Form::<Vec<(String, String)>>::from_request(req, &state)
            .await
            .map_err(|_| json_err(StatusCode::BAD_REQUEST, "无法解析文本表单"))?;
        if fields.is_empty() {
            return Err(json_err(StatusCode::BAD_REQUEST, "文本表单为空"));
        }
        if has_raw_meta && fields.len() != 1 {
            return Err(json_err(
                StatusCode::BAD_REQUEST,
                "携带单件完整性或幂等头时仅允许提交单个表单字段",
            ));
        }
        let mut req_id_once = raw_req_id;
        let mut exp_sha_once = raw_exp_sha;
        let mut exp_sz_once = raw_exp_size;
        let mut items = Vec::new();
        let mut any_new = false;
        for (_, value) in fields {
            let (item, replayed) = state
                .engine
                .ingest_text_with_meta_typed(
                    &value,
                    "inbound",
                    None,
                    device.clone(),
                    "shortcut",
                    req_id_once.take(),
                    exp_sha_once.take(),
                    exp_sz_once.take(),
                )
                .await
                .map_err(map_ingest_err)?;
            any_new |= !replayed;
            items.push(item);
        }
        return Ok((
            if any_new { StatusCode::CREATED } else { StatusCode::OK },
            Json(serde_json::json!({ "item": items.first(), "items": items, "replayed": !any_new })),
        ));
    }
    if raw_name.is_none() && (ct_lower.starts_with("text/plain") || ct_lower.starts_with("application/x-www-form-urlencoded")) {
        let bytes = axum::body::to_bytes(req.into_body(), 8 * 1024 * 1024)
            .await
            .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取文本失败：{e}")))?;
        state.logger.log_line(&format!("[QUICK-SEND TEXT] len={}", bytes.len()));
        let text_cow = if has_raw_meta {
            std::borrow::Cow::Borrowed(std::str::from_utf8(&bytes).map_err(|_| {
                json_err(StatusCode::UNPROCESSABLE_ENTITY, "文本内容不是合法的 UTF-8 编码")
            })?)
        } else {
            String::from_utf8_lossy(&bytes)
        };
        if text_cow.trim().is_empty() && !has_raw_meta {
            return Err(json_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "快捷指令传入文本为空（剪贴板无内容）",
            ));
        }
        let (item, replayed) = state
            .engine
            .ingest_text_with_meta_typed(
                &text_cow,
                "inbound",
                None,
                device,
                "shortcut",
                raw_req_id,
                raw_exp_sha,
                raw_exp_size,
            )
            .await
            .map_err(map_ingest_err)?;
        return Ok((
            if replayed { StatusCode::OK } else { StatusCode::CREATED },
            Json(serde_json::json!({ "item": item, "items": [item], "replayed": replayed })),
        ));
    }

    // Raw file/clipboard body mode
    let data_stream = req
        .into_body()
        .into_data_stream()
        .map(|res| res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e)));
    let reader = StreamReader::new(data_stream);

    let (item, replayed) = state
        .engine
        .ingest_stream_typed(
            reader,
            IngestMeta {
                requested_id: raw_req_id,
                direction: "inbound".into(),
                original_name: raw_name,
                content_type_hint: if ct_lower.is_empty() {
                    None
                } else {
                    Some(ct_lower)
                },
                expected_sha256: raw_exp_sha,
                expected_size: raw_exp_size,
                device,
                channel: "shortcut".into(),
                preview_bytes: None,
            },
        )
        .await
        .map_err(|e| {
            state
                .logger
                .log_line(&format!("[QUICK-SEND RAW ERR] err={e}"));
            map_ingest_err(e)
        })?;

    state.logger.log_line(&format!(
        "[QUICK-SEND RAW OK] id={} name={:?} size={}",
        item.id, item.name, item.size_bytes
    ));
    Ok((
        if replayed { StatusCode::OK } else { StatusCode::CREATED },
        Json(serde_json::json!({
            "item": item,
            "items": [item],
            "replayed": replayed,
        })),
    ))
}

fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for seg in content_type.split(';').skip(1) {
        let s = seg.trim();
        if let Some((k, v)) = s.split_once('=') {
            if k.trim().eq_ignore_ascii_case("boundary") {
                let b = v.trim().trim_matches('"').trim();
                if !b.is_empty() {
                    return Some(b.to_string());
                }
            }
        }
    }
    None
}

fn escape_wire_preview(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes.iter().take(600) {
        match b {
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7E => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

/// Robust RFC 7578 + RFC 5987 Content-Disposition parser on raw header bytes.
/// Handles `filename*=UTF-8''...`, case-insensitive keys, and raw UTF-8 Chinese filenames!
fn extract_part_disposition_bytes(raw: &[u8]) -> (Option<String>, Option<String>) {
    let lossy = String::from_utf8_lossy(raw);
    let mut field_name: Option<String> = None;
    let mut file_name_star: Option<String> = None;
    let mut file_name_plain: Option<String> = None;

    for part in lossy.split(';') {
        let p = part.trim();
        let Some((k_raw, v_raw)) = p.split_once('=') else {
            continue;
        };
        let k = k_raw.trim().to_ascii_lowercase();
        let v = v_raw.trim();
        if k == "name" {
            let unq = unquote_header_param(v);
            field_name = Some(unq);
        } else if k == "filename*" {
            let unq = unquote_header_param(v);
            let encoded = unq
                .split_once("''")
                .map(|(_, enc)| enc)
                .unwrap_or(unq.as_str());
            let decoded = percent_decode_str(encoded).decode_utf8_lossy().into_owned();
            if !decoded.trim().is_empty() {
                file_name_star = Some(decoded);
            }
        } else if k == "filename" {
            let unq = unquote_header_param(v);
            let decoded = if unq.contains('%') {
                percent_decode_str(&unq).decode_utf8_lossy().into_owned()
            } else {
                unq
            };
            if !decoded.trim().is_empty() {
                file_name_plain = Some(decoded);
            }
        }
    }

    (field_name, file_name_star.or(file_name_plain))
}

fn unquote_header_param(v: &str) -> String {
    let t = v.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].replace(r#"\""#, "\"").replace(r"\\", "\\")
    } else {
        t.to_string()
    }
}

fn looks_like_plain_clipboard_text(bytes: &[u8], part_ct: Option<&str>) -> bool {
    if bytes.is_empty() || bytes.len() > 64 * 1024 || bytes.contains(&0) {
        return false;
    }
    if is_heif_magic(bytes)
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"%PDF-")
        || bytes.starts_with(b"PK\x03\x04")
        || (bytes.len() >= 12 && &bytes[4..8] == b"ftyp")
    {
        return false;
    }
    if let Some(ct) = part_ct {
        let lc = ct.to_ascii_lowercase();
        if lc.starts_with("image/") || lc.starts_with("video/") || lc.starts_with("audio/") || lc == "application/pdf" {
            return false;
        }
    }
    std::str::from_utf8(bytes).is_ok()
}

const MAX_SIDECAR_PREVIEW: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultipartFieldRole {
    TransferId,
    ExpectedSha256,
    ExpectedSize,
    Channel,
    Title,
    ExplicitText,
    SidecarPreview,
    IgnoredMeta,
    Payload,
}

fn classify_multipart_field(payload_only: bool, field_lc: &str, has_filename: bool) -> MultipartFieldRole {
    if payload_only {
        return MultipartFieldRole::Payload;
    }
    if matches!(field_lc, "preview" | "ocr_image") {
        return MultipartFieldRole::SidecarPreview;
    }
    if !has_filename {
        return match field_lc {
            "transfer_id" | "capture_id" => MultipartFieldRole::TransferId,
            "expected_sha256" => MultipartFieldRole::ExpectedSha256,
            "expected_size" => MultipartFieldRole::ExpectedSize,
            "channel" => MultipartFieldRole::Channel,
            "title" => MultipartFieldRole::Title,
            "text" => MultipartFieldRole::ExplicitText,
            "group_mode" | "expense_id" | "category" | "reason" | "role_hint" => {
                MultipartFieldRole::IgnoredMeta
            }
            _ => MultipartFieldRole::Payload,
        };
    }
    MultipartFieldRole::Payload
}

fn parse_expected_size_field(raw: &str) -> Result<Option<u64>, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u64>()
        .map(Some)
        .map_err(|_| json_err(StatusCode::BAD_REQUEST, "文件大小参数格式无效"))
}

fn map_ingest_err(err: IngestError) -> ApiError {
    match err {
        IngestError::IdConflict => json_err(StatusCode::CONFLICT, &err.to_string()),
        IngestError::InvalidMetadata(ref msg) => json_err(StatusCode::BAD_REQUEST, msg),
        IngestError::EmptyPayload(_)
        | IngestError::SizeMismatch { .. }
        | IngestError::Sha256Mismatch
        | IngestError::Storage(_) => json_err(StatusCode::UNPROCESSABLE_ENTITY, &err.to_string()),
    }
}

/// Validates metadata on a 0-byte multipart payload part:
/// - Returns `Ok(())` ONLY when no explicit metadata (`transfer_id`, `expected_sha256`, `expected_size`) was attached,
///   allowing unannotated 0-byte Shortcut slots to be skipped.
/// - Otherwise validates ID & SHA-256 format (`400`), checks `expected_size` against `0` (`422`),
///   checks `expected_sha256` against empty SHA-256 (`422`), and rejects the 0-byte payload (`422`).
fn check_zero_byte_payload_meta(
    req_id: Option<&str>,
    exp_sha: Option<&str>,
    exp_sz: Option<u64>,
) -> Result<(), IngestError> {
    let norm_id = crate::transfer::validate_explicit_transfer_id(req_id)?;
    let norm_sha = crate::transfer::validate_expected_sha256_hex(exp_sha)?;
    if norm_id.is_none() && norm_sha.is_none() && exp_sz.is_none() {
        return Ok(());
    }
    if let Some(sz) = exp_sz {
        if sz != 0 {
            return Err(IngestError::SizeMismatch {
                expected: sz,
                actual: 0,
            });
        }
    }
    if let Some(ref s) = norm_sha {
        const EMPTY_SHA256: &str =
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        if !crate::db::constant_time_eq(s, EMPTY_SHA256) {
            return Err(IngestError::Sha256Mismatch);
        }
    }
    Err(IngestError::EmptyPayload("上传分片为空（0 字节）".into()))
}

async fn apply_trailing_preview_sidecar(
    state: &AppState,
    sidecar: Vec<u8>,
    last_id: &str,
    last_sha: &str,
    items: &mut [TransferItem],
) {
    if let Some(updated) = state
        .engine
        .apply_sidecar_preview_for_row(last_id, last_sha, sidecar)
        .await
    {
        if let Some(slot) = items
            .iter_mut()
            .find(|i| i.id == updated.id && i.sha256 == updated.sha256)
        {
            slot.has_preview = updated.has_preview;
            slot.image_width = updated.image_width;
            slot.image_height = updated.image_height;
        }
    }
}

fn decode_strict_utf8_part<'a>(raw: &'a [u8], err_msg: &str) -> Result<&'a str, ApiError> {
    std::str::from_utf8(raw).map_err(|_| json_err(StatusCode::UNPROCESSABLE_ENTITY, err_msg))
}

enum FallbackParseError {
    Framing,
    Client(ApiError),
}

async fn handle_multer_ingest(
    state: &AppState,
    mut mp: multer::Multipart<'_>,
    direction: &str,
    device: Option<DeviceRecord>,
    default_channel: &str,
    payload_only: bool,
    committed_counter: Option<&std::sync::atomic::AtomicUsize>,
    recoverable_header_err: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let mut requested_id: Option<String> = None;
    let mut expected_sha256: Option<String> = None;
    let mut expected_size: Option<u64> = None;
    let mut channel = default_channel.to_string();
    let mut title_hint: Option<String> = None;
    let mut preview_bytes: Option<Vec<u8>> = None;
    let mut items: Vec<TransferItem> = Vec::new();
    let mut any_new = false;
    let mut saw_empty_file_part = false;
    let mut last_ingested_sha: Option<(String, String)> = None;
    let mut part_idx = 0usize;

    while let Some(field) = mp
        .next_field()
        .await
        .map_err(|e| {
            let is_header_syntax = matches!(
                e,
                multer::Error::ReadHeaderFailed(..)
                    | multer::Error::IncompleteHeaders
                    | multer::Error::IncompleteStream
                    | multer::Error::NoMultipart
                    | multer::Error::DecodeHeaderName { .. }
                    | multer::Error::DecodeHeaderValue { .. }
                    | multer::Error::DecodeContentType(..)
            );
            if is_header_syntax {
                if let Some(flag) = recoverable_header_err {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            json_err(StatusCode::BAD_REQUEST, &format!("解析表单分片失败：{e}"))
        })?
    {
        part_idx += 1;
        let raw_cd = field
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .map(|v| v.as_bytes())
            .unwrap_or(b"");
        let (parsed_name, parsed_filename) = extract_part_disposition_bytes(raw_cd);

        let field_name = field
            .name()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or(parsed_name)
            .unwrap_or_default();
        let field_lc = field_name.trim().to_ascii_lowercase();

        let file_name = field
            .file_name()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .or(parsed_filename);

        let part_ct = field.content_type().map(|m| m.to_string()).or_else(|| {
            field
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(String::from)
        });

        state.logger.log_line(&format!(
            "[MULTIPART PART #{part_idx}] name={field_name:?} filename={file_name:?} ct={part_ct:?} raw_cd=\"{}\"",
            escape_wire_preview(raw_cd)
        ));

        match classify_multipart_field(payload_only, field_lc.as_str(), file_name.is_some()) {
            MultipartFieldRole::TransferId => {
                let raw = field
                    .bytes()
                    .await
                    .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取传输 ID 失败：{e}")))?;
                let txt = std::str::from_utf8(&raw)
                    .map_err(|_| json_err(StatusCode::BAD_REQUEST, "传输 ID 不是合法的 UTF-8 编码"))?
                    .trim();
                if !txt.is_empty() {
                    requested_id = Some(txt.to_string());
                }
            }
            MultipartFieldRole::ExpectedSha256 => {
                let raw = field
                    .bytes()
                    .await
                    .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取校验值失败：{e}")))?;
                let txt = std::str::from_utf8(&raw)
                    .map_err(|_| json_err(StatusCode::BAD_REQUEST, "校验值不是合法的 UTF-8 编码"))?
                    .trim();
                if !txt.is_empty() {
                    expected_sha256 = Some(txt.to_string());
                }
            }
            MultipartFieldRole::ExpectedSize => {
                let raw = field
                    .bytes()
                    .await
                    .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取长度参数失败：{e}")))?;
                let txt = std::str::from_utf8(&raw)
                    .map_err(|_| json_err(StatusCode::BAD_REQUEST, "文件大小参数格式无效"))?;
                expected_size = parse_expected_size_field(txt)?;
            }
            MultipartFieldRole::Channel => {
                if let Ok(raw) = field.bytes().await {
                    if let Ok(txt) = std::str::from_utf8(&raw) {
                        if matches!(txt.trim(), "shortcut" | "pwa" | "desktop" | "webdav") {
                            channel = txt.trim().to_string();
                        }
                    }
                }
            }
            MultipartFieldRole::Title => {
                if let Ok(raw) = field.bytes().await {
                    title_hint = Some(String::from_utf8_lossy(&raw).into_owned());
                }
            }
            MultipartFieldRole::IgnoredMeta => {
                let _ = field.bytes().await;
            }
            MultipartFieldRole::ExplicitText => {
                let raw = field
                    .bytes()
                    .await
                    .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取文本分片失败：{e}")))?;
                let txt = decode_strict_utf8_part(&raw, "文本字段不是合法的 UTF-8 编码")?;
                let req_id = requested_id.take();
                let exp_sha = expected_sha256.take();
                let exp_sz = expected_size.take();
                let has_meta = req_id.is_some() || exp_sha.is_some() || exp_sz.is_some();
                if txt.trim().is_empty() && !has_meta {
                    saw_empty_file_part = true;
                    continue;
                }
                let (item, replayed) = state
                    .engine
                    .ingest_text_with_meta_typed(
                        txt,
                        direction,
                        title_hint.as_deref(),
                        device.clone(),
                        &channel,
                        req_id,
                        exp_sha,
                        exp_sz,
                    )
                    .await
                    .map_err(map_ingest_err)?;
                if !replayed {
                    any_new = true;
                }
                if let Some(ctr) = committed_counter {
                    ctr.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                items.push(item);
            }
            MultipartFieldRole::SidecarPreview => {
                let mut buf = Some(Vec::new());
                let mut stream = field;
                while let Some(chunk_res) = stream.next().await {
                    let Ok(chunk) = chunk_res else {
                        buf = None;
                        break;
                    };
                    if let Some(ref mut acc) = buf {
                        if acc.len() + chunk.len() <= MAX_SIDECAR_PREVIEW {
                            acc.extend_from_slice(&chunk);
                        } else {
                            // Exceeded 32 MiB cap: stop buffering immediately and drain remaining stream!
                            buf = None;
                        }
                    }
                }
                if let Some(valid) = buf.filter(|b| !b.is_empty()) {
                    preview_bytes = Some(valid);
                }
            }
            MultipartFieldRole::Payload => {
                // Universal payload handler: accepts ANY field name (`files`, `file`, `File`, `""`, etc.)!
                if file_name.is_none() {
                    let mut head_buf = Vec::new();
                    let mut stream = field;
                    let mut more_chunks: Option<Bytes> = None;
                    while let Some(chunk_res) = stream.next().await {
                        let chunk = chunk_res.map_err(|e| {
                            json_err(StatusCode::BAD_REQUEST, &format!("读取分片数据失败：{e}"))
                        })?;
                        if head_buf.len() + chunk.len() <= 65_536 {
                            head_buf.extend_from_slice(&chunk);
                        } else {
                            more_chunks = Some(chunk);
                            break;
                        }
                    }

                    if head_buf.is_empty() && more_chunks.is_none() {
                        let req_id = requested_id.take();
                        let exp_sha = expected_sha256.take();
                        let exp_sz = expected_size.take();
                        check_zero_byte_payload_meta(
                            req_id.as_deref(),
                            exp_sha.as_deref(),
                            exp_sz,
                        )
                        .map_err(map_ingest_err)?;
                        saw_empty_file_part = true;
                        state
                            .logger
                            .log_line(&format!("[MULTIPART PART #{part_idx}] empty 0-byte part skipped"));
                        continue;
                    }

                    if more_chunks.is_none() && looks_like_plain_clipboard_text(&head_buf, part_ct.as_deref()) {
                        let txt = std::str::from_utf8(&head_buf).map_err(|_| {
                            json_err(StatusCode::UNPROCESSABLE_ENTITY, "文本分片不是合法的 UTF-8 编码")
                        })?;
                        let (item, replayed) = state
                            .engine
                            .ingest_text_with_meta_typed(
                                txt,
                                direction,
                                title_hint.as_deref(),
                                device.clone(),
                                &channel,
                                requested_id.take(),
                                expected_sha256.take(),
                                expected_size.take(),
                            )
                            .await
                            .map_err(map_ingest_err)?;
                        if !replayed {
                            any_new = true;
                        }
                        if let Some(ctr) = committed_counter {
                            ctr.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        items.push(item);
                        continue;
                    }

                    // Otherwise stream `head_buf` + `more_chunks` + rest of `stream` as binary file!
                    let prefix_iter = std::iter::once(Ok::<Bytes, std::io::Error>(Bytes::from(head_buf)))
                        .chain(more_chunks.into_iter().map(Ok));
                    let combined = futures_util::stream::iter(prefix_iter).chain(
                        stream.map(|res| res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))),
                    );
                    let reader = StreamReader::new(combined);
                    let (item, replayed) = state
                        .engine
                        .ingest_stream_typed(
                            reader,
                            IngestMeta {
                                requested_id: requested_id.take(),
                                direction: direction.to_string(),
                                original_name: None,
                                content_type_hint: part_ct,
                                expected_sha256: expected_sha256.take(),
                                expected_size: expected_size.take(),
                                device: device.clone(),
                                channel: channel.clone(),
                                preview_bytes: preview_bytes.take(),
                            },
                        )
                        .await
                        .map_err(map_ingest_err)?;
                    if !replayed {
                        any_new = true;
                    }
                    if let Some(ctr) = committed_counter {
                        ctr.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    last_ingested_sha = Some((item.id.clone(), item.sha256.clone()));
                    items.push(item);
                } else {
                    let req_id_for_part = requested_id.take();
                    let exp_sha_for_part = expected_sha256.take();
                    let exp_sz_for_part = expected_size.take();
                    let had_explicit_meta = req_id_for_part.is_some()
                        || exp_sha_for_part.is_some()
                        || exp_sz_for_part.is_some();
                    let reader = StreamReader::new(
                        field.map(|res| res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))),
                    );
                    match state
                        .engine
                        .ingest_stream_typed(
                            reader,
                            IngestMeta {
                                requested_id: req_id_for_part,
                                direction: direction.to_string(),
                                original_name: file_name,
                                content_type_hint: part_ct,
                                expected_sha256: exp_sha_for_part,
                                expected_size: exp_sz_for_part,
                                device: device.clone(),
                                channel: channel.clone(),
                                preview_bytes: preview_bytes.take(),
                            },
                        )
                        .await
                    {
                        Ok((item, replayed)) => {
                            if !replayed {
                                any_new = true;
                            }
                            if let Some(ctr) = committed_counter {
                                ctr.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            }
                            last_ingested_sha = Some((item.id.clone(), item.sha256.clone()));
                            items.push(item);
                        }
                        Err(IngestError::EmptyPayload(msg)) if !had_explicit_meta => {
                            let _ = msg;
                            saw_empty_file_part = true;
                            state
                                .logger
                                .log_line(&format!("[MULTIPART PART #{part_idx}] 0-byte named file skipped"));
                        }
                        Err(e) => {
                            return Err(map_ingest_err(e));
                        }
                    }
                }
            }
        }
    }

    if requested_id.is_some() || expected_sha256.is_some() || expected_size.is_some() {
        return Err(json_err(
            StatusCode::BAD_REQUEST,
            "存在未绑定文件或文本载荷的校验元数据字段",
        ));
    }

    // Attach trailing preview sidecar if it arrived after `file`
    if let (Some(sidecar), Some((last_id, last_sha))) = (preview_bytes, last_ingested_sha) {
        apply_trailing_preview_sidecar(state, sidecar, &last_id, &last_sha, &mut items).await;
    }

    if items.is_empty() {
        if saw_empty_file_part {
            return Err(json_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "快捷指令输入为空（请从系统共享表单调用，或确认手机剪贴板中有内容）",
            ));
        }
        if part_idx == 0 {
            if let Some(flag) = recoverable_header_err {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        return Err(json_err(StatusCode::BAD_REQUEST, "未检测到上传文件或文本内容"));
    }

    if direction == "outbound" {
        trigger_bark_for_outbound(state, &items);
    }

    let summary: Vec<String> = items
        .iter()
        .map(|it| format!("{}({}:{}B)", it.name, it.kind, it.size_bytes))
        .collect();
    state.logger.log_line(&format!(
        "[MULTIPART INGESTED] count={} any_new={any_new} items=[{}]",
        items.len(),
        summary.join(", ")
    ));

    let first = items.first().cloned();
    Ok((
        if any_new { StatusCode::CREATED } else { StatusCode::OK },
        Json(serde_json::json!({
            "item": first,
            "items": items,
            "replayed": !any_new,
        })),
    ))
}

/// Tolerant raw byte-boundary multipart parser in case `multer`'s strict HTTP header parser
/// rejects raw control/non-standard bytes in part headers from mobile clients.
async fn fallback_parse_multipart(
    state: &AppState,
    raw: &[u8],
    boundary: &str,
    direction: &str,
    device: Option<DeviceRecord>,
    channel: &str,
    payload_only: bool,
) -> Result<(StatusCode, Json<serde_json::Value>), FallbackParseError> {
    let delim = format!("--{boundary}").into_bytes();
    // Scan strictly for RFC 2046 boundary lines (`pos == 0` or preceded by `\n`, and followed by `\r\n`/`\n` or `--` + optional LWSP + EOL/EOF)
    // so accidental `--boundary` byte sequences inside binary payloads can NEVER split or truncate a part!
    let mut markers: Vec<(usize, usize, bool)> = Vec::new(); // (line_start, after_line, is_closing)
    let mut i = 0;
    while i + delim.len() <= raw.len() {
        let at_line_start = i == 0 || raw[i - 1] == b'\n';
        if at_line_start && &raw[i..i + delim.len()] == delim.as_slice() {
            let line_start = if i >= 2 && raw[i - 2] == b'\r' && raw[i - 1] == b'\n' {
                i - 2
            } else if i >= 1 && raw[i - 1] == b'\n' {
                i - 1
            } else {
                0
            };
            let mut cur = i + delim.len();
            let is_closing = raw.get(cur..cur + 2) == Some(b"--");
            if is_closing {
                cur += 2;
            }
            while cur < raw.len() && (raw[cur] == b' ' || raw[cur] == b'\t') {
                cur += 1;
            }
            if cur == raw.len() && is_closing {
                markers.push((line_start, cur, true));
                break;
            } else if raw.get(cur..cur + 2) == Some(b"\r\n") {
                markers.push((line_start, cur + 2, is_closing));
                if is_closing {
                    break;
                }
                i = cur + 2;
                continue;
            } else if raw.get(cur) == Some(&b'\n') {
                markers.push((line_start, cur + 1, is_closing));
                if is_closing {
                    break;
                }
                i = cur + 1;
                continue;
            }
        }
        i += 1;
    }

    if markers.len() < 2 || !markers.last().is_some_and(|m| m.2) {
        return Err(FallbackParseError::Framing);
    }

    enum StagedFallbackPart<'a> {
        Text {
            txt: &'a str,
            title_hint: Option<String>,
            req_id: Option<String>,
            exp_sha: Option<String>,
            exp_sz: Option<u64>,
        },
        Binary {
            body: &'a [u8],
            filename: Option<String>,
            ct: Option<String>,
            req_id: Option<String>,
            exp_sha: Option<String>,
            exp_sz: Option<u64>,
            preview_bytes: Option<Vec<u8>>,
        },
    }

    let mut requested_id: Option<String> = None;
    let mut expected_sha256: Option<String> = None;
    let mut expected_size: Option<u64> = None;
    let mut channel_eff = channel.to_string();
    let mut title_hint: Option<String> = None;
    let mut preview_bytes: Option<Vec<u8>> = None;
    let mut saw_empty_file_part = false;
    let mut staged_parts: Vec<StagedFallbackPart<'_>> = Vec::new();

    for w in markers.windows(2) {
        if w[0].2 {
            break;
        }
        let part_start = w[0].1;
        let part_end = w[1].0;
        if part_start > part_end {
            return Err(FallbackParseError::Framing);
        }
        let part = &raw[part_start..part_end];
        let Some((hdr_bytes, body_bytes)) = split_headers_and_body(part) else {
            return Err(FallbackParseError::Framing);
        };

        let mut cd_line: &[u8] = b"";
        let mut ct_val: Option<String> = None;
        for line in hdr_bytes.split(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if let Some(colon) = line.iter().position(|&b| b == b':') {
                let k = String::from_utf8_lossy(&line[..colon]).trim().to_ascii_lowercase();
                let v = &line[colon + 1..];
                if k == "content-disposition" {
                    cd_line = v;
                } else if k == "content-type" {
                    ct_val = Some(String::from_utf8_lossy(v).trim().to_string());
                }
            }
        }

        let (fname_opt, filename_opt) = extract_part_disposition_bytes(cd_line);
        let fname_lc = fname_opt.unwrap_or_default().trim().to_ascii_lowercase();

        match classify_multipart_field(payload_only, fname_lc.as_str(), filename_opt.is_some()) {
            MultipartFieldRole::TransferId => {
                let txt = std::str::from_utf8(body_bytes)
                    .map_err(|_| {
                        FallbackParseError::Client(json_err(
                            StatusCode::BAD_REQUEST,
                            "传输 ID 不是合法的 UTF-8 编码",
                        ))
                    })?
                    .trim();
                if !txt.is_empty() {
                    requested_id = Some(txt.to_string());
                }
            }
            MultipartFieldRole::ExpectedSha256 => {
                let txt = std::str::from_utf8(body_bytes)
                    .map_err(|_| {
                        FallbackParseError::Client(json_err(
                            StatusCode::BAD_REQUEST,
                            "校验值不是合法的 UTF-8 编码",
                        ))
                    })?
                    .trim();
                if !txt.is_empty() {
                    expected_sha256 = Some(txt.to_string());
                }
            }
            MultipartFieldRole::ExpectedSize => {
                let txt = std::str::from_utf8(body_bytes).map_err(|_| {
                    FallbackParseError::Client(json_err(
                        StatusCode::BAD_REQUEST,
                        "文件大小参数格式无效",
                    ))
                })?;
                expected_size = parse_expected_size_field(txt).map_err(FallbackParseError::Client)?;
            }
            MultipartFieldRole::Channel => {
                if let Ok(txt) = std::str::from_utf8(body_bytes) {
                    if matches!(txt.trim(), "shortcut" | "pwa" | "desktop" | "webdav") {
                        channel_eff = txt.trim().to_string();
                    }
                }
            }
            MultipartFieldRole::Title => {
                title_hint = Some(String::from_utf8_lossy(body_bytes).into_owned());
            }
            MultipartFieldRole::IgnoredMeta => {}
            MultipartFieldRole::SidecarPreview => {
                if !body_bytes.is_empty() && body_bytes.len() <= MAX_SIDECAR_PREVIEW {
                    preview_bytes = Some(body_bytes.to_vec());
                } else {
                    preview_bytes = None;
                }
            }
            MultipartFieldRole::ExplicitText => {
                let s = decode_strict_utf8_part(body_bytes, "文本字段不是合法的 UTF-8 编码")
                    .map_err(FallbackParseError::Client)?;
                let req_id = requested_id.take();
                let exp_sha = expected_sha256.take();
                let exp_sz = expected_size.take();
                let has_meta = req_id.is_some() || exp_sha.is_some() || exp_sz.is_some();
                if s.trim().is_empty() && !has_meta {
                    saw_empty_file_part = true;
                    continue;
                }
                staged_parts.push(StagedFallbackPart::Text {
                    txt: s,
                    title_hint: title_hint.clone(),
                    req_id,
                    exp_sha,
                    exp_sz,
                });
            }
            MultipartFieldRole::Payload => {
                if body_bytes.is_empty() {
                    let req_id = requested_id.take();
                    let exp_sha = expected_sha256.take();
                    let exp_sz = expected_size.take();
                    check_zero_byte_payload_meta(
                        req_id.as_deref(),
                        exp_sha.as_deref(),
                        exp_sz,
                    )
                    .map_err(|e| FallbackParseError::Client(map_ingest_err(e)))?;
                    saw_empty_file_part = true;
                    continue;
                }

                if filename_opt.is_none() && looks_like_plain_clipboard_text(body_bytes, ct_val.as_deref()) {
                    let txt = std::str::from_utf8(body_bytes).map_err(|_| {
                        FallbackParseError::Client(json_err(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "剪贴板文本不是合法的 UTF-8 编码",
                        ))
                    })?;
                    staged_parts.push(StagedFallbackPart::Text {
                        txt,
                        title_hint: title_hint.clone(),
                        req_id: requested_id.take(),
                        exp_sha: expected_sha256.take(),
                        exp_sz: expected_size.take(),
                    });
                } else {
                    staged_parts.push(StagedFallbackPart::Binary {
                        body: body_bytes,
                        filename: filename_opt,
                        ct: ct_val,
                        req_id: requested_id.take(),
                        exp_sha: expected_sha256.take(),
                        exp_sz: expected_size.take(),
                        preview_bytes: preview_bytes.take(),
                    });
                }
            }
        }
    }

    if requested_id.is_some() || expected_sha256.is_some() || expected_size.is_some() {
        return Err(FallbackParseError::Client(json_err(
            StatusCode::BAD_REQUEST,
            "存在未绑定文件或文本载荷的校验元数据字段",
        )));
    }

    if staged_parts.is_empty() {
        if saw_empty_file_part {
            return Err(FallbackParseError::Client(json_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "快捷指令输入为空（请从系统共享表单调用，或确认手机剪贴板中有内容）",
            )));
        }
        return Err(FallbackParseError::Framing);
    }

    // Pre-validate every staged part's ID/SHA format (`400`), size, SHA-256, and non-empty text (`422`) BEFORE committing any item!
    for part in &staged_parts {
        match part {
            StagedFallbackPart::Text {
                txt,
                req_id,
                exp_sha,
                exp_sz,
                ..
            } => {
                crate::transfer::validate_explicit_transfer_id(req_id.as_deref())
                    .map_err(|e| FallbackParseError::Client(map_ingest_err(e)))?;
                let norm_sha =
                    crate::transfer::validate_expected_sha256_hex(exp_sha.as_deref())
                        .map_err(|e| FallbackParseError::Client(map_ingest_err(e)))?;
                let b = txt.as_bytes();
                if let Some(sz) = exp_sz {
                    if b.len() as u64 != *sz {
                        return Err(FallbackParseError::Client(map_ingest_err(
                            IngestError::SizeMismatch {
                                expected: *sz,
                                actual: b.len() as u64,
                            },
                        )));
                    }
                }
                if let Some(ref norm) = norm_sha {
                    let actual = crate::db::sha256_hex(b);
                    if !crate::db::constant_time_eq(&actual, norm) {
                        return Err(FallbackParseError::Client(map_ingest_err(
                            IngestError::Sha256Mismatch,
                        )));
                    }
                }
                if txt.trim().is_empty() {
                    return Err(FallbackParseError::Client(json_err(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "文本内容不能为空",
                    )));
                }
            }
            StagedFallbackPart::Binary {
                body,
                req_id,
                exp_sha,
                exp_sz,
                ..
            } => {
                crate::transfer::validate_explicit_transfer_id(req_id.as_deref())
                    .map_err(|e| FallbackParseError::Client(map_ingest_err(e)))?;
                let norm_sha =
                    crate::transfer::validate_expected_sha256_hex(exp_sha.as_deref())
                        .map_err(|e| FallbackParseError::Client(map_ingest_err(e)))?;
                if let Some(sz) = exp_sz {
                    if body.len() as u64 != *sz {
                        return Err(FallbackParseError::Client(map_ingest_err(
                            IngestError::SizeMismatch {
                                expected: *sz,
                                actual: body.len() as u64,
                            },
                        )));
                    }
                }
                if let Some(ref norm) = norm_sha {
                    let actual = crate::db::sha256_hex(body);
                    if !crate::db::constant_time_eq(&actual, norm) {
                        return Err(FallbackParseError::Client(map_ingest_err(
                            IngestError::Sha256Mismatch,
                        )));
                    }
                }
            }
        }
    }

    let mut items = Vec::with_capacity(staged_parts.len());
    let mut any_new = false;
    let mut last_ingested_sha: Option<(String, String)> = None;
    for part in staged_parts {
        match part {
            StagedFallbackPart::Text {
                txt,
                title_hint: part_title,
                req_id,
                exp_sha,
                exp_sz,
            } => {
                let (item, replayed) = state
                    .engine
                    .ingest_text_with_meta_typed(
                        txt,
                        direction,
                        part_title.as_deref(),
                        device.clone(),
                        &channel_eff,
                        req_id,
                        exp_sha,
                        exp_sz,
                    )
                    .await
                    .map_err(|e| FallbackParseError::Client(map_ingest_err(e)))?;
                if !replayed {
                    any_new = true;
                }
                items.push(item);
            }
            StagedFallbackPart::Binary {
                body,
                filename,
                ct,
                req_id,
                exp_sha,
                exp_sz,
                preview_bytes: part_pv,
            } => {
                let (item, replayed) = state
                    .engine
                    .ingest_stream_typed(
                        std::io::Cursor::new(body.to_vec()),
                        IngestMeta {
                            requested_id: req_id,
                            direction: direction.to_string(),
                            original_name: filename,
                            content_type_hint: ct,
                            expected_sha256: exp_sha,
                            expected_size: exp_sz,
                            device: device.clone(),
                            channel: channel_eff.clone(),
                            preview_bytes: part_pv,
                        },
                    )
                    .await
                    .map_err(|e| FallbackParseError::Client(map_ingest_err(e)))?;
                if !replayed {
                    any_new = true;
                }
                last_ingested_sha = Some((item.id.clone(), item.sha256.clone()));
                items.push(item);
            }
        }
    }

    if let (Some(sidecar), Some((last_id, last_sha))) = (preview_bytes, last_ingested_sha) {
        apply_trailing_preview_sidecar(state, sidecar, &last_id, &last_sha, &mut items).await;
    }

    if direction == "outbound" {
        trigger_bark_for_outbound(state, &items);
    }

    let summary: Vec<String> = items
        .iter()
        .map(|it| format!("{}({}:{}B)", it.name, it.kind, it.size_bytes))
        .collect();
    state.logger.log_line(&format!(
        "[MULTIPART INGESTED] count={} any_new={any_new} items=[{}]",
        items.len(),
        summary.join(", ")
    ));

    let first = items.first().cloned();
    Ok((
        if any_new { StatusCode::CREATED } else { StatusCode::OK },
        Json(serde_json::json!({
            "item": first,
            "items": items,
            "replayed": !any_new,
        })),
    ))
}

fn split_headers_and_body(part: &[u8]) -> Option<(&[u8], &[u8])> {
    if part.starts_with(b"\r\n") {
        return Some((&part[..0], &part[2..]));
    }
    if part.starts_with(b"\n") {
        return Some((&part[..0], &part[1..]));
    }
    let mut i = 0usize;
    while i < part.len() {
        let rel_nl = part[i..].iter().position(|&b| b == b'\n')?;
        let nl_pos = i + rel_nl;
        let hdr_end = if nl_pos > i && part[nl_pos - 1] == b'\r' {
            nl_pos - 1
        } else {
            nl_pos
        };
        let next_line = nl_pos + 1;
        if part[next_line..].starts_with(b"\r\n") {
            return Some((&part[..hdr_end], &part[next_line + 2..]));
        }
        if part[next_line..].starts_with(b"\n") {
            return Some((&part[..hdr_end], &part[next_line + 1..]));
        }
        i = next_line;
    }
    None
}

fn trigger_bark_for_outbound(state: &AppState, items: &[TransferItem]) {
    let Ok(settings) = state.db.get_settings() else {
        return;
    };
    if settings.bark_url.trim().is_empty() {
        return;
    };
    let (_, port) = state.controller.current_binding();
    let lan_ips = crate::mdns::detect_lan_ipv4s();
    let base = preferred_base_url(state, port, &lan_ips, &settings);
    let drop_url = format!("{base}/drop");
    if let Some(first) = items.first() {
        let is_en = settings.language == "en";
        notify_bark_async(settings.bark_url, first.clone(), drop_url, is_en);
    }
}

async fn api_quick_pull(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let auth = authenticate_or_local_with_query(&state, Some(peer), &headers, q.get("token").map(String::as_str));
    pull_shortcut(state, method, headers, q, auth).await
}

async fn api_shortcut_pull(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let auth = state.db.authenticate_token(&token).map(Some).map_err(|e| json_err(StatusCode::UNAUTHORIZED, &e));
    pull_shortcut(state, method, headers, q, auth).await
}

async fn pull_shortcut(
    state: AppState,
    method: Method,
    headers: HeaderMap,
    q: HashMap<String, String>,
    auth: Result<Option<DeviceRecord>, ApiError>,
) -> Response {
    // Return 0-byte body on 401 so iOS Shortcuts `If File Size > 0 -> Save File` never saves error JSON!
    if let Err((status, err)) = auth {
        state.logger.log_line(&format!(
            "[QUICK-PULL AUTH FAIL] status={} err={}",
            status.as_u16(),
            err.0
        ));
        return (
            status,
            [
                (header::CONTENT_LENGTH, "0"),
                ("X-AirBridge-Error".parse().unwrap(), "unauthorized"),
            ],
            Body::empty(),
        )
            .into_response();
    }

    let head_only = method == Method::HEAD;
    let latest_fallback = q.get("latest").map(|v| v == "1" || v == "true").unwrap_or(false);
    let auto_ack = !head_only && q.get("ack").map(|v| v != "0" && v != "false").unwrap_or(true);

    let item_res = state.db.next_unacknowledged_outbound_row_only(latest_fallback);
    let Some(item) = item_res.ok().flatten() else {
        state
            .logger
            .log_line(&format!("[QUICK-PULL 204] no unacknowledged outbound items"));
        return StatusCode::NO_CONTENT.into_response();
    };

    let mut resp = match stream_file_response_checked(
        Path::new(&item.stored_path),
        &item.name,
        &item.mime_type,
        &headers,
        true,
        head_only,
        Some(item.size_bytes.max(0) as u64),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            state
                .logger
                .log_line(&format!("[QUICK-PULL FILE ERR] id={} err={e}", item.id));
            return (StatusCode::NOT_FOUND, [(header::CONTENT_LENGTH, "0")], Body::empty())
                .into_response();
        }
    };

    if auto_ack && item.acknowledged_at.is_none() {
        let _ = state.db.acknowledge_outbound_snapshot_emitting(
            &item.id,
            &item.sha256,
            &item.created_at,
            Some(&state.events),
        );
    }

    state.logger.log_line(&format!(
        "[QUICK-PULL 200] serving id={} name={:?} size={}",
        item.id, item.name, item.size_bytes
    ));

    let h = resp.headers_mut();
    if let Ok(v) = item.id.parse() {
        h.insert("X-AirBridge-Id", v);
    }
    if let Ok(v) = item.kind.parse() {
        h.insert("X-AirBridge-Kind", v);
    }
    let encoded_name = utf8_percent_encode(&item.name, FILENAME_ENCODE_SET).to_string();
    if let Ok(v) = encoded_name.parse() {
        h.insert("X-AirBridge-Name", v);
    }
    resp
}

async fn api_list_transfers(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let direction = q.get("direction").map(String::as_str);
    let kind = q.get("kind").map(String::as_str);
    let search = q.get("q").map(String::as_str);
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(200);
    let offset = q
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let cursor = match (
        q.get("after_pinned"),
        q.get("after_created"),
        q.get("after_id"),
    ) {
        (Some(p), Some(c), Some(id)) if !c.is_empty() && !id.is_empty() => {
            Some((p == "1" || p == "true", c.as_str(), id.as_str()))
        }
        _ => None,
    };
    let archived = match q.get("archived").map(String::as_str) {
        None | Some("0" | "false") => Some(false),
        Some("1" | "true") => Some(true),
        Some("all") => None,
        _ => return Err(json_err(StatusCode::BAD_REQUEST, "archived 应为 0、1、false、true 或 all")),
    };
    let hydrate_text = q
        .get("summary")
        .map(|v| v != "1" && v != "true")
        .unwrap_or(true);
    let list = state
        .db
        .list_transfers_cursor_opts(direction, kind, search, limit, offset, archived, cursor, hydrate_text)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let mut json_buf = Vec::with_capacity(list.len().saturating_mul(384).max(128));
    serde_json::to_writer(&mut json_buf, &list)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    Ok((
        [(header::CONTENT_TYPE, "application/json")],
        json_buf,
    )
        .into_response())
}

async fn api_get_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<TransferItem>, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let item = state
        .db
        .get_transfer(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件记录不存在"))?;
    Ok(Json(item))
}

#[derive(Deserialize)]
struct SendTextReq {
    text: String,
    direction: Option<String>,
    title: Option<String>,
    channel: Option<String>,
}

async fn api_send_text(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<SendTextReq>,
) -> Result<(StatusCode, Json<TransferItem>), (StatusCode, Json<serde_json::Value>)> {
    let device = authenticate_or_local(&state, Some(peer), &headers)?;
    let is_local = device.is_none() && require_local_admin(&state, Some(peer), &headers).is_ok();
    let direction = match req.direction.as_deref() {
        Some("outbound") if is_local => "outbound",
        Some("inbound") => "inbound",
        _ => {
            if is_local {
                "outbound"
            } else {
                "inbound"
            }
        }
    };
    let channel = req
        .channel
        .as_deref()
        .unwrap_or(if is_local { "desktop" } else { "pwa" });

    let (item, replayed) = state
        .engine
        .ingest_text(&req.text, direction, req.title.as_deref(), device, channel)
        .await
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?;

    if direction == "outbound" && !replayed {
        trigger_bark_for_outbound(&state, std::slice::from_ref(&item));
    }

    Ok((
        if replayed { StatusCode::OK } else { StatusCode::CREATED },
        Json(item),
    ))
}

async fn api_upload_files(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    mp: Multipart,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let device = authenticate_or_local(&state, Some(peer), &headers)?;
    let is_local = device.is_none() && require_local_admin(&state, Some(peer), &headers).is_ok();
    let direction = match q.get("direction").map(String::as_str) {
        Some("outbound") if is_local => "outbound",
        Some("inbound") => "inbound",
        _ => {
            if is_local {
                "outbound"
            } else {
                "inbound"
            }
        }
    };
    let channel = if is_local { "desktop" } else { "pwa" };
    handle_axum_multipart(&state, mp, direction, device, channel).await
}

async fn handle_axum_multipart(
    state: &AppState,
    mut mp: Multipart,
    direction: &str,
    device: Option<DeviceRecord>,
    channel: &str,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let mut items = Vec::new();
    let mut any_new = false;
    while let Some(field) = mp
        .next_field()
        .await
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取上传分片失败：{e}")))?
    {
        let fname = field.name().unwrap_or("").to_string();
        if fname == "channel" {
            let _ = field.text().await;
            continue;
        }
        let file_name = field.file_name().map(String::from);
        let part_ct = field.content_type().map(String::from);
        let reader = StreamReader::new(
            field.map(|res| res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))),
        );
        let (item, replayed) = state
            .engine
            .ingest_stream(
                reader,
                IngestMeta {
                    requested_id: None,
                    direction: direction.to_string(),
                    original_name: file_name,
                    content_type_hint: part_ct,
                    expected_sha256: None,
                    expected_size: None,
                    device: device.clone(),
                    channel: channel.to_string(),
                    preview_bytes: None,
                },
            )
            .await
            .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
        if !replayed {
            any_new = true;
        }
        items.push(item);
    }

    if items.is_empty() {
        return Err(json_err(StatusCode::BAD_REQUEST, "未选择任何上传文件"));
    }
    if direction == "outbound" {
        trigger_bark_for_outbound(state, &items);
    }
    let first = items.first().cloned();
    Ok((
        if any_new { StatusCode::CREATED } else { StatusCode::OK },
        Json(serde_json::json!({ "item": first, "items": items, "replayed": !any_new })),
    ))
}

#[derive(Deserialize)]
struct UpdateTransferReq {
    archived: Option<bool>,
    pinned: Option<bool>,
    name: Option<String>,
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default)]
    expected_created_at: Option<String>,
}

fn parse_optional_snapshot_pair<'a>(
    sha: Option<&'a str>,
    created: Option<&'a str>,
    err_msg: &str,
) -> Result<Option<(&'a str, &'a str)>, (StatusCode, Json<serde_json::Value>)> {
    match (sha, created) {
        (None, None) => Ok(None),
        (Some(raw_s), Some(raw_c)) => {
            let s = raw_s.trim();
            let c = raw_c.trim();
            if s.is_empty() || c.is_empty() {
                Err(json_err(StatusCode::BAD_REQUEST, err_msg))
            } else {
                Ok(Some((s, c)))
            }
        }
        _ => Err(json_err(StatusCode::BAD_REQUEST, err_msg)),
    }
}

async fn api_update_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateTransferReq>,
) -> Result<Json<TransferItem>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let expected_snapshot = parse_optional_snapshot_pair(
        req.expected_sha256.as_deref(),
        req.expected_created_at.as_deref(),
        "快照更新必须同时携带 expected_sha256 与 expected_created_at",
    )?;
    match state
        .engine
        .update_transfer_meta_snapshot(
            &id,
            req.pinned,
            None,
            req.name.as_deref(),
            req.archived,
            expected_snapshot,
        )
        .await
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?
    {
        crate::db::UpdateMetaOutcome::Updated(updated) => Ok(Json(updated)),
        crate::db::UpdateMetaOutcome::NotFound => {
            Err(json_err(StatusCode::NOT_FOUND, "文件记录不存在"))
        }
        crate::db::UpdateMetaOutcome::SnapshotConflict => Err(json_err(
            StatusCode::CONFLICT,
            "记录内容已变更，未修改新记录",
        )),
    }
}

#[derive(Deserialize)]
struct RotateReq {
    delta: i32,
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default)]
    expected_created_at: Option<String>,
}

async fn api_rotate_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RotateReq>,
) -> Result<Json<TransferItem>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let expected_snapshot = parse_optional_snapshot_pair(
        req.expected_sha256.as_deref(),
        req.expected_created_at.as_deref(),
        "快照旋转必须同时携带 expected_sha256 与 expected_created_at",
    )?;
    match state
        .db
        .rotate_transfer_delta_snapshot_emitting(&id, req.delta, expected_snapshot, Some(&state.events))
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?
    {
        crate::db::UpdateMetaOutcome::Updated(updated) => Ok(Json(updated)),
        crate::db::UpdateMetaOutcome::NotFound => {
            Err(json_err(StatusCode::NOT_FOUND, "文件记录不存在"))
        }
        crate::db::UpdateMetaOutcome::SnapshotConflict => Err(json_err(
            StatusCode::CONFLICT,
            "记录内容已变更，未修改新记录",
        )),
    }
}

#[doc(hidden)]
pub fn acknowledge_outbound_snapshot_idempotent_with_hooks<F1, F2>(
    db: &Database,
    events: &tokio::sync::broadcast::Sender<RealtimeEvent>,
    id: &str,
    exp_sha: &str,
    exp_created: &str,
    on_before_first_read: F1,
    on_before_retry: F2,
) -> Result<TransferItem, (StatusCode, Json<serde_json::Value>)>
where
    F1: FnOnce(),
    F2: FnOnce(),
{
    if let Some(updated) = db
        .acknowledge_outbound_snapshot_emitting(id, exp_sha, exp_created, Some(events))
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
    {
        return Ok(updated);
    }
    on_before_first_read();
    let current = db
        .get_transfer_row_only(id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件记录不存在"))?;
    if crate::db::constant_time_eq(&current.sha256, exp_sha)
        && current.created_at == exp_created
        && current.direction == "outbound"
        && current.archived_at.is_none()
    {
        if current.acknowledged_at.is_some() {
            return Ok(current);
        }
        on_before_retry();
        // Handle micro-race where record was unarchived right after the first conditional UPDATE:
        if let Some(updated) = db
            .acknowledge_outbound_snapshot_emitting(id, exp_sha, exp_created, Some(events))
            .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        {
            return Ok(updated);
        }
        // If another concurrent request acknowledged the exact same active snapshot in the micro-window
        // between `current` read and the retry UPDATE, return 200 idempotently without duplicate broadcast!
        if let Some(reread) = db
            .get_transfer_row_only(id)
            .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        {
            if crate::db::constant_time_eq(&reread.sha256, exp_sha)
                && reread.created_at == exp_created
                && reread.direction == "outbound"
                && reread.archived_at.is_none()
                && reread.acknowledged_at.is_some()
            {
                return Ok(reread);
            }
        }
    }
    Err(json_err(
        StatusCode::CONFLICT,
        "记录内容或状态已变更，未确认新记录",
    ))
}

async fn api_ack_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Json<TransferItem>, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    if let Some((exp_sha, exp_created)) = parse_optional_snapshot_pair(
        q.get("sha256").map(String::as_str),
        q.get("created_at").map(String::as_str),
        "快照确认必须同时携带 sha256 与 created_at",
    )? {
        let item = acknowledge_outbound_snapshot_idempotent_with_hooks(
            &state.db,
            &state.events,
            &id,
            exp_sha,
            exp_created,
            || {},
            || {},
        )?;
        return Ok(Json(item));
    }

    let updated = state
        .db
        .acknowledge_transfer_emitting(&id, Some(&state.events))
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件记录不存在"))?;
    Ok(Json(updated))
}

async fn api_delete_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let expected_snapshot = parse_optional_snapshot_pair(
        q.get("sha256").map(String::as_str),
        q.get("created_at").map(String::as_str),
        "快照删除必须同时携带 sha256 与 created_at",
    )?;
    let recycle_inbound = match q.get("recycle_inbound").map(String::as_str) {
        None | Some("false" | "0") => false,
        Some("true" | "1") => true,
        _ => return Err(json_err(StatusCode::BAD_REQUEST, "recycle_inbound 应为 true 或 false")),
    };
    if recycle_inbound && (expected_snapshot.is_none() || id.trim().is_empty()) {
        return Err(json_err(StatusCode::BAD_REQUEST, "回收本地来件必须携带完整记录快照"));
    }
    let Some(local) = state
        .engine
        .delete_with_local_result(&id, expected_snapshot, recycle_inbound)
        .await
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
    else {
        if expected_snapshot.is_some()
            && state
                .db
                .get_transfer_row_only(&id)
                .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
                .is_some()
        {
            return Err(json_err(
                StatusCode::CONFLICT,
                "记录内容已变更，未删除新记录",
            ));
        }
        return Err(json_err(StatusCode::NOT_FOUND, "记录不存在"));
    };
    Ok(Json(serde_json::json!({ "ok": true, "local": local })))
}

#[derive(Deserialize)]
struct BatchRequest {
    action: BatchAction,
    #[serde(default)]
    recycle_inbound: bool,
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    items: Vec<crate::models::TransferSnapshotRef>,
}

async fn api_batch_transfers(
    State(state): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap, payload: Result<Json<BatchRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_local_admin(&state, Some(peer), &headers)?;
    let Json(req) = payload.map_err(|_| json_err(StatusCode::BAD_REQUEST, "批量操作参数或快照不完整"))?;
    if req.recycle_inbound && (req.action != BatchAction::Delete || req.items.is_empty() || !req.ids.is_empty()) {
        return Err(json_err(StatusCode::BAD_REQUEST, "回收本地来件仅支持完整快照删除"));
    }
    if req.action != BatchAction::ArchiveCompleted && req.ids.is_empty() && req.items.is_empty() {
        return Err(json_err(StatusCode::BAD_REQUEST, "请选择至少一条记录"));
    }
    let (changed, local) = if !req.items.is_empty() {
        let mut clean_items = Vec::with_capacity(req.items.len());
        for s in req.items {
            let id = s.id.trim().to_string();
            let sha256 = s.sha256.trim().to_string();
            let created_at = s.created_at.trim().to_string();
            if id.is_empty() || sha256.is_empty() || created_at.is_empty() {
                return Err(json_err(
                    StatusCode::BAD_REQUEST,
                    "批量快照项必须同时包含 id、sha256 与 created_at",
                ));
            }
            clean_items.push(crate::models::TransferSnapshotRef {
                id,
                sha256,
                created_at,
            });
        }
        state
            .engine
            .batch_transfer_snapshots_emitting(req.action, &clean_items, req.recycle_inbound)
            .await
            .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
    } else {
        let changed = state
            .engine
            .batch_transfers_emitting(req.action, &req.ids)
            .await
            .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
        (changed, Default::default())
    };
    let mut result = serde_json::json!({ "changed": changed });
    if req.action == BatchAction::Delete {
        result["local"] = serde_json::json!(local);
    }
    Ok(Json(result))
}

async fn api_transfer_raw(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    method: Method,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let device = authenticate_or_local_with_query(&state, Some(peer), &headers, q.get("token").map(String::as_str))?;
    let expected_snapshot = parse_optional_snapshot_pair(
        q.get("sha256").map(String::as_str),
        q.get("created_at").map(String::as_str),
        "快照读取必须同时携带 sha256 与 created_at",
    )?;
    let item = state
        .db
        .get_transfer_row_only(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;

    if let Some((exp_sha, exp_created)) = expected_snapshot {
        if !crate::db::constant_time_eq(&item.sha256, exp_sha) || item.created_at != exp_created {
            return Err(json_err(
                StatusCode::CONFLICT,
                "记录内容已变更，请刷新后重试",
            ));
        }
    }

    let attachment = q.get("download").map(|v| v == "1").unwrap_or(false);
    let head_only = method == Method::HEAD;
    let mut resp = stream_file_response_checked(
        Path::new(&item.stored_path),
        &item.name,
        &item.mime_type,
        &headers,
        attachment,
        head_only,
        Some(item.size_bytes.max(0) as u64),
    )
    .await
    .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?;

    if let Ok(v) = header::HeaderValue::from_str(&item.sha256) {
        resp.headers_mut().insert("x-airbridge-sha256", v);
    }
    if let Ok(v) = header::HeaderValue::from_str(&item.created_at) {
        resp.headers_mut().insert("x-airbridge-created-at", v);
    }

    if !head_only && device.is_some() && item.direction == "outbound" && attachment && item.acknowledged_at.is_none() {
        let _ = state.db.acknowledge_outbound_snapshot_emitting(
            &item.id,
            &item.sha256,
            &item.created_at,
            Some(&state.events),
        );
    }

    Ok(resp)
}

async fn api_transfer_preview(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    method: Method,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let expected_snapshot = parse_optional_snapshot_pair(
        q.get("sha256").map(String::as_str),
        q.get("created_at").map(String::as_str),
        "快照预览必须同时携带 sha256 与 created_at",
    )?;
    let item = state
        .db
        .get_transfer_row_only(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;
    if let Some((exp_sha, exp_created)) = expected_snapshot {
        if !crate::db::constant_time_eq(&item.sha256, exp_sha) || item.created_at != exp_created {
            return Err(json_err(
                StatusCode::CONFLICT,
                "记录内容已变更，请刷新后重试",
            ));
        }
    }

    let is_thumb = q.get("size").map(String::as_str) == Some("thumb");
    let head_only = method == Method::HEAD;
    let expected_orig_orig = item.size_bytes.max(0) as u64;
    let expected_orig_len = Some(expected_orig_orig);
    let thumb_png = state.engine.thumb_path_for(&item.sha256);
    let preview_png = state.engine.preview_path_for(&item.sha256);
    let stored_path = PathBuf::from(&item.stored_path);

    if let Some(inm_raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let inm_owned = inm_raw.to_string();
        let sha_c = item.sha256.clone();
        let thumb_c = thumb_png.clone();
        let preview_c = preview_png.clone();
        let stored_c = stored_path.clone();
        let matched = tokio::task::spawn_blocking(move || -> Option<(String, bool)> {
            let file_nonempty = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0);
            let (etag, immutable) = if is_thumb && file_nonempty(&thumb_c) {
                (format!("\"{sha_c}-sm\""), true)
            } else if file_nonempty(&preview_c) {
                (format!("\"{sha_c}-pv\""), true)
            } else if std::fs::metadata(&stored_c)
                .is_ok_and(|m| m.is_file() && m.len() == expected_orig_orig && m.len() > 0)
            {
                (format!("\"{sha_c}-raw\""), false)
            } else {
                return None;
            };
            let hit = inm_owned == "*"
                || inm_owned
                    .split(',')
                    .map(|t| t.trim().strip_prefix("W/").unwrap_or(t.trim()))
                    .any(|t| t == etag);
            hit.then_some((etag, immutable))
        })
        .await
        .ok()
        .flatten();

        if let Some((candidate_etag, candidate_immutable)) = matched {
            let mut not_mod = StatusCode::NOT_MODIFIED.into_response();
            let h = not_mod.headers_mut();
            h.insert(header::ETAG, candidate_etag.parse().unwrap());
            h.insert(
                header::CACHE_CONTROL,
                (if candidate_immutable {
                    "private, max-age=86400, immutable"
                } else {
                    "private, no-cache"
                })
                .parse()
                .unwrap(),
            );
            return Ok(not_mod);
        }
    }

    let (mut resp, served_etag, served_immutable) = if is_thumb {
        if let Ok(r) = stream_file_response_checked(&thumb_png, "thumb.png", "image/png", &headers, false, head_only, None).await {
            (r, format!("\"{}-sm\"", item.sha256), true)
        } else if let Ok(r) = stream_file_response_checked(&preview_png, "preview.png", "image/png", &headers, false, head_only, None).await {
            (r, format!("\"{}-pv\"", item.sha256), true)
        } else {
            let r = stream_file_response_checked(
                &stored_path,
                &item.name,
                &item.mime_type,
                &headers,
                false,
                head_only,
                expected_orig_len,
            )
            .await
            .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?;
            (r, format!("\"{}-raw\"", item.sha256), false)
        }
    } else if let Ok(r) = stream_file_response_checked(&preview_png, "preview.png", "image/png", &headers, false, head_only, None).await {
        (r, format!("\"{}-pv\"", item.sha256), true)
    } else {
        let r = stream_file_response_checked(
            &stored_path,
            &item.name,
            &item.mime_type,
            &headers,
            false,
            head_only,
            expected_orig_len,
        )
        .await
        .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?;
        (r, format!("\"{}-raw\"", item.sha256), false)
    };

    let h = resp.headers_mut();
    if let Ok(ev) = served_etag.parse() {
        h.insert(header::ETAG, ev);
    }
    h.insert(
        header::CACHE_CONTROL,
        (if served_immutable {
            "private, max-age=86400, immutable"
        } else {
            "private, no-cache"
        })
        .parse()
        .unwrap(),
    );
    Ok(resp)
}

const PDF_MEM_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;

#[derive(Default)]
struct PdfPageMemCache {
    entries: std::collections::VecDeque<(String, axum::body::Bytes)>,
    total_bytes: usize,
}

impl PdfPageMemCache {
    fn get(&mut self, key: &str) -> Option<axum::body::Bytes> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == key) {
            let pair = self.entries.remove(pos)?;
            let val = pair.1.clone();
            self.entries.push_back(pair);
            Some(val)
        } else {
            None
        }
    }

    fn insert(&mut self, key: String, val: axum::body::Bytes) {
        if val.len() > PDF_MEM_CACHE_MAX_BYTES / 2 {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            if let Some((_, old)) = self.entries.remove(pos) {
                self.total_bytes = self.total_bytes.saturating_sub(old.len());
            }
        }
        while self.total_bytes + val.len() > PDF_MEM_CACHE_MAX_BYTES {
            if let Some((_, evicted)) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
            } else {
                break;
            }
        }
        self.total_bytes += val.len();
        self.entries.push_back((key, val));
    }
}

fn pdf_mem_cache() -> &'static Mutex<PdfPageMemCache> {
    static CACHE: std::sync::OnceLock<Mutex<PdfPageMemCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(PdfPageMemCache::default()))
}

fn pdf_render_semaphore() -> &'static Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2)))
}

fn pdf_meta_cache() -> &'static Mutex<std::collections::VecDeque<(String, Bytes)>> {
    static META: std::sync::OnceLock<Mutex<std::collections::VecDeque<(String, Bytes)>>> =
        std::sync::OnceLock::new();
    META.get_or_init(|| Mutex::new(std::collections::VecDeque::new()))
}

type PdfRenderWatchRx = tokio::sync::watch::Receiver<Option<Result<Bytes, String>>>;

#[derive(Clone)]
struct PdfInflightEntry {
    rx: PdfRenderWatchRx,
    waiters: Arc<std::sync::atomic::AtomicUsize>,
}

fn pdf_inflight_renders() -> &'static Mutex<HashMap<String, PdfInflightEntry>> {
    static INFLIGHT: std::sync::OnceLock<Mutex<HashMap<String, PdfInflightEntry>>> =
        std::sync::OnceLock::new();
    INFLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn api_transfer_pdf_info(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let expected_snapshot = parse_optional_snapshot_pair(
        q.get("sha256").map(String::as_str),
        q.get("created_at").map(String::as_str),
        "PDF 快照查询必须同时携带 sha256 与 created_at",
    )?;
    let item = state
        .db
        .get_transfer_row_only(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;
    if let Some((exp_sha, exp_created)) = expected_snapshot {
        if !crate::db::constant_time_eq(&item.sha256, exp_sha) || item.created_at != exp_created {
            return Err(json_err(
                StatusCode::CONFLICT,
                "记录内容已变更，请刷新后重试",
            ));
        }
    }
    if item.kind != "pdf" {
        return Err(json_err(StatusCode::BAD_REQUEST, "该记录不是 PDF 文档"));
    }

    if let Ok(mut guard) = pdf_meta_cache().lock() {
        if let Some(pos) = guard.iter().position(|(k, _)| k == &item.sha256) {
            if let Some(pair) = guard.remove(pos) {
                let hit_json = pair.1.clone();
                guard.push_back(pair);
                return Ok((
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (header::CACHE_CONTROL, "private, no-store"),
                    ],
                    hit_json,
                )
                    .into_response());
            }
        }
    }

    let stored = PathBuf::from(&item.stored_path);
    let meta = tokio::task::spawn_blocking(move || crate::win_shell::inspect_pdf_document(&stored))
        .await
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?
        .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;

    let body_bytes = Bytes::from(
        serde_json::to_vec(&meta)
            .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?,
    );
    if body_bytes.len() <= 512 * 1024 {
        if let Ok(mut guard) = pdf_meta_cache().lock() {
            if !guard.iter().any(|(k, _)| k == &item.sha256) {
                if guard.len() >= 64 {
                    guard.pop_front();
                }
                guard.push_back((item.sha256, body_bytes.clone()));
            }
        }
    }

    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        body_bytes,
    )
        .into_response())
}

async fn api_transfer_pdf_page(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath((id, page_idx)): AxumPath<(String, u32)>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local_with_query(
        &state,
        Some(peer),
        &headers,
        q.get("token").map(String::as_str),
    )?;
    let expected_snapshot = parse_optional_snapshot_pair(
        q.get("sha256").map(String::as_str),
        q.get("created_at").map(String::as_str),
        "PDF 页面快照渲染必须同时携带 sha256 与 created_at",
    )?;
    let item = state
        .db
        .get_transfer_row_only(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;
    if let Some((exp_sha, exp_created)) = expected_snapshot {
        if !crate::db::constant_time_eq(&item.sha256, exp_sha) || item.created_at != exp_created {
            return Err(json_err(
                StatusCode::CONFLICT,
                "记录内容已变更，请刷新后重试",
            ));
        }
    }
    if item.kind != "pdf" {
        return Err(json_err(StatusCode::BAD_REQUEST, "该记录不是 PDF 文档"));
    }

    let cache_key = format!("{}:v2:p{}", item.sha256, page_idx);
    if let Ok(mut guard) = pdf_mem_cache().lock() {
        if let Some(hit) = guard.get(&cache_key) {
            return Ok((
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "image/png"),
                    (header::CACHE_CONTROL, "private, no-store"),
                ],
                hit,
            )
                .into_response());
        }
    }

    // Cancellation-safe singleflight with live-waiter pruning:
    // - Detached worker holds `OwnedSemaphorePermit` + inflight registration until WinRT finishes.
    // - If all HTTP clients canceled BEFORE `acquire_owned()` grants a permit, the queued worker exits immediately
    //   without wasting WinRT CPU on abandoned offscreen pages!
    struct PdfWaiterGuard(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for PdfWaiterGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
    }

    let (mut rx, _waiter_guard) = {
        let mut inflight = pdf_inflight_renders().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = inflight.get(&cache_key) {
            existing.waiters.fetch_add(1, std::sync::atomic::Ordering::Acquire);
            (existing.rx.clone(), PdfWaiterGuard(existing.waiters.clone()))
        } else {
            let (tx, rx) = tokio::sync::watch::channel::<Option<Result<Bytes, String>>>(None);
            let waiters = Arc::new(std::sync::atomic::AtomicUsize::new(1));
            inflight.insert(
                cache_key.clone(),
                PdfInflightEntry {
                    rx: rx.clone(),
                    waiters: waiters.clone(),
                },
            );
            let worker_key = cache_key.clone();
            let worker_waiters = waiters.clone();
            let stored = PathBuf::from(&item.stored_path);
            tokio::spawn(async move {
                struct InflightCleanup {
                    key: String,
                    waiters: Arc<std::sync::atomic::AtomicUsize>,
                    armed: bool,
                }
                impl Drop for InflightCleanup {
                    fn drop(&mut self) {
                        if !self.armed {
                            return;
                        }
                        if let Ok(mut map) = pdf_inflight_renders().lock() {
                            if map
                                .get(&self.key)
                                .is_some_and(|entry| Arc::ptr_eq(&entry.waiters, &self.waiters))
                            {
                                map.remove(&self.key);
                            }
                        }
                    }
                }
                let mut cleanup = InflightCleanup {
                    key: worker_key.clone(),
                    waiters: worker_waiters.clone(),
                    armed: true,
                };

                let Ok(_permit) = pdf_render_semaphore().clone().acquire_owned().await else {
                    let _ = tx.send(Some(Err("渲染队列不可用".into())));
                    return;
                };

                // Remove ONLY our own generation's entry if 0 waiters remain BEFORE rendering
                if worker_waiters.load(std::sync::atomic::Ordering::Acquire) == 0 {
                    let abort_no_waiters = {
                        let mut map = pdf_inflight_renders().lock().unwrap_or_else(|e| e.into_inner());
                        if worker_waiters.load(std::sync::atomic::Ordering::Acquire) == 0 {
                            if map
                                .get(&worker_key)
                                .is_some_and(|entry| Arc::ptr_eq(&entry.waiters, &worker_waiters))
                            {
                                map.remove(&worker_key);
                            }
                            cleanup.armed = false;
                            true
                        } else {
                            false
                        }
                    };
                    if abort_no_waiters {
                        return;
                    }
                }

                if let Ok(mut guard) = pdf_mem_cache().lock() {
                    if let Some(hit) = guard.get(&worker_key) {
                        let _ = tx.send(Some(Ok(hit)));
                        return;
                    }
                }

                let res = tokio::task::spawn_blocking(move || {
                    crate::win_shell::render_pdf_page_png(&stored, page_idx)
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
                .map(Bytes::from);

                if let Ok(ref png_bytes) = res {
                    if let Ok(mut guard) = pdf_mem_cache().lock() {
                        guard.insert(worker_key.clone(), png_bytes.clone());
                    }
                }
                let _ = tx.send(Some(res));
            });
            (rx, PdfWaiterGuard(waiters))
        }
    };

    loop {
        if let Some(done) = rx.borrow().clone() {
            return match done {
                Ok(png_bytes) => Ok((
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, "image/png"),
                        (header::CACHE_CONTROL, "private, no-store"),
                    ],
                    png_bytes,
                )
                    .into_response()),
                Err(err_msg) => Err(json_err(StatusCode::UNPROCESSABLE_ENTITY, &err_msg)),
            };
        }
        if rx.changed().await.is_err() {
            if let Some(done) = rx.borrow().clone() {
                return match done {
                    Ok(png_bytes) => Ok((
                        StatusCode::OK,
                        [
                            (header::CONTENT_TYPE, "image/png"),
                            (header::CACHE_CONTROL, "private, no-store"),
                        ],
                        png_bytes,
                    )
                        .into_response()),
                    Err(err_msg) => Err(json_err(StatusCode::UNPROCESSABLE_ENTITY, &err_msg)),
                };
            }
            return Err(json_err(StatusCode::INTERNAL_SERVER_ERROR, "PDF 页面渲染任务中断"));
        }
    }
}

pub async fn stream_file_response(
    file_path: &Path,
    display_name: &str,
    mime_type: &str,
    headers: &HeaderMap,
    as_attachment: bool,
) -> Result<Response, String> {
    stream_file_response_checked(file_path, display_name, mime_type, headers, as_attachment, false, None).await
}

pub async fn stream_file_response_opts(
    file_path: &Path,
    display_name: &str,
    mime_type: &str,
    headers: &HeaderMap,
    as_attachment: bool,
    head_only: bool,
) -> Result<Response, String> {
    stream_file_response_checked(file_path, display_name, mime_type, headers, as_attachment, head_only, None).await
}

pub async fn stream_file_response_checked(
    file_path: &Path,
    display_name: &str,
    mime_type: &str,
    headers: &HeaderMap,
    as_attachment: bool,
    head_only: bool,
    expected_len: Option<u64>,
) -> Result<Response, String> {
    const INLINE_READ_LIMIT: u64 = 256 * 1024;
    const STREAM_BUF_CAP: usize = 512 * 1024;

    enum PreparedFile {
        Empty,
        HeadFull { total_len: u64 },
        HeadPartial { start: u64, end: u64, total_len: u64 },
        FullInline { total_len: u64, bytes: Bytes },
        PartialInline { start: u64, end: u64, total_len: u64, bytes: Bytes },
        FullStream { total_len: u64, file: std::fs::File },
        PartialStream { start: u64, end: u64, total_len: u64, file: std::fs::File },
    }

    let path_owned = file_path.to_path_buf();
    let range_spec = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    let prepared = tokio::task::spawn_blocking(move || -> Result<PreparedFile, String> {
        use std::io::{Read, Seek, SeekFrom};
        use std::os::windows::fs::FileExt;

        let mut file = std::fs::File::open(&path_owned)
            .map_err(|_| "存储原件不存在或已被移除".to_string())?;
        let total_len = file
            .metadata()
            .map_err(|_| "存储原件不存在或已被移除".to_string())?
            .len();

        if let Some(exp) = expected_len {
            if total_len != exp {
                return Err(format!("存储原件长度异常：期望 {exp} 字节，实际 {total_len} 字节"));
            }
        } else if total_len == 0 {
            return Err("存储文件为空（0 字节）".to_string());
        }

        if total_len == 0 {
            return Ok(PreparedFile::Empty);
        }

        if let Some(ref rh) = range_spec {
            if let Some((start, end)) = parse_byte_range(rh, total_len) {
                let chunk_len = end - start + 1;
                if head_only {
                    return Ok(PreparedFile::HeadPartial {
                        start,
                        end,
                        total_len,
                    });
                }
                if chunk_len <= INLINE_READ_LIMIT {
                    let mut buf = vec![0u8; chunk_len as usize];
                    let mut done = 0usize;
                    while done < buf.len() {
                        let n = file
                            .seek_read(&mut buf[done..], start + done as u64)
                            .map_err(|e| e.to_string())?;
                        if n == 0 {
                            return Err("读取文件分片时意外到达文件末尾".to_string());
                        }
                        done += n;
                    }
                    return Ok(PreparedFile::PartialInline {
                        start,
                        end,
                        total_len,
                        bytes: Bytes::from(buf),
                    });
                }
                file.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
                return Ok(PreparedFile::PartialStream {
                    start,
                    end,
                    total_len,
                    file,
                });
            }
        }

        if head_only {
            return Ok(PreparedFile::HeadFull { total_len });
        }

        if total_len <= INLINE_READ_LIMIT {
            let mut buf = Vec::with_capacity(total_len as usize);
            file.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            if buf.len() as u64 != total_len {
                return Err(format!(
                    "读取文件长度不完整：期望 {total_len} 字节，实际 {} 字节",
                    buf.len()
                ));
            }
            return Ok(PreparedFile::FullInline {
                total_len,
                bytes: Bytes::from(buf),
            });
        }

        Ok(PreparedFile::FullStream { total_len, file })
    })
    .await
    .map_err(|e| e.to_string())??;

    let ext = Path::new(display_name)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("bin");
    let ascii_fallback = if display_name.is_ascii() && !display_name.contains('"') {
        display_name.to_string()
    } else {
        format!("transfer.{ext}")
    };
    let encoded_name = utf8_percent_encode(display_name, FILENAME_ENCODE_SET);
    let disp_type = if as_attachment { "attachment" } else { "inline" };
    let disposition = format!(
        "{disp_type}; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded_name}"
    );

    match prepared {
        PreparedFile::Empty => Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime_type.to_string()),
                (header::CONTENT_LENGTH, "0".to_string()),
                (header::CONTENT_DISPOSITION, disposition),
            ],
            Body::empty(),
        )
            .into_response()),
        PreparedFile::HeadFull { total_len } => Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime_type.to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (header::CONTENT_LENGTH, total_len.to_string()),
                (header::CONTENT_DISPOSITION, disposition),
            ],
            Body::empty(),
        )
            .into_response()),
        PreparedFile::HeadPartial {
            start,
            end,
            total_len,
        } => {
            let chunk_len = end - start + 1;
            Ok((
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::CONTENT_TYPE, mime_type.to_string()),
                    (header::ACCEPT_RANGES, "bytes".to_string()),
                    (
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{total_len}"),
                    ),
                    (header::CONTENT_LENGTH, chunk_len.to_string()),
                    (header::CONTENT_DISPOSITION, disposition),
                ],
                Body::empty(),
            )
                .into_response())
        }
        PreparedFile::FullInline { total_len, bytes } => Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime_type.to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (header::CONTENT_LENGTH, total_len.to_string()),
                (header::CONTENT_DISPOSITION, disposition),
            ],
            bytes,
        )
            .into_response()),
        PreparedFile::PartialInline {
            start,
            end,
            total_len,
            bytes,
        } => Ok((
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, mime_type.to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total_len}"),
                ),
                (header::CONTENT_LENGTH, bytes.len().to_string()),
                (header::CONTENT_DISPOSITION, disposition),
            ],
            bytes,
        )
            .into_response()),
        PreparedFile::FullStream { total_len, file } => {
            let tf = tokio::fs::File::from_std(file);
            let stream = ReaderStream::with_capacity(tf, STREAM_BUF_CAP);
            Ok((
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime_type.to_string()),
                    (header::ACCEPT_RANGES, "bytes".to_string()),
                    (header::CONTENT_LENGTH, total_len.to_string()),
                    (header::CONTENT_DISPOSITION, disposition),
                ],
                Body::from_stream(stream),
            )
                .into_response())
        }
        PreparedFile::PartialStream {
            start,
            end,
            total_len,
            file,
        } => {
            let chunk_len = end - start + 1;
            let tf = tokio::fs::File::from_std(file);
            let stream = ReaderStream::with_capacity(tf.take(chunk_len), STREAM_BUF_CAP);
            Ok((
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::CONTENT_TYPE, mime_type.to_string()),
                    (header::ACCEPT_RANGES, "bytes".to_string()),
                    (
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{total_len}"),
                    ),
                    (header::CONTENT_LENGTH, chunk_len.to_string()),
                    (header::CONTENT_DISPOSITION, disposition),
                ],
                Body::from_stream(stream),
            )
                .into_response())
        }
    }
}

fn parse_byte_range(header_val: &str, total: u64) -> Option<(u64, u64)> {
    let spec = header_val.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    if start <= end {
        Some((start, end))
    } else {
        None
    }
}

struct EncodingPrefs {
    br_q: f32,
    gz_q: f32,
    id_q: f32,
}

fn negotiate_encoding_prefs(headers: &HeaderMap) -> EncodingPrefs {
    let mut vals = headers.get_all(header::ACCEPT_ENCODING).iter();
    let Some(first) = vals.next() else {
        return EncodingPrefs {
            br_q: 0.0,
            gz_q: 0.0,
            id_q: 1.0,
        };
    };

    let mut exp_br: Option<f32> = None;
    let mut exp_gz: Option<f32> = None;
    let mut exp_id: Option<f32> = None;
    let mut star_q: Option<f32> = None;

    for hv in std::iter::once(first).chain(vals) {
        let Ok(raw) = hv.to_str() else {
            continue;
        };
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut segs = trimmed.split(';');
            let enc = segs.next().unwrap_or("").trim().to_ascii_lowercase();
            let mut q = 1.0f32;
            for param in segs {
                if let Some((k, v)) = param.trim().split_once('=') {
                    if k.trim().eq_ignore_ascii_case("q") {
                        if let Ok(parsed) = v.trim().parse::<f32>() {
                            q = parsed.clamp(0.0, 1.0);
                        }
                    }
                }
            }
            match enc.as_str() {
                "br" => exp_br = Some(q),
                "gzip" | "x-gzip" => exp_gz = Some(q),
                "identity" => exp_id = Some(q),
                "*" => star_q = Some(q),
                _ => {}
            }
        }
    }

    EncodingPrefs {
        br_q: exp_br.or(star_q).unwrap_or(0.0),
        gz_q: exp_gz.or(star_q).unwrap_or(0.0),
        id_q: exp_id.or(star_q).unwrap_or(1.0),
    }
}

fn looks_like_html_document(bytes: &[u8]) -> bool {
    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|idx| &bytes[idx..])
        .unwrap_or(&[]);
    let head = &trimmed[..trimmed.len().min(32)];
    let lower = head.to_ascii_lowercase();
    lower.starts_with(b"<!doctype html") || lower.starts_with(b"<html")
}

fn asset_mime_for_key(key: &str) -> String {
    if key.ends_with(".webmanifest") {
        "application/manifest+json".to_string()
    } else {
        mime_guess::from_path(key)
            .first_or_octet_stream()
            .essence_str()
            .to_string()
    }
}

fn is_compressible_asset(key: &str) -> bool {
    key.ends_with(".js")
        || key.ends_with(".css")
        || key.ends_with(".svg")
        || key.ends_with(".html")
        || key.ends_with(".json")
        || key.ends_with(".webmanifest")
}

async fn serve_frontend(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/") {
        state
            .logger
            .log_line(&format!("[API 404] unmatched API route: {path}"));
        return json_err(StatusCode::NOT_FOUND, "接口路径不存在").into_response();
    }

    let rel = path.trim_start_matches('/');
    let query = req.uri().query().unwrap_or("");
    let is_capsule_query = query.split('&').any(|kv| kv == "window=capsule");
    let is_desktop_query = query.split('&').any(|kv| kv == "mode=desktop");

    // Over HTTP, normal browser visits (`/`, `/index.html`, `/drop`, or deep SPA paths) default to Mobile `/drop`
    // unless `window=capsule` or `mode=desktop` is explicitly requested (matching HEAD behavior).
    let fallback_html = if is_capsule_query {
        "capsule.html"
    } else if is_desktop_query {
        "index.html"
    } else {
        "drop.html"
    };

    let asset_key = if rel.is_empty() || rel == "index.html" || rel == "drop" || rel.starts_with("drop/") {
        fallback_html
    } else {
        rel
    };

    let immutable_asset = asset_key.starts_with("assets/");
    let prefs = negotiate_encoding_prefs(req.headers());

    if let Some(lookup) = &state.asset_lookup {
        // Guard against SPA-fallback resolvers returning `index.html` for missing `.js`/`.css`/`.gz`/`.br` paths,
        // while preserving genuine non-HTML assets (such as `.webmanifest`) whose MIME `tauri-utils` defaulted to `text/html`!
        let has_genuine_asset = |key: &str| -> Option<(Vec<u8>, String)> {
            let (bytes, mime) = lookup(key)?;
            if key != "index.html"
                && !key.ends_with(".html")
                && mime.starts_with("text/html")
                && looks_like_html_document(&bytes)
            {
                return None;
            }
            if key.ends_with(".gz") && !bytes.starts_with(&[0x1f, 0x8b]) {
                return None;
            }
            let normalized_mime = if key.ends_with(".webmanifest")
                || (!key.ends_with(".html") && mime.starts_with("text/html"))
            {
                asset_mime_for_key(key)
            } else {
                mime
            };
            Some((bytes, normalized_mime))
        };

        let try_serve_key = |target_key: &str, is_immutable: bool| -> Option<Response> {
            let target_compressible = is_compressible_asset(target_key);
            let base_mime = asset_mime_for_key(target_key);
            let mut candidates: [(&str, f32); 3] = [
                ("br", if target_compressible { prefs.br_q } else { 0.0 }),
                ("gzip", if target_compressible { prefs.gz_q } else { 0.0 }),
                ("identity", prefs.id_q),
            ];
            candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

            let mut any_representation_exists = false;
            for (enc, q) in candidates {
                if q <= 0.0 {
                    continue;
                }
                match enc {
                    "br" => {
                        let br_key = format!("{target_key}.br");
                        if let Some((br_bytes, _)) = has_genuine_asset(&br_key) {
                            let mut r = (
                                [
                                    (header::CONTENT_TYPE, base_mime),
                                    (header::CONTENT_ENCODING, "br".into()),
                                    (header::VARY, "Accept-Encoding".into()),
                                ],
                                br_bytes,
                            )
                                .into_response();
                            if is_immutable {
                                r.headers_mut().insert(
                                    header::CACHE_CONTROL,
                                    "public, max-age=31536000, immutable".parse().unwrap(),
                                );
                            }
                            return Some(r);
                        }
                    }
                    "gzip" => {
                        let gz_key = format!("{target_key}.gz");
                        if let Some((gz_bytes, _)) = has_genuine_asset(&gz_key) {
                            let mut r = (
                                [
                                    (header::CONTENT_TYPE, base_mime),
                                    (header::CONTENT_ENCODING, "gzip".into()),
                                    (header::VARY, "Accept-Encoding".into()),
                                ],
                                gz_bytes,
                            )
                                .into_response();
                            if is_immutable {
                                r.headers_mut().insert(
                                    header::CACHE_CONTROL,
                                    "public, max-age=31536000, immutable".parse().unwrap(),
                                );
                            }
                            return Some(r);
                        }
                    }
                    _ => {
                        if let Some((identity_bytes, target_mime)) = has_genuine_asset(target_key) {
                            let mut r =
                                ([(header::CONTENT_TYPE, target_mime)], identity_bytes).into_response();
                            if target_compressible {
                                r.headers_mut()
                                    .insert(header::VARY, "Accept-Encoding".parse().unwrap());
                            }
                            if is_immutable {
                                r.headers_mut().insert(
                                    header::CACHE_CONTROL,
                                    "public, max-age=31536000, immutable".parse().unwrap(),
                                );
                            }
                            return Some(r);
                        }
                        return None;
                    }
                }
            }
            if prefs.id_q <= 0.0 && has_genuine_asset(target_key).is_some() {
                any_representation_exists = true;
            }
            if any_representation_exists {
                return Some((StatusCode::NOT_ACCEPTABLE, "不支持请求的编码格式").into_response());
            }
            None
        };

        if let Some(resp) = try_serve_key(asset_key, immutable_asset) {
            return resp;
        }
        let embedded_has_root = has_genuine_asset("index.html").is_some();
        if embedded_has_root || state.frontend_dist.is_none() {
            if immutable_asset {
                return (StatusCode::NOT_FOUND, "静态分片不存在").into_response();
            }
            if fallback_html != asset_key {
                if let Some(resp) = try_serve_key(fallback_html, false) {
                    return resp;
                }
            }
            if fallback_html != "index.html" && asset_key != "index.html" {
                if let Some(resp) = try_serve_key("index.html", false) {
                    return resp;
                }
            }
            return (StatusCode::NOT_FOUND, "页面资源未找到").into_response();
        }
    }

    let Some(dist) = &state.frontend_dist else {
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            "<!doctype html><html><body>AirBridge Engine Running</body></html>",
        )
            .into_response();
    };
    let Ok(dist_canon) = dist.canonicalize() else {
        return (StatusCode::NOT_FOUND, "页面资源目录不可用").into_response();
    };
    let is_safe_dist_file = |p: &Path| -> bool {
        p.canonicalize()
            .ok()
            .is_some_and(|c| c.starts_with(&dist_canon) && c.is_file())
    };

    let candidate = if matches!(asset_key, "index.html" | "drop.html" | "capsule.html") {
        let preferred = dist.join(asset_key);
        if is_safe_dist_file(&preferred) {
            preferred
        } else {
            dist.join("index.html")
        }
    } else {
        let joined = dist.join(asset_key);
        if is_safe_dist_file(&joined) {
            joined
        } else if immutable_asset {
            return (StatusCode::NOT_FOUND, "静态分片不存在").into_response();
        } else {
            let fb = dist.join(fallback_html);
            if is_safe_dist_file(&fb) {
                fb
            } else {
                dist.join("index.html")
            }
        }
    };

    let cand_str = candidate.to_string_lossy();
    let base_mime = asset_mime_for_key(&cand_str);
    let cand_compressible = is_compressible_asset(&cand_str);

    let mut fs_order: [(&str, f32); 3] = [
        ("br", if cand_compressible { prefs.br_q } else { 0.0 }),
        ("gzip", if cand_compressible { prefs.gz_q } else { 0.0 }),
        ("identity", prefs.id_q),
    ];
    fs_order.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    for (enc, q) in fs_order {
        if q <= 0.0 {
            continue;
        }
        match enc {
            "br" => {
                let br_path = PathBuf::from(format!("{cand_str}.br"));
                if is_safe_dist_file(&br_path) {
                    if let Ok(br_bytes) = tokio::fs::read(&br_path).await {
                        let mut r = (
                            [
                                (header::CONTENT_TYPE, base_mime),
                                (header::CONTENT_ENCODING, "br".into()),
                                (header::VARY, "Accept-Encoding".into()),
                            ],
                            br_bytes,
                        )
                            .into_response();
                        if immutable_asset {
                            r.headers_mut().insert(
                                header::CACHE_CONTROL,
                                "public, max-age=31536000, immutable".parse().unwrap(),
                            );
                        }
                        return r;
                    }
                }
            }
            "gzip" => {
                let gz_path = PathBuf::from(format!("{cand_str}.gz"));
                if is_safe_dist_file(&gz_path) {
                    if let Ok(gz_bytes) = tokio::fs::read(&gz_path).await {
                        let mut r = (
                            [
                                (header::CONTENT_TYPE, base_mime),
                                (header::CONTENT_ENCODING, "gzip".into()),
                                (header::VARY, "Accept-Encoding".into()),
                            ],
                            gz_bytes,
                        )
                            .into_response();
                        if immutable_asset {
                            r.headers_mut().insert(
                                header::CACHE_CONTROL,
                                "public, max-age=31536000, immutable".parse().unwrap(),
                            );
                        }
                        return r;
                    }
                }
            }
            _ => {
                if !is_safe_dist_file(&candidate) {
                    return (StatusCode::NOT_FOUND, "页面资源未找到").into_response();
                }
                return match tokio::fs::read(&candidate).await {
                    Ok(bytes) => {
                        let mut r = ([(header::CONTENT_TYPE, base_mime)], bytes).into_response();
                        if cand_compressible {
                            r.headers_mut()
                                .insert(header::VARY, "Accept-Encoding".parse().unwrap());
                        }
                        if immutable_asset
                            && candidate.file_name().and_then(|s| s.to_str()) != Some("index.html")
                        {
                            r.headers_mut().insert(
                                header::CACHE_CONTROL,
                                "public, max-age=31536000, immutable".parse().unwrap(),
                            );
                        }
                        r
                    }
                    Err(_) => (StatusCode::NOT_FOUND, "页面资源未找到").into_response(),
                };
            }
        }
    }

    if is_safe_dist_file(&candidate) {
        (StatusCode::NOT_ACCEPTABLE, "不支持请求的编码格式").into_response()
    } else {
        (StatusCode::NOT_FOUND, "页面资源未找到").into_response()
    }
}
