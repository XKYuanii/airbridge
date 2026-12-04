use crate::bark::notify_bark_async;
use crate::db::Database;
use crate::mdns::MdnsHandle;
use crate::models::{AppSettings, BatchAction, DeviceRecord, RealtimeEvent, ServerStatus, TransferItem};
use crate::qr::render_svg_qr;
use crate::reqlog::RequestLogger;
use crate::transfer::{is_heif_magic, IngestMeta, TransferEngine};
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
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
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

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    pub engine: Arc<TransferEngine>,
    pub events: broadcast::Sender<RealtimeEvent>,
    pub instance_token: String,
    pub mdns_host: String,
    pub frontend_dist: Option<PathBuf>,
    pub asset_lookup: Option<AssetLookup>,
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
        let old_shutdown = self
            .inner
            .lock()
            .map_err(|_| "服务锁异常".to_string())?
            .take()
            .and_then(|mut r| r.shutdown.take());
        if let Some(tx) = old_shutdown {
            let _ = tx.send(());
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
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
        crate::mdns::invalidate_lan_ip_cache();
        let lan_ips = crate::mdns::detect_lan_ipv4s();

        // Manage mDNS advertisement
        {
            if let Ok(mut mdns_guard) = self.mdns.lock() {
                if let Some(old_mdns) = mdns_guard.take() {
                    old_mdns.shutdown();
                }
                if listen_lan {
                    if let Ok(handle) = MdnsHandle::register(&state.mdns_host, actual_port, &lan_ips) {
                        *mdns_guard = Some(handle);
                    }
                }
            }
        }

        state.logger.log_line(&format!(
            "[SERVER] Listening on {bind_ip}:{actual_port} (listen_lan={listen_lan}, lan_ips={lan_ips:?}, host={})",
            state.mdns_host
        ));

        let router = build_router(state);
        let (tx, rx) = oneshot::channel::<()>();

        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .tcp_nodelay(true)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
        });

        let mut guard = self.inner.lock().map_err(|_| "服务锁异常".to_string())?;
        *guard = Some(RunningListener {
            shutdown: Some(tx),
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
            "X-AirBridge-Id, X-AirBridge-Kind, X-AirBridge-Name, X-Settings-Rev"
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
    let settings = state.db.get_settings().map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let (listening_lan, port) = state.controller.current_binding();
    let lan_ips = crate::mdns::detect_lan_ipv4s();
    let devices = state.db.list_devices().unwrap_or_default();
    let active_devices = devices.iter().filter(|d| d.revoked_at.is_none()).count();
    let paired_devices = devices
        .iter()
        .filter(|d| d.revoked_at.is_none() && d.last_seen_at.is_some())
        .count();
    let (active_total_count, inbound_count, outbound_pending_count, archived_count) = state.db.counts()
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
        active_devices,
        paired_devices,
        active_total_count,
        archived_count,
        inbound_count,
        outbound_pending_count,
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
    let (_, port) = state.controller.current_binding();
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
    fallback_buf: Option<Vec<u8>>,
}

const MAX_FALLBACK_BUFFER: usize = 64 * 1024 * 1024;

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

        let tap = Arc::new(Mutex::new(WireTap {
            total_bytes: 0,
            head_preview: Vec::with_capacity(2048),
            fallback_buf: Some(Vec::new()),
        }));
        let tap_for_stream = tap.clone();

        let body_stream = req.into_body().into_data_stream().map(move |chunk_res| {
            if let Ok(ref bytes) = chunk_res {
                if let Ok(mut g) = tap_for_stream.lock() {
                    g.total_bytes += bytes.len();
                    if g.head_preview.len() < 2048 {
                        let take = (2048 - g.head_preview.len()).min(bytes.len());
                        g.head_preview.extend_from_slice(&bytes[..take]);
                    }
                    if let Some(ref mut fb) = g.fallback_buf {
                        if fb.len() + bytes.len() <= MAX_FALLBACK_BUFFER {
                            fb.extend_from_slice(bytes);
                        } else {
                            // Exceeds 64 MiB: drop fallback buffer to keep streaming RAM near zero
                            g.fallback_buf = None;
                        }
                    }
                }
            }
            chunk_res
        });

        let multer_mp = multer::Multipart::new(body_stream, boundary.clone());
        match handle_multer_ingest(&state, multer_mp, "inbound", device.clone(), "shortcut", path_token).await {
            Ok(ok_res) => {
                let total = tap.lock().map(|g| g.total_bytes).unwrap_or(0);
                state.logger.log_line(&format!(
                    "[QUICK-SEND OK] multipart ingested raw_stream_bytes={total} status={}",
                    ok_res.0.as_u16()
                ));
                return Ok(ok_res);
            }
            Err((status, err_json)) => {
                let (total, head_str, fallback_bytes) = {
                    let mut g = tap.lock().unwrap();
                    let hs = escape_wire_preview(&g.head_preview);
                    (g.total_bytes, hs, g.fallback_buf.take())
                };
                state.logger.log_line(&format!(
                    "[QUICK-SEND MULTIPART WARN] status={} err={} raw_bytes={total} head=\"{head_str}\"",
                    status.as_u16(),
                    err_json.0
                ));

                // Attempt tolerant raw byte-boundary fallback if multer choked on non-standard part headers!
                if let Some(raw_all) = fallback_bytes.filter(|b| !b.is_empty()) {
                    if let Ok(recovered) =
                        fallback_parse_multipart(&state, &raw_all, &boundary, "inbound", device, "shortcut", path_token).await
                    {
                        state.logger.log_line(&format!(
                            "[QUICK-SEND RECOVERED] fallback boundary parser succeeded! raw_bytes={total}"
                        ));
                        return Ok(recovered);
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

    if raw_name.is_none() && ct_lower.starts_with("application/json") {
        let bytes = axum::body::to_bytes(req.into_body(), 8 * 1024 * 1024)
            .await
            .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取请求失败：{e}")))?;
        state.logger.log_line(&format!(
            "[QUICK-SEND JSON] len={} preview=\"{}\"",
            bytes.len(),
            escape_wire_preview(&bytes[..bytes.len().min(512)])
        ));
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            if let Some(text) = val
                .get("text")
                .or_else(|| val.get("content"))
                .or_else(|| val.get("value"))
                .and_then(|v| v.as_str())
            {
                let title = val.get("title").and_then(|v| v.as_str());
                let (item, replayed) = state
                    .engine
                    .ingest_text(text, "inbound", title, device, "shortcut")
                    .await
                    .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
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
            .ingest_stream(
                std::io::Cursor::new(bytes.to_vec()),
                IngestMeta {
                    requested_id: None,
                    direction: "inbound".into(),
                    original_name: None,
                    content_type_hint: Some(ct_lower),
                    expected_sha256: None,
                    expected_size: None,
                    device,
                    channel: "shortcut".into(),
                    preview_bytes: None,
                },
            )
            .await
            .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
        return Ok((
            if replayed { StatusCode::OK } else { StatusCode::CREATED },
            Json(serde_json::json!({ "item": item, "items": [item], "replayed": replayed })),
        ));
    }

    if path_token && ct_lower.starts_with("application/x-www-form-urlencoded") {
        use axum::extract::FromRequest;
        let axum::Form(fields) = axum::Form::<Vec<(String, String)>>::from_request(req, &state)
            .await.map_err(|_| json_err(StatusCode::BAD_REQUEST, "无法解析文本表单"))?;
        let mut items = Vec::new();
        let mut any_new = false;
        for (_, value) in fields {
            let (item, replayed) = state.engine.ingest_text(&value, "inbound", None, device.clone(), "shortcut")
                .await.map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
            any_new |= !replayed;
            items.push(item);
        }
        if items.is_empty() {
            return Err(json_err(StatusCode::BAD_REQUEST, "文本表单为空"));
        }
        return Ok((if any_new { StatusCode::CREATED } else { StatusCode::OK },
            Json(serde_json::json!({ "item": items.first(), "items": items, "replayed": !any_new }))));
    }
    if raw_name.is_none() && (ct_lower.starts_with("text/plain") || ct_lower.starts_with("application/x-www-form-urlencoded")) {
        let bytes = axum::body::to_bytes(req.into_body(), 8 * 1024 * 1024)
            .await
            .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("读取文本失败：{e}")))?;
        state.logger.log_line(&format!(
            "[QUICK-SEND TEXT] len={} preview=\"{}\"",
            bytes.len(),
            escape_wire_preview(&bytes[..bytes.len().min(512)])
        ));
        let text = String::from_utf8_lossy(&bytes);
        if text.trim().is_empty() {
            return Err(json_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "快捷指令传入文本为空（剪贴板无内容）",
            ));
        }
        let (item, replayed) = state
            .engine
            .ingest_text(&text, "inbound", None, device, "shortcut")
            .await
            .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
        return Ok((
            if replayed { StatusCode::OK } else { StatusCode::CREATED },
            Json(serde_json::json!({ "item": item, "items": [item], "replayed": replayed })),
        ));
    }

    // Raw file/clipboard body mode
    let req_id = headers
        .get("x-transfer-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let exp_sha = headers
        .get("x-expected-sha256")
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    let data_stream = req
        .into_body()
        .into_data_stream()
        .map(|res| res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e)));
    let reader = StreamReader::new(data_stream);

    let (item, replayed) = state
        .engine
        .ingest_stream(
            reader,
            IngestMeta {
                requested_id: req_id,
                direction: "inbound".into(),
                original_name: raw_name,
                content_type_hint: if ct_lower.is_empty() {
                    None
                } else {
                    Some(ct_lower)
                },
                expected_sha256: exp_sha,
                expected_size: None,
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
            let code = if e.contains("conflict:") {
                StatusCode::CONFLICT
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            };
            json_err(code, &e)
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

async fn handle_multer_ingest(
    state: &AppState,
    mut mp: multer::Multipart<'_>,
    direction: &str,
    device: Option<DeviceRecord>,
    default_channel: &str,
    payload_only: bool,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let mut requested_id: Option<String> = None;
    let mut expected_sha256: Option<String> = None;
    let mut expected_size: Option<u64> = None;
    let mut channel = default_channel.to_string();
    let mut text_field: Option<String> = None;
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
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &format!("解析表单分片失败：{e}")))?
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

        match if payload_only { "" } else { field_lc.as_str() } {
            "transfer_id" | "capture_id" if file_name.is_none() => {
                if let Ok(txt) = field.text().await {
                    if !txt.trim().is_empty() {
                        requested_id = Some(txt.trim().to_string());
                    }
                }
            }
            "expected_sha256" if file_name.is_none() => {
                if let Ok(txt) = field.text().await {
                    if !txt.trim().is_empty() {
                        expected_sha256 = Some(txt.trim().to_string());
                    }
                }
            }
            "expected_size" if file_name.is_none() => {
                if let Ok(txt) = field.text().await {
                    expected_size = txt.trim().parse::<u64>().ok();
                }
            }
            "channel" if file_name.is_none() => {
                if let Ok(txt) = field.text().await {
                    if matches!(txt.trim(), "shortcut" | "pwa" | "desktop" | "webdav") {
                        channel = txt.trim().to_string();
                    }
                }
            }
            "title" if file_name.is_none() => {
                if let Ok(txt) = field.text().await {
                    title_hint = Some(txt);
                }
            }
            // Ignore Reimburse-legacy metadata text fields gracefully if user cloned a Reimburse Shortcut!
            "group_mode" | "expense_id" | "category" | "reason" | "role_hint" if file_name.is_none() => {
                let _ = field.bytes().await;
            }
            "text" if file_name.is_none() => {
                if let Ok(txt) = field.text().await {
                    if !txt.trim().is_empty() {
                        text_field = Some(txt);
                    }
                }
            }
            "preview" | "ocr_image" => {
                if let Ok(b) = field.bytes().await {
                    if !b.is_empty() && b.len() <= 32 * 1024 * 1024 {
                        preview_bytes = Some(b.to_vec());
                    }
                }
            }
            _ => {
                // Universal payload handler: accepts ANY field name (`files`, `file`, `File`, `""`, etc.)!
                // If `file_name` is absent, peek up to 64 KiB + 1 byte to check if this is clipboard plain text or 0-byte empty input!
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
                        saw_empty_file_part = true;
                        state
                            .logger
                            .log_line(&format!("[MULTIPART PART #{part_idx}] empty 0-byte part skipped"));
                        continue;
                    }

                    if more_chunks.is_none() && looks_like_plain_clipboard_text(&head_buf, part_ct.as_deref()) {
                        let txt = String::from_utf8_lossy(&head_buf);
                        let (item, replayed) = state
                            .engine
                            .ingest_text(&txt, direction, title_hint.as_deref(), device.clone(), &channel)
                            .await
                            .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
                        if !replayed {
                            any_new = true;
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
                        .ingest_stream(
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
                        .map_err(|e| {
                            let code = if e.contains("conflict:") {
                                StatusCode::CONFLICT
                            } else {
                                StatusCode::UNPROCESSABLE_ENTITY
                            };
                            json_err(code, &e)
                        })?;
                    if !replayed {
                        any_new = true;
                    }
                    last_ingested_sha = Some((item.id.clone(), item.sha256.clone()));
                    items.push(item);
                } else {
                    let reader = StreamReader::new(
                        field.map(|res| res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))),
                    );
                    match state
                        .engine
                        .ingest_stream(
                            reader,
                            IngestMeta {
                                requested_id: requested_id.take(),
                                direction: direction.to_string(),
                                original_name: file_name,
                                content_type_hint: part_ct,
                                expected_sha256: expected_sha256.take(),
                                expected_size: expected_size.take(),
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
                            last_ingested_sha = Some((item.id.clone(), item.sha256.clone()));
                            items.push(item);
                        }
                        Err(e) if e.contains("0 字节") => {
                            saw_empty_file_part = true;
                            state
                                .logger
                                .log_line(&format!("[MULTIPART PART #{part_idx}] 0-byte named file skipped"));
                        }
                        Err(e) => {
                            let code = if e.contains("conflict:") {
                                StatusCode::CONFLICT
                            } else {
                                StatusCode::UNPROCESSABLE_ENTITY
                            };
                            return Err(json_err(code, &e));
                        }
                    }
                }
            }
        }
    }

    // Attach trailing preview sidecar if it arrived after `file`
    if let (Some(sidecar), Some((last_id, last_sha))) = (preview_bytes, last_ingested_sha) {
        let preview_path = state.engine.preview_path_for(&last_sha);
        if !preview_path.exists() {
            if let Ok(reader) = image::ImageReader::new(std::io::Cursor::new(sidecar)).with_guessed_format() {
                if let Ok(img) = reader.decode() {
                    let _ = tokio::fs::create_dir_all(state.engine.previews_dir()).await;
                    let resized = if img.width() > 1600 || img.height() > 1600 {
                        img.thumbnail(1600, 1600)
                    } else {
                        img
                    };
                    if resized.save(&preview_path).is_ok() {
                        if let Some(pos) = items.iter().position(|i| i.id == last_id) {
                            items[pos].has_preview = true;
                        }
                    }
                }
            }
        }
    }

    if items.is_empty() {
        if let Some(txt) = text_field {
            let (item, replayed) = state
                .engine
                .ingest_text(&txt, direction, title_hint.as_deref(), device, &channel)
                .await
                .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
            if !replayed {
                any_new = true;
            }
            items.push(item);
        } else if saw_empty_file_part {
            return Err(json_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "快捷指令输入为空（请从系统共享表单调用，或确认手机剪贴板中有内容）",
            ));
        } else {
            return Err(json_err(StatusCode::BAD_REQUEST, "未检测到上传文件或文本内容"));
        }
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
) -> Result<(StatusCode, Json<serde_json::Value>), String> {
    let delim = format!("--{boundary}").into_bytes();
    let mut positions = Vec::new();
    let mut i = 0;
    while i + delim.len() <= raw.len() {
        if &raw[i..i + delim.len()] == delim.as_slice() {
            positions.push(i);
            i += delim.len();
        } else {
            i += 1;
        }
    }
    if positions.len() < 2 {
        return Err("fallback: fewer than 2 boundary markers".into());
    }

    let mut items = Vec::new();
    let mut any_new = false;

    for w in positions.windows(2) {
        let mut part_start = w[0] + delim.len();
        if raw.get(part_start..part_start + 2) == Some(b"--") {
            break;
        }
        if raw.get(part_start..part_start + 2) == Some(b"\r\n") {
            part_start += 2;
        } else if raw.get(part_start) == Some(&b'\n') {
            part_start += 1;
        }

        let mut part_end = w[1];
        if part_end >= 2 && &raw[part_end - 2..part_end] == b"\r\n" {
            part_end -= 2;
        } else if part_end >= 1 && raw[part_end - 1] == b'\n' {
            part_end -= 1;
        }
        if part_start >= part_end {
            continue;
        }

        let part = &raw[part_start..part_end];
        let Some((hdr_bytes, body_bytes)) = split_headers_and_body(part) else {
            continue;
        };
        if body_bytes.is_empty() {
            continue;
        }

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
        let fname_lc = fname_opt.unwrap_or_default().to_ascii_lowercase();
        if !payload_only && matches!(
            fname_lc.as_str(),
            "transfer_id" | "capture_id" | "expected_sha256" | "expected_size" | "channel" | "title" | "group_mode"
        ) && filename_opt.is_none()
        {
            continue;
        }

        if filename_opt.is_none() && looks_like_plain_clipboard_text(body_bytes, ct_val.as_deref()) {
            let txt = String::from_utf8_lossy(body_bytes);
            let (item, replayed) = state
                .engine
                .ingest_text(&txt, direction, None, device.clone(), channel)
                .await?;
            if !replayed {
                any_new = true;
            }
            items.push(item);
        } else {
            let (item, replayed) = state
                .engine
                .ingest_stream(
                    std::io::Cursor::new(body_bytes.to_vec()),
                    IngestMeta {
                        requested_id: None,
                        direction: direction.to_string(),
                        original_name: filename_opt,
                        content_type_hint: ct_val,
                        expected_sha256: None,
                        expected_size: None,
                        device: device.clone(),
                        channel: channel.to_string(),
                        preview_bytes: None,
                    },
                )
                .await?;
            if !replayed {
                any_new = true;
            }
            items.push(item);
        }
    }

    if items.is_empty() {
        return Err("fallback: no non-empty items".into());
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
    for i in 0..part.len().saturating_sub(3) {
        if &part[i..i + 4] == b"\r\n\r\n" {
            return Some((&part[..i], &part[i + 4..]));
        }
    }
    for i in 0..part.len().saturating_sub(1) {
        if &part[i..i + 2] == b"\n\n" {
            return Some((&part[..i], &part[i + 2..]));
        }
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
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let auth = authenticate_or_local_with_query(&state, Some(peer), &headers, q.get("token").map(String::as_str));
    pull_shortcut(state, headers, q, auth).await
}

async fn api_shortcut_pull(
    State(state): State<AppState>, AxumPath(token): AxumPath<String>,
    headers: HeaderMap, Query(q): Query<HashMap<String, String>>,
) -> Response {
    let auth = state.db.authenticate_token(&token).map(Some).map_err(|e| json_err(StatusCode::UNAUTHORIZED, &e));
    pull_shortcut(state, headers, q, auth).await
}

async fn pull_shortcut(
    state: AppState, headers: HeaderMap, q: HashMap<String, String>, auth: Result<Option<DeviceRecord>, ApiError>,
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

    let latest_fallback = q.get("latest").map(|v| v == "1" || v == "true").unwrap_or(false);
    let auto_ack = q.get("ack").map(|v| v != "0" && v != "false").unwrap_or(true);

    let item_res = state.db.next_unacknowledged_outbound(latest_fallback);
    let Some(mut item) = item_res.ok().flatten() else {
        state
            .logger
            .log_line(&format!("[QUICK-PULL 204] no unacknowledged outbound items"));
        return StatusCode::NO_CONTENT.into_response();
    };

    let mut resp = match stream_file_response(
        Path::new(&item.stored_path),
        &item.name,
        &item.mime_type,
        &headers,
        true,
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
        if let Ok(Some(updated)) = state.db.acknowledge_transfer(&item.id) {
            let _ = state.events.send(RealtimeEvent::TransferUpdated(updated.clone()));
            item = updated;
        }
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
) -> Result<Json<Vec<TransferItem>>, (StatusCode, Json<serde_json::Value>)> {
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
    Ok(Json(list))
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
}

async fn api_update_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateTransferReq>,
) -> Result<Json<TransferItem>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let updated = state
        .engine
        .update_transfer_meta(&id, req.pinned, None, req.name.as_deref(), req.archived)
        .await
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件记录不存在"))?;
    let _ = state.events.send(RealtimeEvent::TransferUpdated(updated.clone()));
    Ok(Json(updated))
}

#[derive(Deserialize)]
struct RotateReq {
    delta: i32,
}

async fn api_rotate_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RotateReq>,
) -> Result<Json<TransferItem>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    let current = state
        .db
        .get_transfer(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件记录不存在"))?;
    let next_deg = (current.rotation_deg + req.delta).rem_euclid(360);
    let updated = state
        .db
        .update_transfer_meta(&id, None, Some(next_deg), None, None)
        .map_err(|e| json_err(StatusCode::BAD_REQUEST, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件记录不存在"))?;
    let _ = state.events.send(RealtimeEvent::TransferUpdated(updated.clone()));
    Ok(Json(updated))
}

async fn api_ack_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<TransferItem>, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let updated = state
        .db
        .acknowledge_transfer(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件记录不存在"))?;
    let _ = state.events.send(RealtimeEvent::TransferUpdated(updated.clone()));
    Ok(Json(updated))
}

async fn api_delete_transfer(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    require_local_admin(&state, Some(peer), &headers)?;
    if state.engine.batch_transfers(BatchAction::Delete, std::slice::from_ref(&id)).await
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))? == 0 {
        return Err(json_err(StatusCode::NOT_FOUND, "记录不存在"));
    }
    let _ = state.events.send(RealtimeEvent::TransferDeleted { id });
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct BatchRequest {
    action: BatchAction,
    #[serde(default)]
    ids: Vec<String>,
}

async fn api_batch_transfers(
    State(state): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap, Json(req): Json<BatchRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_local_admin(&state, Some(peer), &headers)?;
    if req.action != BatchAction::ArchiveCompleted && req.ids.is_empty() {
        return Err(json_err(StatusCode::BAD_REQUEST, "请选择至少一条记录"));
    }
    let changed = state.engine.batch_transfers(req.action, &req.ids).await
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let _ = state.events.send(RealtimeEvent::TransfersBatchChanged);
    Ok(Json(serde_json::json!({ "changed": changed })))
}

async fn api_transfer_raw(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let device = authenticate_or_local_with_query(&state, Some(peer), &headers, q.get("token").map(String::as_str))?;
    let item = state
        .db
        .get_transfer(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;

    let attachment = q.get("download").map(|v| v == "1").unwrap_or(false);
    let resp = stream_file_response(
        Path::new(&item.stored_path),
        &item.name,
        &item.mime_type,
        &headers,
        attachment,
    )
    .await
    .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?;

    if device.is_some() && item.direction == "outbound" && attachment && item.acknowledged_at.is_none() {
        if let Ok(Some(updated)) = state.db.acknowledge_transfer(&item.id) {
            let _ = state.events.send(RealtimeEvent::TransferUpdated(updated));
        }
    }

    Ok(resp)
}

async fn api_transfer_preview(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let item = state
        .db
        .get_transfer_row_only(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;

    let is_thumb = q.get("size").map(String::as_str) == Some("thumb");
    let etag_val = if is_thumb {
        format!("\"{}-sm\"", item.sha256)
    } else {
        format!("\"{}-pv\"", item.sha256)
    };

    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.trim() == etag_val {
            let mut not_mod = StatusCode::NOT_MODIFIED.into_response();
            let h = not_mod.headers_mut();
            h.insert(header::ETAG, etag_val.parse().unwrap());
            h.insert(
                header::CACHE_CONTROL,
                "private, max-age=86400, immutable".parse().unwrap(),
            );
            return Ok(not_mod);
        }
    }

    let mut resp = if is_thumb {
        let thumb_png = state.engine.thumb_path_for(&item.sha256);
        if thumb_png.exists() {
            stream_file_response(&thumb_png, "thumb.png", "image/png", &headers, false)
                .await
                .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?
        } else {
            let preview_png = state.engine.preview_path_for(&item.sha256);
            if preview_png.exists() {
                stream_file_response(&preview_png, "preview.png", "image/png", &headers, false)
                    .await
                    .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?
            } else {
                stream_file_response(
                    Path::new(&item.stored_path),
                    &item.name,
                    &item.mime_type,
                    &headers,
                    false,
                )
                .await
                .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?
            }
        }
    } else {
        let preview_png = state.engine.preview_path_for(&item.sha256);
        if preview_png.exists() {
            stream_file_response(&preview_png, "preview.png", "image/png", &headers, false)
                .await
                .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?
        } else {
            stream_file_response(
                Path::new(&item.stored_path),
                &item.name,
                &item.mime_type,
                &headers,
                false,
            )
            .await
            .map_err(|e| json_err(StatusCode::NOT_FOUND, &e))?
        }
    };

    // Previews & thumbnails are content-addressed by SHA-256 — allow Blink in-memory decoded bitmap cache!
    let h = resp.headers_mut();
    if let Ok(ev) = etag_val.parse() {
        h.insert(header::ETAG, ev);
    }
    h.insert(
        header::CACHE_CONTROL,
        "private, max-age=86400, immutable".parse().unwrap(),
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

fn pdf_render_semaphore() -> &'static tokio::sync::Semaphore {
    static SEM: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SEM.get_or_init(|| tokio::sync::Semaphore::new(2))
}

async fn api_transfer_pdf_info(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let _ = authenticate_or_local(&state, Some(peer), &headers)?;
    let item = state
        .db
        .get_transfer_row_only(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;
    if item.kind != "pdf" {
        return Err(json_err(StatusCode::BAD_REQUEST, "该记录不是 PDF 文档"));
    }

    let stored = PathBuf::from(&item.stored_path);
    let meta = tokio::task::spawn_blocking(move || crate::win_shell::inspect_pdf_document(&stored))
        .await
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?
        .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;

    let mut resp = Json(meta).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        "private, no-store".parse().unwrap(),
    );
    Ok(resp)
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
    let item = state
        .db
        .get_transfer_row_only(&id)
        .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| json_err(StatusCode::NOT_FOUND, "文件不存在"))?;
    if item.kind != "pdf" {
        return Err(json_err(StatusCode::BAD_REQUEST, "该记录不是 PDF 文档"));
    }

    let cache_key = format!("{}:v2:p{}", item.sha256, page_idx);
    if let Ok(mut guard) = pdf_mem_cache().lock() {
        if let Some(hit) = guard.get(&cache_key) {
            let mut resp = (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "image/png")],
                hit,
            )
                .into_response();
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                "private, no-store".parse().unwrap(),
            );
            return Ok(resp);
        }
    }

    let _permit = pdf_render_semaphore()
        .acquire()
        .await
        .map_err(|_| json_err(StatusCode::SERVICE_UNAVAILABLE, "渲染队列繁忙"))?;

    // Re-check cache after acquiring semaphore (deduplicates concurrent requests for same page)
    if let Ok(mut guard) = pdf_mem_cache().lock() {
        if let Some(hit) = guard.get(&cache_key) {
            let mut resp = (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "image/png")],
                hit,
            )
                .into_response();
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                "private, no-store".parse().unwrap(),
            );
            return Ok(resp);
        }
    }

    let stored = PathBuf::from(&item.stored_path);
    let raw_vec = tokio::task::spawn_blocking(move || {
        crate::win_shell::render_pdf_page_png(&stored, page_idx)
    })
    .await
    .map_err(|e| json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?
    .map_err(|e| json_err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;

    let png_bytes = axum::body::Bytes::from(raw_vec);
    if let Ok(mut guard) = pdf_mem_cache().lock() {
        guard.insert(cache_key, png_bytes.clone());
    }

    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "image/png")],
        png_bytes,
    )
        .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        "private, no-store".parse().unwrap(),
    );
    Ok(resp)
}

pub async fn stream_file_response(
    file_path: &Path,
    display_name: &str,
    mime_type: &str,
    headers: &HeaderMap,
    as_attachment: bool,
) -> Result<Response, String> {
    let meta = tokio::fs::metadata(file_path)
        .await
        .map_err(|_| "存储原件不存在或已被移除".to_string())?;
    let total_len = meta.len();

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

    if total_len == 0 {
        return Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime_type.to_string()),
                (header::CONTENT_LENGTH, "0".to_string()),
                (header::CONTENT_DISPOSITION, disposition),
            ],
            Body::empty(),
        )
            .into_response());
    }

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_byte_range(range_hdr, total_len) {
            let chunk_len = end - start + 1;
            let mut f = tokio::fs::File::open(file_path)
                .await
                .map_err(|e| e.to_string())?;
            f.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(|e| e.to_string())?;
            let stream = ReaderStream::with_capacity(f.take(chunk_len), 256 * 1024);
            return Ok((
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
                .into_response());
        }
    }

    let f = tokio::fs::File::open(file_path)
        .await
        .map_err(|e| e.to_string())?;
    let stream = ReaderStream::with_capacity(f, 256 * 1024);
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
    let asset_key = if rel.is_empty() || rel == "drop" || rel.starts_with("drop/") {
        "index.html"
    } else {
        rel
    };

    let immutable_asset = asset_key.starts_with("assets/");

    if let Some(lookup) = &state.asset_lookup {
        if let Some((bytes, mime)) = lookup(asset_key).or_else(|| lookup("index.html")) {
            let mut r = ([(header::CONTENT_TYPE, mime)], bytes).into_response();
            if immutable_asset {
                r.headers_mut().insert(
                    header::CACHE_CONTROL,
                    "public, max-age=31536000, immutable".parse().unwrap(),
                );
            }
            return r;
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

    let candidate = if asset_key == "index.html" {
        dist.join("index.html")
    } else {
        let joined = dist.join(asset_key);
        if joined
            .canonicalize()
            .ok()
            .zip(dist.canonicalize().ok())
            .is_some_and(|(c, base)| c.starts_with(base) && c.is_file())
        {
            joined
        } else {
            dist.join("index.html")
        }
    };

    match tokio::fs::read(&candidate).await {
        Ok(bytes) => {
            let mime = mime_guess::from_path(&candidate)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let mut r = ([(header::CONTENT_TYPE, mime)], bytes).into_response();
            if immutable_asset && candidate.file_name().and_then(|s| s.to_str()) != Some("index.html") {
                r.headers_mut().insert(
                    header::CACHE_CONTROL,
                    "public, max-age=31536000, immutable".parse().unwrap(),
                );
            }
            r
        }
        Err(_) => (StatusCode::NOT_FOUND, "页面资源未找到").into_response(),
    }
}
