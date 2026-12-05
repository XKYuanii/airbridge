use crate::models::{DeviceRecord, TransferItem};
use crate::server::{authenticate_or_local, stream_file_response_checked, AppState};
use crate::transfer::{IngestError, IngestMeta};
use axum::body::Body;
use axum::extract::{ConnectInfo, Path as AxumPath, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};
use quick_xml::escape::escape;
use std::net::SocketAddr;
use std::path::Path;
use tokio_util::io::StreamReader;
use uuid::Uuid;

const PATH_SEGMENT_ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

const FOLDER_OUTBOX: &str = "来自电脑";
const FOLDER_INBOX: &str = "发往电脑";

pub async fn handle_webdav_root(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request<Body>,
) -> Response {
    handle_webdav_inner(state, peer, String::new(), req).await
}

pub async fn handle_webdav_subpath(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    AxumPath(subpath): AxumPath<String>,
    req: Request<Body>,
) -> Response {
    handle_webdav_inner(state, peer, subpath, req).await
}

fn unauthorized_dav() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [
            (header::WWW_AUTHENTICATE, "Basic realm=\"AirBridge WebDAV\""),
            ("DAV".parse().unwrap(), "1, 2"),
        ],
        "请使用隔空快传设备凭据登录（用户名填 airbridge，密码填设备凭据 Token）",
    )
        .into_response()
}

fn dav_options_response() -> Response {
    (
        StatusCode::OK,
        [
            ("DAV", "1, 2"),
            ("MS-Author-Via", "DAV"),
            (
                "Allow",
                "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, PROPFIND, PROPPATCH, COPY, MOVE, LOCK, UNLOCK",
            ),
            ("Content-Length", "0"),
        ],
        Body::empty(),
    )
        .into_response()
}

fn is_apple_noise_file(name: &str) -> bool {
    name == ".DS_Store"
        || name.starts_with("._")
        || name.eq_ignore_ascii_case("desktop.ini")
        || name.eq_ignore_ascii_case("thumbs.db")
}

async fn handle_webdav_inner(
    state: AppState,
    peer: SocketAddr,
    raw_subpath: String,
    req: Request<Body>,
) -> Response {
    if let Ok(s) = state.db.get_settings() {
        if !s.webdav_enabled {
            return (StatusCode::SERVICE_UNAVAILABLE, "WebDAV 服务已在设置中关闭").into_response();
        }
    }

    let method = req.method().clone();
    let headers = req.headers().clone();

    // Authenticate (both OPTIONS with auth and PROPFIND/GET/PUT require valid paired device or local)
    let device = match authenticate_or_local(&state, Some(peer), &headers) {
        Ok(d) => d,
        Err(_) => return unauthorized_dav(),
    };

    if method == Method::OPTIONS {
        return dav_options_response();
    }

    let decoded = percent_decode_str(&raw_subpath)
        .decode_utf8_lossy()
        .trim_matches('/')
        .to_string();
    let segments: Vec<&str> = if decoded.is_empty() {
        Vec::new()
    } else {
        decoded.split('/').filter(|s| !s.is_empty()).collect()
    };

    let m_str = method.as_str();
    match m_str {
        "LOCK" => handle_lock(),
        "UNLOCK" => StatusCode::NO_CONTENT.into_response(),
        "PROPPATCH" => handle_proppatch(&segments),
        "MKCOL" => StatusCode::CREATED.into_response(),
        "PROPFIND" => handle_propfind(&state, &headers, &segments),
        "GET" | "HEAD" => handle_get_or_head(&state, &headers, &segments, device, method == Method::HEAD).await,
        "PUT" => handle_put(&state, &headers, &segments, device, req).await,
        "DELETE" => handle_delete(&state, &segments).await,
        "MOVE" | "COPY" => StatusCode::CREATED.into_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn handle_lock() -> Response {
    let token = format!("opaquelocktoken:{}", Uuid::new_v4());
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<D:prop xmlns:D="DAV:">
  <D:lockdiscovery>
    <D:activelock>
      <D:locktype><D:write/></D:locktype>
      <D:lockscope><D:exclusive/></D:lockscope>
      <D:depth>0</D:depth>
      <D:timeout>Second-3600</D:timeout>
      <D:locktoken><D:href>{token}</D:href></D:locktoken>
    </D:activelock>
  </D:lockdiscovery>
</D:prop>"#
    );
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/xml; charset=utf-8".to_string()),
            ("Lock-Token".parse().unwrap(), format!("<{token}>")),
        ],
        xml,
    )
        .into_response()
}

fn handle_proppatch(segments: &[&str]) -> Response {
    let href = encode_dav_href(segments, false);
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>{href}</D:href>
    <D:propstat>
      <D:prop/>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#
    );
    multistatus_xml(xml)
}

fn handle_propfind(state: &AppState, headers: &HeaderMap, segments: &[&str]) -> Response {
    let depth = headers
        .get("Depth")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("1");
    let now_rfc = Utc::now().to_rfc2822();

    // Case 1: /dav/ root
    if segments.is_empty() {
        let mut entries = String::new();
        entries.push_str(&xml_collection_entry("/dav/", "隔空快传", &now_rfc));
        if depth != "0" {
            entries.push_str(&xml_collection_entry(
                &encode_dav_href(&[FOLDER_OUTBOX], true),
                FOLDER_OUTBOX,
                &now_rfc,
            ));
            entries.push_str(&xml_collection_entry(
                &encode_dav_href(&[FOLDER_INBOX], true),
                FOLDER_INBOX,
                &now_rfc,
            ));
        }
        return multistatus_xml(wrap_multistatus(&entries));
    }

    // Ignore AppleDouble metadata probes cleanly
    if let Some(last) = segments.last() {
        if is_apple_noise_file(last) {
            return StatusCode::NOT_FOUND.into_response();
        }
    }

    // Case 2: /dav/来自电脑 or /dav/发往电脑 collection
    if segments.len() == 1 && (segments[0] == FOLDER_OUTBOX || segments[0] == FOLDER_INBOX) {
        let folder = segments[0];
        let dir = if folder == FOLDER_OUTBOX { "outbound" } else { "inbound" };
        let mut entries = String::new();
        entries.push_str(&xml_collection_entry(
            &encode_dav_href(&[folder], true),
            folder,
            &now_rfc,
        ));
        if depth != "0" {
            let items = deduplicate_dav_names(
                state
                    .db
                    .list_transfers_cursor_opts(Some(dir), None, None, 300, 0, Some(false), None, false)
                    .unwrap_or_default(),
            );
            for (dav_name, item) in items {
                let href = encode_dav_href(&[folder, &dav_name], false);
                entries.push_str(&xml_file_entry(&href, &dav_name, &item));
            }
        }
        return multistatus_xml(wrap_multistatus(&entries));
    }

    // Case 3: Specific file inside /dav/来自电脑/<name> or /dav/发往电脑/<name> or /dav/<name>
    if let Some((dav_name, item)) = resolve_dav_item(state, segments) {
        let href = encode_dav_href(segments, false);
        let entry = xml_file_entry(&href, &dav_name, &item);
        return multistatus_xml(wrap_multistatus(&entry));
    }

    StatusCode::NOT_FOUND.into_response()
}

async fn handle_get_or_head(
    state: &AppState,
    headers: &HeaderMap,
    segments: &[&str],
    device: Option<DeviceRecord>,
    head_only: bool,
) -> Response {
    if segments.is_empty() || (segments.len() == 1 && (segments[0] == FOLDER_OUTBOX || segments[0] == FOLDER_INBOX)) {
        return (StatusCode::OK, "AirBridge WebDAV Ready").into_response();
    }

    let Some((dav_name, item)) = resolve_dav_item(state, segments) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    match stream_file_response_checked(
        Path::new(&item.stored_path),
        &dav_name,
        &item.mime_type,
        headers,
        false,
        head_only,
        Some(item.size_bytes.max(0) as u64),
    )
    .await
    {
        Ok(resp) => {
            if !head_only && device.is_some() && item.direction == "outbound" && item.acknowledged_at.is_none() {
                let _ = state.db.acknowledge_outbound_snapshot_emitting(
                    &item.id,
                    &item.sha256,
                    &item.created_at,
                    Some(&state.events),
                );
            }
            resp
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn handle_put(
    state: &AppState,
    headers: &HeaderMap,
    segments: &[&str],
    device: Option<DeviceRecord>,
    req: Request<Body>,
) -> Response {
    let Some(&file_name) = segments.last() else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    if is_apple_noise_file(file_name) {
        return StatusCode::CREATED.into_response();
    }

    // Handle iOS Files.app initial 0-byte reservation PUT gracefully and enforce explicit Content-Length
    let mut expected_size = None;
    if let Some(cl) = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()) {
        let trimmed = cl.trim();
        if trimmed == "0" {
            return StatusCode::CREATED.into_response();
        }
        match trimmed.parse::<u64>() {
            Ok(sz) => expected_size = Some(sz),
            Err(_) => return (StatusCode::BAD_REQUEST, "Invalid Content-Length").into_response(),
        }
    }

    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    let data_stream = req
        .into_body()
        .into_data_stream()
        .map(|res| res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e)));
    let reader = StreamReader::new(data_stream);

    match state
        .engine
        .ingest_stream_typed(
            reader,
            IngestMeta {
                requested_id: None,
                direction: "inbound".into(),
                original_name: Some(file_name.to_string()),
                content_type_hint: ct,
                expected_sha256: None,
                expected_size,
                device,
                channel: "webdav".into(),
                preview_bytes: None,
            },
        )
        .await
    {
        Ok(_) => StatusCode::CREATED.into_response(),
        Err(IngestError::EmptyPayload(_)) => StatusCode::CREATED.into_response(),
        Err(IngestError::SizeMismatch { .. } | IngestError::Sha256Mismatch) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "Incomplete WebDAV upload").into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn handle_delete(state: &AppState, segments: &[&str]) -> Response {
    if let Some(last) = segments.last() {
        if is_apple_noise_file(last) {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
    if let Some((_, item)) = resolve_dav_item(state, segments) {
        if let Ok(true) = state
            .engine
            .delete_single_transfer(&item.id, Some((&item.sha256, &item.created_at)))
            .await
        {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
    StatusCode::NOT_FOUND.into_response()
}

fn resolve_dav_item(state: &AppState, segments: &[&str]) -> Option<(String, TransferItem)> {
    let (dir_filter, target_name) = match segments {
        [folder, name] if *folder == FOLDER_OUTBOX => (Some("outbound"), *name),
        [folder, name] if *folder == FOLDER_INBOX => (Some("inbound"), *name),
        [name] => (None, *name),
        _ => return None,
    };

    let items = deduplicate_dav_names(
        state
            .db
            .list_transfers_cursor_opts(dir_filter, None, None, 300, 0, Some(false), None, false)
            .ok()?,
    );
    items.into_iter().find(|(n, _)| n == target_name)
}

fn deduplicate_dav_names(items: Vec<TransferItem>) -> Vec<(String, TransferItem)> {
    let mut used = std::collections::HashSet::new();
    let mut result = Vec::with_capacity(items.len());
    for item in items {
        let base = &item.name;
        let mut candidate = base.clone();
        let mut idx = 2u32;
        while used.contains(&candidate) {
            let stem = Path::new(base)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            let ext = Path::new(base).extension().and_then(|s| s.to_str());
            candidate = match ext {
                Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
                _ => format!("{stem} ({idx})"),
            };
            idx += 1;
        }
        used.insert(candidate.clone());
        result.push((candidate, item));
    }
    result
}

fn encode_dav_href(segments: &[&str], trailing_slash: bool) -> String {
    let mut out = String::from("/dav");
    for seg in segments {
        out.push('/');
        out.push_str(&utf8_percent_encode(seg, PATH_SEGMENT_ENCODE).to_string());
    }
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn wrap_multistatus(inner: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
{inner}</D:multistatus>"#
    )
}

fn multistatus_xml(xml: String) -> Response {
    (
        StatusCode::MULTI_STATUS,
        [
            (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
            ("DAV".parse().unwrap(), "1, 2"),
        ],
        xml,
    )
        .into_response()
}

fn xml_collection_entry(href: &str, display_name: &str, rfc2822_date: &str) -> String {
    let name_esc = escape(display_name);
    format!(
        r#"  <D:response>
    <D:href>{href}</D:href>
    <D:propstat>
      <D:prop>
        <D:displayname>{name_esc}</D:displayname>
        <D:resourcetype><D:collection/></D:resourcetype>
        <D:getlastmodified>{rfc2822_date}</D:getlastmodified>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
"#
    )
}

fn xml_file_entry(href: &str, display_name: &str, item: &TransferItem) -> String {
    let name_esc = escape(display_name);
    let mime_esc = escape(&item.mime_type);
    let rfc_date = DateTime::parse_from_rfc3339(&item.created_at)
        .map(|dt| dt.with_timezone(&Utc).to_rfc2822())
        .unwrap_or_else(|_| Utc::now().to_rfc2822());
    let etag = format!("\"{}-{}\"", &item.sha256[..16], item.size_bytes);
    format!(
        r#"  <D:response>
    <D:href>{href}</D:href>
    <D:propstat>
      <D:prop>
        <D:displayname>{name_esc}</D:displayname>
        <D:resourcetype/>
        <D:getcontentlength>{}</D:getcontentlength>
        <D:getcontenttype>{mime_esc}</D:getcontenttype>
        <D:getetag>{etag}</D:getetag>
        <D:getlastmodified>{rfc_date}</D:getlastmodified>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
"#,
        item.size_bytes
    )
}
