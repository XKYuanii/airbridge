use airbridge::db::{sha256_hex, Database};
use airbridge::server::{AppState, ServerController};
use airbridge::transfer::{is_heif_magic, sanitize_filename, TransferEngine};
use base64::Engine as _;
use image::{ImageBuffer, Rgba};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;

struct HarnessInner {
    base_url: String,
    instance_token: String,
    temp_root: PathBuf,
    save_dir: PathBuf,
    db: Arc<Database>,
    engine: Arc<TransferEngine>,
    controller: Arc<ServerController>,
    client: reqwest::Client,
    server_stop_tx: Option<std::sync::mpsc::Sender<()>>,
    server_thread: Option<std::thread::JoinHandle<()>>,
}

struct TestHarness(Option<HarnessInner>);

impl std::ops::Deref for TestHarness {
    type Target = HarnessInner;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("TestHarness inner alive")
    }
}

impl TestHarness {
    async fn start() -> Self {
        Self::start_custom(true, None).await
    }

    async fn start_custom(
        auto_save_files: bool,
        asset_lookup: Option<airbridge::server::AssetLookup>,
    ) -> Self {
        Self::start_with_writer(auto_save_files, asset_lookup, None).await
    }

    async fn start_with_writer(
        auto_save_files: bool,
        asset_lookup: Option<airbridge::server::AssetLookup>,
        clipboard_writer: Option<airbridge::server::ClipboardWriter>,
    ) -> Self {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("airbridge-test-{}", Uuid::new_v4()));
        let data_dir = temp_root.join("data");
        let save_dir = temp_root.join("saved");
        std::fs::create_dir_all(&save_dir).unwrap();

        let db = Arc::new(Database::open(&data_dir, &save_dir).unwrap());
        let mut s = db.get_settings().unwrap();
        s.listen_lan = false; // bind 127.0.0.1 ephemeral port for clean isolated test
        s.port = 0;
        s.capsule_banner = false;
        s.auto_clipboard = false;
        s.auto_save_files = auto_save_files;
        db.save_settings(&s).unwrap();

        let (events_tx, _) = broadcast::channel(64);
        let engine = Arc::new(TransferEngine::new(db.clone(), events_tx.clone(), None));
        let controller = Arc::new(ServerController::new());
        let instance_token = Uuid::new_v4().to_string();

        let logger = Arc::new(airbridge::reqlog::RequestLogger::new(&data_dir));
        let state = AppState {
            db: db.clone(),
            engine: engine.clone(),
            events: events_tx,
            instance_token: instance_token.clone(),
            mdns_host: "test-pc.local".into(),
            frontend_dist: None,
            asset_lookup,
            clipboard_writer,
            controller: controller.clone(),
            logger,
        };

        // Run listener & HTTP connection tasks on a dedicated runtime thread so `Drop` joins and drops
        // every server task & open SQLite/log handle deterministically BEFORE deleting `temp_root`!
        let (port_tx, port_rx) = std::sync::mpsc::channel::<u16>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let ctrl_bg = controller.clone();
        let server_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test server runtime");
            rt.block_on(async move {
                let p = ctrl_bg.start_or_reload(state, false, 0).await.unwrap();
                let _ = port_tx.send(p);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = stop_rx.recv();
                })
                .await;
                ctrl_bg.stop_now();
            });
            rt.shutdown_timeout(std::time::Duration::from_millis(50));
        });
        let port = port_rx.recv().expect("test server bound port");

        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap();

        Self(Some(HarnessInner {
            base_url: format!("http://127.0.0.1:{port}"),
            instance_token,
            temp_root,
            save_dir,
            db,
            engine,
            controller,
            client,
            server_stop_tx: Some(stop_tx),
            server_thread: Some(server_thread),
        }))
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        let Some(mut inner) = self.0.take() else {
            return;
        };
        let temp_root = inner.temp_root.clone();
        if let Some(tx) = inner.server_stop_tx.take() {
            let _ = tx.send(());
        }
        inner.controller.stop_now();
        if let Some(th) = inner.server_thread.take() {
            let _ = th.join();
        }
        inner.engine.abort_background_tasks();
        drop(inner);

        let mut last_err = None;
        for _ in 0..20 {
            match std::fs::remove_dir_all(&temp_root) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        if let Some(err) = last_err {
            eprintln!(
                "[TestHarness] failed to clean up temporary directory {}: {err}",
                temp_root.display()
            );
            if !std::thread::panicking() {
                panic!(
                    "TestHarness leaked temporary directory {}: {err}",
                    temp_root.display()
                );
            }
        }
    }
}

fn synthetic_heic_bytes() -> Vec<u8> {
    // Valid ISO BMFF ftyp box with major brand 'heic' + payload
    let mut out = Vec::new();
    out.extend_from_slice(&24u32.to_be_bytes());
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(b"heic");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"mif1heic");
    out.extend_from_slice(b"SYNTHETIC_HEIC_IMAGE_PAYLOAD_DATA_1234567890");
    out
}

fn synthetic_png_bytes(w: u32, h: u32) -> Vec<u8> {
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(w, h, |x, y| {
        Rgba([(x * 12 % 255) as u8, (y * 12 % 255) as u8, 180, 255])
    });
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .unwrap();
    buf
}

#[test]
fn unit_heif_detection_and_filename_sanitization() {
    let heic = synthetic_heic_bytes();
    assert!(is_heif_magic(&heic));
    assert!(!is_heif_magic(b"\x89PNG\r\n\x1a\n1234567890"));

    assert_eq!(sanitize_filename("../../evil:name?.png", "IMG", "png"), "evil_name_.png");
    assert_eq!(sanitize_filename("CON.txt", "DOC", "txt"), "_CON.txt");
    assert_eq!(sanitize_filename("   ", "IMG_1", "heic"), "IMG_1.heic");
}

#[tokio::test]
async fn e2e_pairing_quick_send_idempotency_heic_preview_and_revocation() {
    let h = TestHarness::start().await;

    // 1. Create device via local admin API
    let create_res: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "测试的 iPhone 16 Pro" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let device_id = create_res["device"]["device_id"].as_str().unwrap().to_string();
    let long_token = create_res["token"].as_str().unwrap().to_string();
    let pair_code = create_res["pairing_code"].as_str().unwrap().to_string();
    assert_eq!(pair_code.len(), 6);

    // 2. Redeem 6-digit pairing code (simulating Mobile PWA scan)
    let ex_res = h
        .client
        .post(format!("{}/api/devices/exchange", h.base_url))
        .json(&serde_json::json!({ "code": pair_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex_res.status(), 200);
    let ex_json: serde_json::Value = ex_res.json().await.unwrap();
    let pwa_token = ex_json["token"].as_str().unwrap().to_string();

    // Camera preview and Safari receive independent sessions inside the grace window.
    let replay_code = h
        .client
        .post(format!("{}/api/devices/exchange", h.base_url))
        .json(&serde_json::json!({ "code": pair_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_code.status(), 200);
    let safari: serde_json::Value = replay_code.json().await.unwrap();
    assert!(safari["token"].as_str().unwrap().starts_with("abs_"));
    assert_ne!(safari["token"], pwa_token);

    // 3. Test 2-step Shortcut Raw Stream Send (HEIC raw bytes + UTF-8 X-File-Name)
    let heic_bytes = synthetic_heic_bytes();
    let raw_send = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &long_token)
        .header("Content-Type", "application/octet-stream")
        .header("X-File-Name", "%E6%B5%B7%E8%BE%B9%E5%8E%9F%E5%9B%BE.HEIC")
        .header("X-Transfer-Id", "shortcut-item-001")
        .header("X-Expected-Sha256", sha256_hex(&heic_bytes))
        .body(heic_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(raw_send.status(), 201);
    let raw_json: serde_json::Value = raw_send.json().await.unwrap();
    assert_eq!(raw_json["item"]["name"], "海边原图.HEIC");
    assert_eq!(raw_json["item"]["kind"], "image");
    assert_eq!(raw_json["item"]["mime_type"], "image/heic");
    assert!(h.save_dir.join("海边原图.HEIC").is_file());

    // Idempotent retry with exact same transfer_id and bytes -> 200 OK (replayed = true)
    let retry_same = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &long_token)
        .header("X-Transfer-Id", "shortcut-item-001")
        .body(heic_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(retry_same.status(), 200);

    // Conflicting payload under same transfer_id -> 409 Conflict
    let conflict = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &long_token)
        .header("X-Transfer-Id", "shortcut-item-001")
        .body(b"different-bytes".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);

    // 4. Test PNG upload + HTTP 206 Partial Content Range streaming
    let png = synthetic_png_bytes(64, 48);
    let png_res: serde_json::Value = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &pwa_token)
        .header("X-File-Name", "screenshot.png")
        .body(png.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let png_id = png_res["item"]["id"].as_str().unwrap();
    assert_eq!(png_res["item"]["has_preview"], true);
    assert_eq!(png_res["item"]["image_width"], 64);
    assert_eq!(png_res["item"]["image_height"], 48);

    let range_resp = h
        .client
        .get(format!("{}/api/transfers/{png_id}/raw", h.base_url))
        .header("X-Device-Token", &pwa_token)
        .header("Range", "bytes=0-7")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), 206);
    assert_eq!(range_resp.bytes().await.unwrap().as_ref(), b"\x89PNG\r\n\x1a\n");

    // 5. Revoke device -> both primary Shortcut token and redeemed PWA token immediately return 401
    let rev = h
        .client
        .delete(format!("{}/api/devices/{device_id}", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), 200);

    for tok in [&long_token, &pwa_token] {
        let blocked = h
            .client
            .get(format!("{}/api/session", h.base_url))
            .header("X-Device-Token", tok)
            .send()
            .await
            .unwrap();
        assert_eq!(blocked.status(), 401);
    }
}

#[tokio::test]
async fn e2e_outbound_quick_pull_and_ios_webdav_protocol() {
    let h = TestHarness::start().await;

    let create_res: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "iPhone WebDAV" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = create_res["token"].as_str().unwrap().to_string();
    let basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("airbridge:{token}"))
    );

    // 1. Empty quick-pull returns 204 No Content
    let empty_pull = h
        .client
        .get(format!("{}/api/quick-pull", h.base_url))
        .header("X-Device-Token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(empty_pull.status(), 204);

    // 2. Desktop sends outbound text to iPhone
    let out_item: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({
            "text": "https://apple.com/cn",
            "direction": "outbound",
            "title": "苹果官网链接.txt"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let out_id = out_item["id"].as_str().unwrap();

    // 3. WebDAV PROPFIND /dav/来自电脑/ lists the outbound file
    let propfind_method = reqwest::Method::from_bytes(b"PROPFIND").unwrap();
    let dav_list = h
        .client
        .request(propfind_method.clone(), format!("{}/dav/%E6%9D%A5%E8%87%AA%E7%94%B5%E8%84%91/", h.base_url))
        .header("Authorization", &basic)
        .header("Depth", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(dav_list.status().as_u16(), 207);
    let xml = dav_list.text().await.unwrap();
    assert!(xml.contains("苹果官网链接.txt"));

    // 4. Simulate iOS Files.app upload sequence: LOCK -> 0-byte PUT -> real PUT -> AppleDouble ._ file
    let lock_method = reqwest::Method::from_bytes(b"LOCK").unwrap();
    let lock_res = h
        .client
        .request(lock_method, format!("{}/dav/%E5%8F%91%E5%BE%80%E7%94%B5%E8%84%91/notes.md", h.base_url))
        .header("Authorization", &basic)
        .send()
        .await
        .unwrap();
    assert_eq!(lock_res.status(), 200);

    let zero_put = h
        .client
        .put(format!("{}/dav/%E5%8F%91%E5%BE%80%E7%94%B5%E8%84%91/notes.md", h.base_url))
        .header("Authorization", &basic)
        .header("Content-Length", "0")
        .body(Vec::<u8>::new())
        .send()
        .await
        .unwrap();
    assert_eq!(zero_put.status(), 201);

    let real_put = h
        .client
        .put(format!("{}/dav/%E5%8F%91%E5%BE%80%E7%94%B5%E8%84%91/notes.md", h.base_url))
        .header("Authorization", &basic)
        .body("# 来自 iOS 文件 App 的笔记\n测试通过！".as_bytes().to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(real_put.status(), 201);

    let apple_double = h
        .client
        .put(format!("{}/dav/%E5%8F%91%E5%BE%80%E7%94%B5%E8%84%91/._notes.md", h.base_url))
        .header("Authorization", &basic)
        .body(vec![0, 5, 22, 7])
        .send()
        .await
        .unwrap();
    assert_eq!(apple_double.status(), 201);

    // Verify only real `notes.md` entered Inbox (no `._notes.md` or 0-byte noise!)
    let inbox: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?direction=inbound", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["name"], "notes.md");
    assert_eq!(inbox[0]["channel"], "webdav");

    // 5. Shortcut quick-pull retrieves outbound item and auto-acknowledges it
    let pulled = h
        .client
        .get(format!("{}/api/quick-pull", h.base_url))
        .header("X-Device-Token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(pulled.status(), 200);
    assert_eq!(pulled.headers().get("X-AirBridge-Id").unwrap(), out_id);
    assert_eq!(pulled.text().await.unwrap(), "https://apple.com/cn");

    // Subsequent quick-pull returns 204 since item is now acknowledged
    let pulled_again = h
        .client
        .get(format!("{}/api/quick-pull", h.base_url))
        .header("X-Device-Token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(pulled_again.status(), 204);
}

#[tokio::test]
async fn e2e_ios_nsurlsession_multipart_quirks_and_requests_log() {
    let h = TestHarness::start().await;

    let create_res: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "iPhone Shortcuts" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = create_res["token"].as_str().unwrap().to_string();

    // 1. Test RFC 5987 `filename*=UTF-8''...` + arbitrary field name `Files` + invisible whitespace in token!
    let boundary = "Boundary-iOS-Shortcuts-998877";
    let body_rfc5987 = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"Files\"; filename*=UTF-8''%E6%B5%8B%E8%AF%95%E7%AE%80%E5%8E%86.pdf\r\nContent-Type: application/pdf\r\n\r\n%PDF-1.4 mock content\r\n--{boundary}--\r\n"
    );
    let r1 = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header(
            "X-Device-Token",
            reqwest::header::HeaderValue::from_bytes(format!("  {token}\u{200b}\t ").as_bytes()).unwrap(),
        )
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(body_rfc5987.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 201);
    let j1: serde_json::Value = r1.json().await.unwrap();
    assert_eq!(j1["item"]["name"], "测试简历.pdf");
    assert_eq!(j1["item"]["kind"], "pdf");

    // 2. Test clipboard plain text sent inside `files` form field without `filename`!
    let body_clip = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n来自快捷指令剪贴板的测试文字\r\n--{boundary}--\r\n"
    );
    let r2 = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(body_clip.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 201);
    let j2: serde_json::Value = r2.json().await.unwrap();
    assert_eq!(j2["item"]["kind"], "text");
    assert_eq!(j2["item"]["text_preview"], "来自快捷指令剪贴板的测试文字");

    // 3. Test quick-pull 401 returns 0-byte body (so Shortcut `If File Size > 0` never saves error JSON)
    let unauth_pull = h
        .client
        .get(format!("{}/api/quick-pull", h.base_url))
        .header("X-Forwarded-For", "192.168.1.55")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_pull.status(), 401);
    assert_eq!(unauth_pull.bytes().await.unwrap().len(), 0);

    // 4. Test quick-pull newest-first order + ?token= query auth + preserved `.pdf` extension in Content-Disposition
    h.client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "text": "older", "direction": "outbound", "title": "旧文本.txt" }))
        .send()
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "text": "newest-doc", "direction": "outbound", "title": "最新报告.pdf" }))
        .send()
        .await
        .unwrap();

    let pull_newest = h
        .client
        .get(format!("{}/api/quick-pull?token={token}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(pull_newest.status(), 200);
    let cd = pull_newest
        .headers()
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(cd.contains(".pdf") && !cd.contains("%2Epdf"), "Content-Disposition was: {cd}");
    assert_eq!(pull_newest.text().await.unwrap(), "newest-doc");

    // 5. Verify requests.log captured detailed diagnostics on disk
    let log_text = std::fs::read_to_string(h.temp_root.join("data").join("requests.log")).unwrap();
    assert!(log_text.contains("[QUICK-SEND]"));
    assert!(log_text.contains("[MULTIPART PART #1]"));
    assert!(log_text.contains("[QUICK-PULL 200]"));
}

#[tokio::test]
async fn e2e_clipboard_shortcut_requires_permission_and_skips_inbox() {
    // Never touch the real desktop clipboard in a test.
    let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = writes.clone();
    let writer: airbridge::server::ClipboardWriter = Arc::new(move |text, _| {
        if text == "simulate busy" {
            return Err("busy".to_string());
        }
        observed.lock().unwrap().push(text.to_owned());
        Ok(())
    });
    let h = TestHarness::start_with_writer(true, None, Some(writer)).await;
    let (dev, _) = h.db.create_device("Test phone").unwrap();
    let token = h.db.issue_shortcut_token(&dev.device_id).unwrap();
    let url = format!("{}/api/s/{token}/clipboard", h.base_url);
    let input = "   复制测试 🌉\nhttps://example.org/a?x=2&b=3\n  code\t ";
    let send = |s: &str| h.client.post(&url).json(&serde_json::json!({ "text": s }));
    assert_eq!(send(input).send().await.unwrap().status(), 403);
    let mut settings = h.db.get_settings().unwrap();
    settings.auto_clipboard = true;
    h.db.save_settings(&settings).unwrap();

    assert_eq!(h.client.get(&url).send().await.unwrap().status(), 405);
    assert_eq!(h.client.post(&url).body("not JSON").send().await.unwrap().status(), 415);
    assert_eq!(h.client.post(&url).json(&serde_json::json!({"text": 123})).send().await.unwrap().status(), 400);
    for invalid in [" \n", "a\0b"] {
        assert_eq!(send(invalid).send().await.unwrap().status(), 422);
    }
    assert_eq!(send(&"x".repeat(1024 * 1024)).send().await.unwrap().status(), 413);
    assert_eq!(send("simulate busy").send().await.unwrap().status(), 503);
    assert!(writes.lock().unwrap().is_empty());
    for _ in 0..2 {
        let response = send(input).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.json::<serde_json::Value>().await.unwrap(), serde_json::json!({"copied": true}));
    }
    h.db.revoke_device(&dev.device_id).unwrap();
    assert_eq!(send(input).send().await.unwrap().status(), 401);
    assert_eq!(*writes.lock().unwrap(), [input, input]);
    assert!(h.db.list_transfers(None, None, None, 1, None).unwrap().is_empty());
    let log = std::fs::read_to_string(h.temp_root.join("data/requests.log")).unwrap();
    assert!(log.contains("/api/s/***/clipboard"));
    assert!(!log.contains(&token) && !log.contains("example.org"));
}

#[tokio::test]
async fn e2e_zero_header_shortcuts_pairing_grace_full_text_and_batch_archive() {
    let h = TestHarness::start().await;

    // 1. Create device & verify 90s pairing code grace reuse (Camera preview + Safari redeem)
    let created: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "iPhone Pro" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device_id = created["device"]["device_id"].as_str().unwrap().to_string();
    let code = created["pairing_code"].as_str().unwrap().to_string();

    let ex1 = h
        .client
        .post(format!("{}/api/devices/exchange", h.base_url))
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex1.status(), 200);

    let ex2 = h
        .client
        .post(format!("{}/api/devices/exchange", h.base_url))
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex2.status(), 200, "second exchange within 90s grace window must succeed");
    let ex2_json: serde_json::Value = ex2.json().await.unwrap();
    let browser_token = ex2_json["token"].as_str().unwrap().to_string();

    // 2. Mobile /api/shortcuts/my-urls & Desktop /api/devices/:id/shortcut-token
    let my_urls: serde_json::Value = h
        .client
        .get(format!("{}/api/shortcuts/my-urls", h.base_url))
        .header("X-Device-Token", &browser_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(my_urls["send_url"].as_str().unwrap().contains(&browser_token));
    assert!(my_urls["clipboard_url"].as_str().unwrap().ends_with(&format!("/api/s/{browser_token}/clipboard")));

    let issued: serde_json::Value = h
        .client
        .post(format!("{}/api/devices/{device_id}/shortcut-token", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sc_token = issued["token"].as_str().unwrap().to_string();
    assert!(sc_token.starts_with("ab_sc_"));
    assert!(issued["clipboard_url"].as_str().unwrap().ends_with(&format!("/api/s/{sc_token}/clipboard")));

    // 3. Zero-header POST /api/s/:token/send with raw file body AND raw clipboard text
    let send_raw_pdf = h
        .client
        .post(format!("{}/api/s/{sc_token}/send", h.base_url))
        .header("Content-Type", "application/pdf")
        .body(b"%PDF-1.7 zero-header pdf body".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(send_raw_pdf.status(), 201);
    let pdf_item: serde_json::Value = send_raw_pdf.json().await.unwrap();
    let pdf_id = pdf_item["item"]["id"].as_str().unwrap().to_string();
    assert_eq!(pdf_item["item"]["kind"], "pdf");

    let send_raw_clip = h
        .client
        .post(format!("{}/api/s/{sc_token}/send", h.base_url))
        .header("Content-Type", "application/octet-stream")
        .body("来自免Header快捷指令剪贴板的长链接 https://developer.apple.com".as_bytes().to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(send_raw_clip.status(), 201);
    let clip_item: serde_json::Value = send_raw_clip.json().await.unwrap();
    assert_eq!(clip_item["item"]["kind"], "text");
    assert_eq!(
        clip_item["item"]["text_content"],
        "来自免Header快捷指令剪贴板的长链接 https://developer.apple.com"
    );

    // 4. Outbound long text (> 500 chars) preserves full text_content + zero-header GET /api/s/:token/pull
    let long_paragraph = "苹果级桌面互传体验测试段落_".repeat(45);
    assert!(long_paragraph.chars().count() > 500);
    let out_text: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "text": long_paragraph, "direction": "outbound" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let out_id = out_text["id"].as_str().unwrap().to_string();
    assert_eq!(out_text["text_content"], long_paragraph);
    let out_mirror_path = std::path::PathBuf::from(
        out_text["exported_path"].as_str().expect("outbound item should mirror to save_dir/发往手机"),
    );
    assert!(out_mirror_path.exists(), "outbound LAN mirror file must exist on disk");
    assert_eq!(
        out_mirror_path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()),
        Some("发往手机")
    );

    // Editing a mirror copy must NEVER mutate AirBridge's immutable blob store!
    let orig_bytes = std::fs::read(&out_mirror_path).unwrap();
    std::fs::write(&out_mirror_path, b"mutated over SMB").unwrap();
    let raw_check = h
        .client
        .get(format!("{}/api/transfers/{out_id}/raw", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(raw_check, long_paragraph, "editing SMB mirror must not corrupt blob");
    // Restore original size so archive cleanup recognizes it as unmodified AirBridge mirror
    std::fs::write(&out_mirror_path, &orig_bytes).unwrap();

    let out_list: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?direction=outbound", h.base_url))
        .header("X-Device-Token", &browser_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(out_list[0]["text_content"], long_paragraph);

    let pulled = h
        .client
        .get(format!("{}/api/s/{sc_token}/pull", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(pulled.status(), 200);
    assert_eq!(pulled.text().await.unwrap(), long_paragraph);

    // Verify requests.log masked sc_token in URI
    let log_text = std::fs::read_to_string(h.temp_root.join("data").join("requests.log")).unwrap();
    assert!(log_text.contains("/api/s/***/send"));
    assert!(!log_text.contains(&sc_token), "raw shortcut token must never appear in requests.log");

    // 5. Batch archive, archive_completed, unarchive, and batch delete
    let arch_res: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/batch", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "action": "archive", "ids": [pdf_id] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(arch_res["changed"], 1);

    let archived_list: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?archived=1", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(archived_list.len(), 1);
    assert_eq!(archived_list[0]["id"], pdf_id);

    // archive_completed sweeps remaining inbound + acknowledged outbound items
    let sweep_res: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/batch", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "action": "archive_completed" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sweep_res["changed"], 2);
    assert!(
        !out_mirror_path.exists(),
        "outbound LAN mirror file must be cleaned up when archived"
    );

    let active_after_sweep: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?archived=0", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active_after_sweep.len(), 0);

    // Unarchive outbound item -> must recreate mirror in save_dir/发往手机 and populate exported_path!
    let unarch_item: serde_json::Value = h
        .client
        .patch(format!("{}/api/transfers/{out_id}", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "archived": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let restored_mirror = std::path::PathBuf::from(
        unarch_item["exported_path"].as_str().expect("unarchive must restore outbound mirror"),
    );
    assert!(restored_mirror.exists(), "restored outbound mirror must exist on disk");

    // Changing save_dir migrates active outbound mirror to new_save_dir/发往手机 and cleans old mirror!
    let mut cfg: serde_json::Value = h
        .client
        .get(format!("{}/api/settings", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_save_root = h.temp_root.join("new_save_dir");
    cfg["save_dir"] = serde_json::Value::String(new_save_root.to_string_lossy().into_owned());
    let _: serde_json::Value = h
        .client
        .put(format!("{}/api/settings", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&cfg)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!restored_mirror.exists(), "old save_dir mirror should be cleaned after migration");
    let after_mig: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?direction=outbound&archived=0", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let migrated_path = std::path::PathBuf::from(after_mig[0]["exported_path"].as_str().unwrap());
    assert!(migrated_path.exists());
    assert!(migrated_path.starts_with(&new_save_root));

    // Mobile logout revokes browser session token while keeping shortcut token working!
    let logout_res = h
        .client
        .post(format!("{}/api/logout", h.base_url))
        .header("X-Device-Token", &browser_token)
        .send()
        .await
        .unwrap();
    assert_eq!(logout_res.status(), 200);
    let sess_after = h
        .client
        .get(format!("{}/api/session", h.base_url))
        .header("Cookie", format!("airbridge_session={browser_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(sess_after.status(), 401);

    let del_res: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/batch", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "action": "delete", "ids": [pdf_id, out_id] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_res["changed"], 2);
}

#[tokio::test]
async fn e2e_mirror_same_size_edit_protection_and_505_item_migration() {
    let h = TestHarness::start().await;

    // 1. Same-byte-length user edit in SMB mirror MUST NOT be deleted on archive!
    let created: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "text": "ABCDEFGH_12345678", "direction": "outbound", "title": "equal-len-test.txt" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tid = created["id"].as_str().unwrap().to_string();
    let mirror = PathBuf::from(created["exported_path"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(&mirror).unwrap(), "ABCDEFGH_12345678");

    // Overwrite in-place with DIFFERENT content of the EXACT SAME byte length (17 bytes)!
    std::fs::write(&mirror, "ZZZZZZZZ_87654321").unwrap();
    assert_eq!(std::fs::metadata(&mirror).unwrap().len(), 17);

    let _: serde_json::Value = h
        .client
        .patch(format!("{}/api/transfers/{tid}", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "archived": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert!(
        mirror.exists(),
        "same-size user-edited file in shared folder must be preserved on archive!"
    );
    assert_eq!(std::fs::read_to_string(&mirror).unwrap(), "ZZZZZZZZ_87654321");

    // 2. Unbounded migration (> 500 active outbound items) + offset pagination
    let db = Database::open(&h.temp_root.join("data"), &h.save_dir).unwrap();
    let blob_dir = h.temp_root.join("data").join("blobs").join("aa");
    std::fs::create_dir_all(&blob_dir).unwrap();
    let sample_blob = blob_dir.join("sample.txt");
    std::fs::write(&sample_blob, b"payload-for-505").unwrap();
    let sample_sha = sha256_hex(b"payload-for-505");

    for idx in 0..505 {
        let item = airbridge::models::TransferItem {
            id: format!("bulk-{idx:04}"),
            direction: "outbound".into(),
            kind: "text".into(),
            name: format!("bulk_{idx:04}.txt"),
            mime_type: "text/plain; charset=utf-8".into(),
            size_bytes: 15,
            sha256: sample_sha.clone(),
            stored_path: sample_blob.to_string_lossy().into_owned(),
            exported_path: None,
            has_preview: false,
            text_preview: Some("payload-for-505".into()),
            text_content: None,
            image_width: None,
            image_height: None,
            device_id: None,
            device_name: None,
            channel: "desktop".into(),
            acknowledged_at: None,
            archived_at: None,
            pinned: false,
            rotation_deg: 0,
            created_at: format!("2026-12-04T00:00:{:02}.{:03}Z", idx / 10, idx % 1000),
        };
        db.insert_transfer(&item).unwrap();
    }
    drop(db);

    let migrated_root = h.temp_root.join("migrated_505");
    let patch_res = h
        .client
        .patch(format!("{}/api/settings", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "save_dir": migrated_root.to_string_lossy() }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), 200);

    let outbox_entries = std::fs::read_dir(migrated_root.join("发往手机"))
        .unwrap()
        .count();
    assert_eq!(outbox_entries, 505, "all 505 active outbound items must migrate without 500-item cap!");

    let page2: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?direction=outbound&limit=200&offset=400", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page2.len(), 105);
}

#[tokio::test]
async fn e2e_v4_legacy_queue_preservation_and_server_cursor_search() {
    let h = TestHarness::start().await;

    // 1. Legacy v2 pending_mirror_deletes row (NULL expected_sha256 & NULL expected_file_id) MUST NOT delete user file on startup!
    let outbox_dir = h.save_dir.join("发往手机");
    std::fs::create_dir_all(&outbox_dir).unwrap();
    let legacy_file = outbox_dir.join("legacy-v2-edited.txt");
    std::fs::write(&legacy_file, "USER_EDITED_16B!").unwrap();
    {
        let conn = rusqlite::Connection::open(h.temp_root.join("data").join("airbridge.sqlite3")).unwrap();
        conn.execute(
            "INSERT INTO pending_mirror_deletes (mirror_path, expected_size, expected_sha256, expected_file_id)
             VALUES (?1, 16, NULL, NULL)",
            [legacy_file.to_string_lossy().to_string()],
        )
        .unwrap();
    }
    // Re-opening Database + flushing pending mirrors must preserve unverified legacy v2 user file
    let reopened = Database::open(&h.temp_root.join("data"), &h.save_dir).unwrap();
    reopened.flush_pending_mirrors();
    drop(reopened);
    assert!(
        legacy_file.exists(),
        "legacy v2 queue row without sha256/file_id proof must preserve user file!"
    );

    // 2. Server-side search/filter & composite cursor pagination across > 350 items (finding unique PDF at item #355)
    let blob_dir = h.temp_root.join("data").join("blobs").join("bb");
    std::fs::create_dir_all(&blob_dir).unwrap();
    let sample_blob = blob_dir.join("doc.bin");
    std::fs::write(&sample_blob, b"%PDF-1.7 deep").unwrap();
    let sample_sha = sha256_hex(b"%PDF-1.7 deep");

    {
        let db = Database::open(&h.temp_root.join("data"), &h.save_dir).unwrap();
        for idx in 0..355 {
            let is_target_pdf = idx == 0; // oldest created_at -> item #355 in DESC order!
            let item = airbridge::models::TransferItem {
                id: format!("srv-{idx:04}"),
                direction: if idx % 2 == 0 { "inbound".into() } else { "outbound".into() },
                kind: if is_target_pdf {
                    "pdf".into()
                } else if idx == 1 {
                    "code".into()
                } else {
                    "text".into()
                },
                name: if is_target_pdf {
                    "deep_needle_355.pdf".into()
                } else {
                    format!("note_{idx:04}.txt")
                },
                mime_type: "application/octet-stream".into(),
                size_bytes: 13,
                sha256: sample_sha.clone(),
                stored_path: sample_blob.to_string_lossy().into_owned(),
                exported_path: None,
                has_preview: false,
                text_preview: Some("needle-preview".into()),
                text_content: None,
                image_width: None,
                image_height: None,
                device_id: None,
                device_name: None,
                channel: "pwa".into(),
                acknowledged_at: None,
                archived_at: None,
                pinned: false,
                rotation_deg: 0,
                created_at: format!("2026-12-04T01:{:02}:{:02}.000Z", idx / 60, idx % 60),
            };
            db.insert_transfer(&item).unwrap();
        }
    }

    let st: serde_json::Value = h
        .client
        .get(format!("{}/api/status", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["active_total_count"], 355);

    // Querying kind=pdf finds the needle even though it's #355 globally!
    let pdfs: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?kind=pdf&limit=350", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pdfs.len(), 1);
    assert_eq!(pdfs[0]["name"], "deep_needle_355.pdf");

    // Composite cursor pagination fetches tail cleanly even if a new item is inserted mid-browse!
    let p1: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?limit=350", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p1.len(), 350);
    let last = p1.last().unwrap();

    // Insert a brand-new item at top while user is on page 1
    let _ = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "text": "mid-pagination insert", "direction": "inbound" }))
        .send()
        .await
        .unwrap();

    let p2: Vec<serde_json::Value> = h
        .client
        .get(format!(
            "{}/api/transfers?limit=350&after_pinned={}&after_created={}&after_id={}",
            h.base_url,
            if last["pinned"].as_bool().unwrap() { 1 } else { 0 },
            last["created_at"].as_str().unwrap(),
            last["id"].as_str().unwrap()
        ))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p2.len(), 5, "cursor pagination must return exact remaining 5 items without shifting!");
    assert_eq!(p2.last().unwrap()["name"], "deep_needle_355.pdf");
}

#[tokio::test]
async fn e2e_v5_post_publish_rollback_preserves_user_edits_and_honest_ack() {
    let h = TestHarness::start().await;

    // 1. Direct GET /api/transfers/:id + lightweight summary=1 mode
    let created: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({
            "text": "0123456789ABCDEF", // 16 bytes
            "direction": "outbound",
            "title": "v5_target_doc.txt"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tid = created["id"].as_str().unwrap().to_string();

    let summary_list: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?summary=1&limit=10", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(summary_list.len(), 1);
    assert!(
        summary_list[0]["text_content"].is_null(),
        "summary=1 must omit full text_content disk hydration!"
    );
    assert_eq!(summary_list[0]["text_preview"], "0123456789ABCDEF");

    let by_id: serde_json::Value = h
        .client
        .get(format!("{}/api/transfers/{tid}", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_id["id"], tid);
    assert_eq!(by_id["text_content"], "0123456789ABCDEF");

    // 2. Post-publish, pre-commit rollback race:
    //    Case A: Untouched staged outbound mirror is rolled back when save_dir generation bumps -> cleanly deleted!
    let mut base_item = h.db.get_transfer(&tid).unwrap().unwrap();
    base_item.exported_path = None;
    let alt_root_a = h.temp_root.join("rollback_root_a");
    std::fs::create_dir_all(&alt_root_a).unwrap();
    let gen_before = h.engine.current_migration_gen();
    let (pub_untouched, fid_untouched) = h
        .engine
        .export_to_explicit_root(
            std::path::Path::new(&base_item.stored_path),
            "untouched_race.txt",
            "outbound",
            &alt_root_a,
        )
        .await
        .unwrap();
    assert!(std::path::Path::new(&pub_untouched).exists());

    // Simulate directory switch happening AFTER atomic publish, BEFORE DB commit!
    h.engine.bump_migration_gen();
    let rb_res_a = h
        .engine
        .commit_or_rollback_outbound_mirror(
            &base_item,
            &alt_root_a.to_string_lossy(),
            gen_before,
            pub_untouched.clone(),
            fid_untouched,
        )
        .await;
    assert!(rb_res_a.is_none());
    assert!(
        !std::path::Path::new(&pub_untouched).exists(),
        "Untouched rolled-back mirror must be cleaned up!"
    );

    //    Case B: User edits outbound mirror IN-PLACE with SAME BYTE SIZE (16 bytes) between publish and rollback!
    let alt_root_b = h.temp_root.join("rollback_root_b");
    std::fs::create_dir_all(&alt_root_b).unwrap();
    let gen_b = h.engine.current_migration_gen();
    let (pub_edited_out, fid_edited_out) = h
        .engine
        .export_to_explicit_root(
            std::path::Path::new(&base_item.stored_path),
            "user_edited_race.txt",
            "outbound",
            &alt_root_b,
        )
        .await
        .unwrap();
    // Same exact 16-byte length, modified content!
    std::fs::write(&pub_edited_out, b"USER_EDITED_16B!").unwrap();
    h.engine.bump_migration_gen();
    let rb_res_b = h
        .engine
        .commit_or_rollback_outbound_mirror(
            &base_item,
            &alt_root_b.to_string_lossy(),
            gen_b,
            pub_edited_out.clone(),
            fid_edited_out,
        )
        .await;
    assert!(rb_res_b.is_none());
    assert_eq!(
        std::fs::read(&pub_edited_out).unwrap(),
        b"USER_EDITED_16B!",
        "Post-publish outbound rollback MUST preserve same-size user edits!"
    );

    //    Case C: Inbound export post-publish same-size edit before rollback -> ALSO preserved!
    let mut in_item = base_item.clone();
    in_item.direction = "inbound".into();
    let alt_root_c = h.temp_root.join("rollback_root_c");
    std::fs::create_dir_all(&alt_root_c).unwrap();
    let gen_c = h.engine.current_migration_gen();
    let (pub_edited_in, fid_edited_in) = h
        .engine
        .export_to_explicit_root(
            std::path::Path::new(&in_item.stored_path),
            "inbound_edited_race.txt",
            "inbound",
            &alt_root_c,
        )
        .await
        .unwrap();
    std::fs::write(&pub_edited_in, b"INBOUND_EDIT_16B").unwrap();
    h.engine.bump_migration_gen();
    let rb_res_c = h
        .engine
        .commit_or_rollback_inbound_export(
            &in_item,
            &alt_root_c.to_string_lossy(),
            gen_c,
            pub_edited_in.clone(),
            fid_edited_in,
        )
        .await;
    assert!(rb_res_c.is_none());
    assert_eq!(
        std::fs::read(&pub_edited_in).unwrap(),
        b"INBOUND_EDIT_16B",
        "Post-publish inbound rollback MUST preserve same-size user edits!"
    );

    // 3. Honest acknowledgement: if underlying blob is unreadable/missing, download & quick-pull return 404 and NEVER set acknowledged_at!
    let dev: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "TestPhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_token = dev["token"].as_str().unwrap().to_string();

    let broken: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({
            "text": "missing-blob-payload-check",
            "direction": "outbound",
            "title": "missing_blob.txt"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let broken_id = broken["id"].as_str().unwrap();
    let broken_row = h.db.get_transfer(broken_id).unwrap().unwrap();
    std::fs::remove_file(&broken_row.stored_path).unwrap();

    let raw_404 = h
        .client
        .get(format!("{}/api/transfers/{broken_id}/raw?download=1", h.base_url))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(raw_404.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(
        h.db.get_transfer(broken_id).unwrap().unwrap().acknowledged_at.is_none(),
        "Failed raw download must NOT mark item as acknowledged!"
    );

    let pull_404 = h
        .client
        .get(format!("{}/api/quick-pull", h.base_url))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(pull_404.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(
        h.db.get_transfer(broken_id).unwrap().unwrap().acknowledged_at.is_none(),
        "Failed quick-pull must NOT mark item as acknowledged!"
    );
}

#[tokio::test]
async fn e2e_embedded_asset_lookup_manifest_gzip_head_and_index_plan() {
    let raw_js = b"console.log('airbridge-gzip-asset-verified');".to_vec();
    // Deterministic RFC 1952 gzip (level=9, mtime=0) decompressing to exact `raw_js` (45 bytes)
    let valid_gz_payload: Vec<u8> = vec![
        31, 139, 8, 0, 0, 0, 0, 0, 2, 10, 75, 206, 207, 43, 206, 207, 73, 213, 203, 201, 79, 215,
        80, 79, 204, 44, 74, 42, 202, 76, 73, 79, 213, 77, 175, 202, 44, 208, 77, 44, 46, 78, 45,
        209, 45, 75, 45, 202, 76, 203, 76, 77, 81, 215, 180, 6, 0, 168, 31, 50, 4, 45, 0, 0, 0,
    ];
    let manifest_json = br#"{"name":"AirBridge","start_url":"/drop","display":"standalone"}"#.to_vec();
    let raw_js_clone = raw_js.clone();
    let gz_clone = valid_gz_payload.clone();
    let manifest_clone = manifest_json.clone();
    let lookup: airbridge::server::AssetLookup = Arc::new(move |key: &str| match key {
        "index.html" => Some((
            b"<!doctype html><html><body>INDEX_DESKTOP</body></html>".to_vec(),
            "text/html".into(),
        )),
        "drop.html" => Some((
            b"<!doctype html><html><body>DROP_MOBILE</body></html>".to_vec(),
            "text/html".into(),
        )),
        // Simulate `tauri-utils` returning `text/html` default MIME for `.webmanifest`!
        "manifest.webmanifest" => Some((manifest_clone.clone(), "text/html".into())),
        "assets/main-test.js" => Some((raw_js_clone.clone(), "text/javascript".into())),
        "assets/main-test.js.gz" => Some((gz_clone.clone(), "application/gzip".into())),
        // Simulate Tauri's SPA fallback returning `index.html` for ANY missing key (including `drop.html.gz` or `assets/missing.js`!)
        _ => Some((
            b"<!doctype html><html><body>SPA_FALLBACK_INDEX</body></html>".to_vec(),
            "text/html".into(),
        )),
    });

    let h = TestHarness::start_custom(false, Some(lookup)).await;
    let base_url = h.base_url.clone();
    let instance_token = h.instance_token.clone();
    let data_dir = h.temp_root.join("data");
    let db = h.db.clone();
    let client = h.client.clone();

    // (a) `/drop` and bare `/index.html` over HTTP serve `DROP_MOBILE`, while `/?mode=desktop` serves `INDEX_DESKTOP`
    let drop_res = client
        .get(format!("{base_url}/drop"))
        .header("Accept-Encoding", "br, gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(drop_res.status(), 200);
    assert!(
        drop_res.headers().get("content-encoding").is_none(),
        "missing drop.html.gz under SPA-fallback resolver must NOT set Content-Encoding: gzip!"
    );
    assert_eq!(
        drop_res.text().await.unwrap(),
        "<!doctype html><html><body>DROP_MOBILE</body></html>"
    );

    let bare_idx = client
        .get(format!("{base_url}/index.html"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bare_idx.text().await.unwrap(),
        "<!doctype html><html><body>DROP_MOBILE</body></html>"
    );

    let desktop_idx = client
        .get(format!("{base_url}/?mode=desktop"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        desktop_idx.text().await.unwrap(),
        "<!doctype html><html><body>INDEX_DESKTOP</body></html>"
    );

    // (b) `/manifest.webmanifest` must NOT be misclassified as SPA HTML even if `tauri-utils` gave `text/html` MIME!
    let mf_res = client
        .get(format!("{base_url}/manifest.webmanifest"))
        .send()
        .await
        .unwrap();
    assert_eq!(mf_res.status(), 200);
    assert_eq!(
        mf_res.headers().get("content-type").unwrap().to_str().unwrap(),
        "application/manifest+json"
    );
    let mf_val: serde_json::Value = mf_res.json().await.unwrap();
    assert_eq!(mf_val["start_url"], "/drop");

    // (c) `/assets/main-test.js` with `Accept-Encoding: gzip` serves valid RFC1952 `.gz` sidecar; `identity;q=0` on `/drop` -> 406
    let gz_res = client
        .get(format!("{base_url}/assets/main-test.js"))
        .header("Accept-Encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(gz_res.status(), 200);
    assert_eq!(
        gz_res.headers().get("content-encoding").unwrap().to_str().unwrap(),
        "gzip"
    );
    assert!(
        gz_res
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("javascript")
    );
    let gz_wire = gz_res.bytes().await.unwrap();
    assert_eq!(gz_wire.as_ref(), valid_gz_payload.as_slice());
    let isize_tail = u32::from_le_bytes(gz_wire[gz_wire.len() - 4..].try_into().unwrap());
    assert_eq!(isize_tail as usize, raw_js.len());

    let na_res = client
        .get(format!("{base_url}/drop"))
        .header("Accept-Encoding", "gzip;q=1.0, identity;q=0")
        .send()
        .await
        .unwrap();
    assert_eq!(na_res.status(), reqwest::StatusCode::NOT_ACCEPTABLE);

    // (d) `/assets/missing-chunk.js` must return strict `404` even under SPA-fallback resolver!
    let miss_res = client
        .get(format!("{base_url}/assets/missing-chunk.js"))
        .header("Accept-Encoding", "br, gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(miss_res.status(), 404);

    // 2. `HEAD /api/transfers/:id/raw?download=1` returns exact Content-Length with 0-byte body and NEVER sets `acknowledged_at`!
    let dev: serde_json::Value = client
        .post(format!("{base_url}/api/devices"))
        .header("X-AirBridge-Instance", &instance_token)
        .json(&serde_json::json!({ "name": "HeadProbePhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_token = dev["token"].as_str().unwrap().to_string();

    let out_item: serde_json::Value = client
        .post(format!("{base_url}/api/transfers/text"))
        .header("X-AirBridge-Instance", &instance_token)
        .json(&serde_json::json!({
            "text": "HEAD_NO_ACK_PAYLOAD_24B!",
            "direction": "outbound",
            "title": "head_probe.txt"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let out_id = out_item["id"].as_str().unwrap();

    let head_res = client
        .head(format!("{base_url}/api/transfers/{out_id}/raw?download=1"))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(head_res.status(), 200);
    assert_eq!(
        head_res.headers().get("content-length").unwrap().to_str().unwrap(),
        "24"
    );
    assert_eq!(head_res.bytes().await.unwrap().len(), 0);
    assert!(
        db.get_transfer_row_only(out_id)
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_none(),
        "HEAD probe must NEVER acknowledge outbound transfer!"
    );

    let get_res = client
        .get(format!("{base_url}/api/transfers/{out_id}/raw?download=1"))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(get_res.status(), 200);
    assert_eq!(get_res.text().await.unwrap(), "HEAD_NO_ACK_PAYLOAD_24B!");
    assert!(
        db.get_transfer_row_only(out_id)
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_some(),
        "Full GET download=1 must acknowledge outbound transfer!"
    );

    // 3. Deterministic SQLite query plan & 5,000-row common-prefix search verification (`idx_transfers_active_cursor`, no temp B-tree!)
    let sample_blob = data_dir.join("sample_prefix.bin");
    std::fs::write(&sample_blob, b"x").unwrap();
    let sample_sha = sha256_hex(b"x");
    let sample_stored = sample_blob.to_string_lossy().into_owned();
    for idx in 0..5_000 {
        let item = airbridge::models::TransferItem {
            id: format!("pfx-{idx:05}"),
            direction: "inbound".into(),
            kind: "pdf".into(),
            name: format!("doc_invoice_{idx:05}.pdf"),
            mime_type: "application/pdf".into(),
            size_bytes: 1,
            sha256: sample_sha.clone(),
            stored_path: sample_stored.clone(),
            exported_path: None,
            has_preview: false,
            text_preview: None,
            text_content: None,
            image_width: None,
            image_height: None,
            device_id: None,
            device_name: None,
            channel: "pwa".into(),
            acknowledged_at: None,
            archived_at: None,
            pinned: idx == 42,
            rotation_deg: 0,
            created_at: format!(
                "2026-12-04T02:{:02}:{:02}.{:03}Z",
                (idx / 600) % 60,
                (idx / 10) % 60,
                idx % 1000
            ),
        };
        db.insert_transfer(&item).unwrap();
    }

    let matched = db
        .list_transfers_cursor_opts(None, None, Some("doc_invoice_"), 350, 0, Some(false), None, false)
        .unwrap();
    assert_eq!(matched.len(), 350);
    assert_eq!(matched[0].id, "pfx-00042", "pinned item must sort first!");

    let plan_details = db
        .explain_list_transfers_plan(None, None, Some("doc_invoice_"), 350, 0, Some(false), None)
        .unwrap();
    let plan_joined = plan_details.join(" | ");
    assert!(
        plan_joined.contains("idx_transfers_active_cursor"),
        "expected index scan on idx_transfers_active_cursor, got: {plan_joined}"
    );
    assert!(
        !plan_joined.contains("TEMP B-TREE"),
        "must not materialize temp B-tree sort on active prefix search, got: {plan_joined}"
    );
    drop(db);
    drop(client);
    drop(h);
}

#[tokio::test]
async fn e2e_p0_multipart_integrity_blob_healing_pull_head_and_staging_isolation() {
    let h = TestHarness::start().await;

    let dev: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "IntegrityPhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_id = dev["device"]["device_id"].as_str().unwrap().to_string();
    let dev_token = dev["token"].as_str().unwrap().to_string();
    let sc_res: serde_json::Value = h
        .client
        .post(format!("{}/api/devices/{dev_id}/shortcut-token", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sc_token = sc_res["token"].as_str().unwrap().to_string();

    // 1. P0: Multipart integrity failure (`expected_sha256` mismatch & `expected_size` mismatch) MUST fail and NEVER fall back to ingest!
    let boundary = "----AbIntegrityTestBoundary99";
    let bad_sha_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_sha256\"\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"corrupt.bin\"\r\nContent-Type: application/octet-stream\r\n\r\nACTUAL_CORRUPTED_BYTES_PAYLOAD\r\n--{boundary}--\r\n",
        "0".repeat(64)
    );
    let bad_sha_res = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(bad_sha_body.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sha_res.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    let bad_size_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_size\"\r\n\r\n99999\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"short.bin\"\r\nContent-Type: application/octet-stream\r\n\r\nONLY_19_BYTES_HERE!\r\n--{boundary}--\r\n"
    );
    let bad_size_res = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(bad_size_body.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_size_res.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    assert_eq!(
        h.db.list_transfers(None, None, None, 50, None).unwrap().len(),
        0,
        "Rejected integrity-check uploads must NEVER be rescued by fallback_parse_multipart!"
    );

    // 2. P0: Pre-existing unreferenced truncated remnant at `blobs/<sha[..2]>/<sha>.bin` self-heals on valid upload!
    let clean_payload = b"COMPLETE_VERIFIED_BLOB_PAYLOAD_36_B!";
    let clean_sha = sha256_hex(clean_payload);
    let remnant_dir = h.temp_root.join("data").join("blobs").join(&clean_sha[..2]);
    std::fs::create_dir_all(&remnant_dir).unwrap();
    let remnant_path = remnant_dir.join(format!("{clean_sha}.bin"));
    std::fs::write(&remnant_path, b"HALF").unwrap(); // corrupt 4-byte remnant!

    let good_body = {
        let mut v = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_sha256\"\r\n\r\n{clean_sha}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"healed.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        v.extend_from_slice(clean_payload);
        v.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        v
    };
    let healed_res = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(good_body)
        .send()
        .await
        .unwrap();
    assert_eq!(healed_res.status(), reqwest::StatusCode::CREATED);
    let healed_json: serde_json::Value = healed_res.json().await.unwrap();
    let healed_id = healed_json["item"]["id"].as_str().unwrap();
    let downloaded_healed = h
        .client
        .get(format!("{}/api/transfers/{healed_id}/raw", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded_healed.as_ref(), clean_payload);

    // 3. P1: `HEAD` on `/api/quick-pull`, `/api/s/:token/pull`, and `/dav/来自电脑/<name>` NEVER acknowledges outbound queue!
    //    And WebDAV `GET` on missing underlying blob returns 404 WITHOUT acknowledging!
    let out: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({
            "text": "OUTBOUND_PULL_HEAD_GUARD_28B",
            "direction": "outbound",
            "title": "pull_guard.txt"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let out_id = out["id"].as_str().unwrap();

    let h_qp = h
        .client
        .head(format!("{}/api/quick-pull", h.base_url))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(h_qp.status(), 200);
    assert_eq!(h_qp.headers().get("content-length").unwrap().to_str().unwrap(), "28");
    assert_eq!(h_qp.bytes().await.unwrap().len(), 0);
    assert!(h.db.get_transfer_row_only(out_id).unwrap().unwrap().acknowledged_at.is_none());

    let h_sp = h
        .client
        .head(format!("{}/api/s/{sc_token}/pull", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(h_sp.status(), 200);
    assert_eq!(h_sp.bytes().await.unwrap().len(), 0);
    assert!(h.db.get_transfer_row_only(out_id).unwrap().unwrap().acknowledged_at.is_none());

    let basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("airbridge:{dev_token}"))
    );
    let h_dav = h
        .client
        .head(format!("{}/dav/%E6%9D%A5%E8%87%AA%E7%94%B5%E8%84%91/pull_guard.txt", h.base_url))
        .header("Authorization", &basic)
        .send()
        .await
        .unwrap();
    assert_eq!(h_dav.status(), 200);
    assert!(h.db.get_transfer_row_only(out_id).unwrap().unwrap().acknowledged_at.is_none());

    // Temporarily move blob aside so WebDAV GET fails with 404 -> must STILL NOT acknowledge!
    let out_row = h.db.get_transfer_row_only(out_id).unwrap().unwrap();
    let blob_orig = PathBuf::from(&out_row.stored_path);
    let blob_aside = blob_orig.with_extension("aside");
    std::fs::rename(&blob_orig, &blob_aside).unwrap();

    let dav_404 = h
        .client
        .get(format!("{}/dav/%E6%9D%A5%E8%87%AA%E7%94%B5%E8%84%91/pull_guard.txt", h.base_url))
        .header("Authorization", &basic)
        .send()
        .await
        .unwrap();
    assert_eq!(dav_404.status(), 404);
    assert!(
        h.db.get_transfer_row_only(out_id).unwrap().unwrap().acknowledged_at.is_none(),
        "Failed WebDAV GET must NEVER acknowledge outbound item!"
    );

    std::fs::rename(&blob_aside, &blob_orig).unwrap();
    let real_pull = h
        .client
        .get(format!("{}/api/quick-pull", h.base_url))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(real_pull.status(), 200);
    assert_eq!(real_pull.text().await.unwrap(), "OUTBOUND_PULL_HEAD_GUARD_28B");
    assert!(h.db.get_transfer_row_only(out_id).unwrap().unwrap().acknowledged_at.is_some());

    // 4. P1: Rename path-traversal sanitization & SHA-isolated native staging copy
    let traversal_upd: serde_json::Value = h
        .client
        .patch(format!("{}/api/transfers/{healed_id}", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "..\\..\\outside_escape.bin" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sanitized_name = traversal_upd["name"].as_str().unwrap();
    assert!(
        !sanitized_name.contains("..") && !sanitized_name.contains('\\') && !sanitized_name.contains('/'),
        "Rename must strip path traversal segments, got: {sanitized_name}"
    );

    let staging_dir = h.temp_root.join("staging-check");
    let mut item_a = h.db.get_transfer_row_only(healed_id).unwrap().unwrap();
    item_a.direction = "outbound".into();
    item_a.exported_path = None;
    let staged_a = airbridge::win_shell::ensure_clean_named_file(&item_a, &staging_dir).unwrap();
    assert!(staged_a.starts_with(staging_dir.join("named")));
    assert_eq!(std::fs::read(&staged_a).unwrap(), clean_payload);

    // Same ID, same name, same byte length (36B), DIFFERENT content + SHA -> must NOT reuse `staged_a`!
    let alt_payload = b"DIFFERENT_36_BYTE_CONTENT_SAME_SIZE!";
    assert_eq!(alt_payload.len(), clean_payload.len());
    let alt_blob = h.temp_root.join("alt36.bin");
    std::fs::write(&alt_blob, alt_payload).unwrap();
    let mut item_b = item_a.clone();
    item_b.sha256 = sha256_hex(alt_payload);
    item_b.stored_path = alt_blob.to_string_lossy().into_owned();
    let staged_b = airbridge::win_shell::ensure_clean_named_file(&item_b, &staging_dir).unwrap();
    assert_ne!(staged_a, staged_b);
    assert_eq!(std::fs::read(&staged_b).unwrap(), alt_payload);
}

#[tokio::test]
async fn e2e_r3_text_blob_healing_multipart_text_meta_fallback_and_trailing_sidecar() {
    let h = TestHarness::start().await;

    let dev: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "R3VerifyPhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_token = dev["token"].as_str().unwrap().to_string();

    // 1. P0: `ingest_text` heals a pre-existing truncated `<sha>.txt` remnant instead of trusting `exists()`!
    let full_txt = "R3_ATOMIC_TEXT_BLOB_FULL_CONTENT_42_BYTES!";
    let txt_sha = sha256_hex(full_txt.as_bytes());
    let txt_dir = h.temp_root.join("data").join("blobs").join(&txt_sha[..2]);
    std::fs::create_dir_all(&txt_dir).unwrap();
    std::fs::write(txt_dir.join(format!("{txt_sha}.txt")), b"TRUN").unwrap();

    let created_txt: serde_json::Value = h
        .client
        .post(format!("{}/api/transfers/text", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "text": full_txt, "direction": "inbound", "title": "healed_text.txt" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let txt_id = created_txt["id"].as_str().unwrap();
    let raw_txt = h
        .client
        .get(format!("{}/api/transfers/{txt_id}/raw", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(raw_txt, full_txt);

    // 2. P0: Same-`transfer_id` replay heals a missing/truncated blob referenced by that ID!
    let boundary = "----AbR3TestBoundary77";
    let bin_payload = b"\x89BINARY_REPLAY_HEAL_PAYLOAD_32B!";
    let bin_sha = sha256_hex(bin_payload);
    let make_id_mp = |tid: &str, payload: &[u8]| -> Vec<u8> {
        let mut v = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\n{tid}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"replay.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        v.extend_from_slice(payload);
        v.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        v
    };
    let r_first = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(make_id_mp("fixed-replay-id-1", bin_payload))
        .send()
        .await
        .unwrap();
    assert_eq!(r_first.status(), 201);
    let stored_replay = h.db.get_transfer_row_only("fixed-replay-id-1").unwrap().unwrap().stored_path;
    // Truncate stored blob on disk to simulate an interrupted write / external corruption, then replay same ID!
    std::fs::write(&stored_replay, b"X").unwrap();
    let r_replay = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(make_id_mp("fixed-replay-id-1", bin_payload))
        .send()
        .await
        .unwrap();
    assert_eq!(r_replay.status(), 200);
    assert_eq!(std::fs::read(&stored_replay).unwrap(), bin_payload);
    assert_eq!(sha256_hex(&std::fs::read(&stored_replay).unwrap()), bin_sha);

    // 3. P0: Multipart anonymous clipboard text & explicit `text` field MUST enforce `expected_sha256`, `expected_size`, and `transfer_id`!
    let bad_clip_sha = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_sha256\"\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"files\"\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nclipboard_text_wrong_sha\r\n--{boundary}--\r\n",
        "f".repeat(64)
    );
    let r_bad_clip = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(bad_clip_sha.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_clip.status(), 422);

    let bad_text_field_size = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_size\"\r\n\r\n999\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nshort_text\r\n--{boundary}--\r\n"
    );
    let r_bad_tf = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(bad_text_field_size.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_tf.status(), 422);

    let conflict_clip = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nfixed-replay-id-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"files\"\r\nContent-Type: text/plain\r\n\r\ndifferent_clipboard_text\r\n--{boundary}--\r\n"
    );
    let r_conflict_clip = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(conflict_clip.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(r_conflict_clip.status(), 409);

    // 4. P1: Fallback parser recovers `ReadHeaderFailed` (malformed header line without `:`) WITHOUT splitting on embedded `--boundary--` inside payload!
    let mut embedded_payload = b"\x00\x01EMBEDDED_".to_vec();
    embedded_payload.extend_from_slice(format!("--{boundary}--NOT_A_LINE_BOUNDARY").as_bytes());
    embedded_payload.extend_from_slice(b"_TAIL\xff");
    let emb_sha = sha256_hex(&embedded_payload);
    let mut raw_quirky = format!(
        "--{boundary}\r\nMalformedHeaderLineWithoutColon\r\nContent-Disposition: form-data; name=\"expected_sha256\"\r\n\r\n{emb_sha}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"embedded.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    raw_quirky.extend_from_slice(&embedded_payload);
    raw_quirky.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let r_fb_ok = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(raw_quirky)
        .send()
        .await
        .unwrap();
    assert_eq!(r_fb_ok.status(), 201);
    let fb_json: serde_json::Value = r_fb_ok.json().await.unwrap();
    let fb_id = fb_json["item"]["id"].as_str().unwrap();
    let fb_raw = h
        .client
        .get(format!("{}/api/transfers/{fb_id}/raw", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(fb_raw.as_ref(), embedded_payload.as_slice());

    // 5. P1: Trailing `preview` sidecar arriving AFTER an undecodable raw HEIC updates SQLite `has_preview = true` + dimensions!
    let heic_bytes = synthetic_heic_bytes();
    let png_sidecar = synthetic_png_bytes(64, 48);
    let mut trailing_mp = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"trailing_test.heic\"\r\nContent-Type: image/heic\r\n\r\n"
    )
    .into_bytes();
    trailing_mp.extend_from_slice(&heic_bytes);
    trailing_mp.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"sidecar.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    trailing_mp.extend_from_slice(&png_sidecar);
    trailing_mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let r_trail = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(trailing_mp)
        .send()
        .await
        .unwrap();
    assert_eq!(r_trail.status(), 201);
    let trail_json: serde_json::Value = r_trail.json().await.unwrap();
    let trail_id = trail_json["item"]["id"].as_str().unwrap();
    let persisted_row = h.db.get_transfer_row_only(trail_id).unwrap().unwrap();
    assert!(
        persisted_row.has_preview,
        "Trailing preview sidecar MUST persist has_preview=true to SQLite!"
    );
    assert_eq!(persisted_row.image_width, Some(64));
    assert_eq!(persisted_row.image_height, Some(48));
}

#[tokio::test]
async fn e2e_r4_size_mismatch_blob_gc_generations_replay_response_truncated_raw_and_preview_cas() {
    let h = TestHarness::start().await;
    let dev: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "R4VerifyPhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_token = dev["token"].as_str().unwrap().to_string();
    let boundary = "----AbR4VerifyBoundary99";

    // 1. P1 #1: `expected_size=120` ("120 字节" ends in "0 字节"!) with 118-byte named file MUST fail 422 (never skipped as empty!),
    //    and non-numeric `expected_size` MUST fail 400!
    let short_118 = vec![b'A'; 118];
    let mut mp_120 = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_size\"\r\n\r\n120\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"trunc118.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    mp_120.extend_from_slice(&short_118);
    mp_120.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file2\"; filename=\"ok.bin\"\r\nContent-Type: application/octet-stream\r\n\r\nVALID_SIBLING\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let r_120 = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_120)
        .send()
        .await
        .unwrap();
    assert_eq!(r_120.status(), 422, "expected_size=120 with 118B file MUST fail 422!");

    let mp_bad_sz = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_size\"\r\n\r\nnot-a-number\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\r\n\r\nhello\r\n--{boundary}--\r\n"
    );
    let r_bad_sz = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_bad_sz.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_sz.status(), 400, "invalid expected_size must fail 400!");

    // 2. P1 #2: Explicit `text` part binds its own `(transfer_id, expected_sha256, expected_size)` without leaking to following `file` part,
    //    AND fallback parser treats `preview` with `filename="sidecar.png"` as sidecar (not standalone item)!
    let exp_txt = "EXPLICIT_TEXT_WITH_META_27B";
    let exp_txt_sha = sha256_hex(exp_txt.as_bytes());
    let bin2 = b"\x89PNG\r\n\x1a\nSECOND_BIN_19B!";
    let bin2_sha = sha256_hex(bin2);
    let mut mp_both = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr4-explicit-txt-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"expected_sha256\"\r\n\r\n{exp_txt_sha}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"expected_size\"\r\n\r\n27\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\n{exp_txt}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr4-second-bin-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"expected_sha256\"\r\n\r\n{bin2_sha}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"second.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    mp_both.extend_from_slice(bin2);
    mp_both.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_both = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_both)
        .send()
        .await
        .unwrap();
    assert_eq!(r_both.status(), 201);
    let both_json: serde_json::Value = r_both.json().await.unwrap();
    assert_eq!(both_json["items"].as_array().unwrap().len(), 2);
    assert_eq!(both_json["items"][0]["id"].as_str(), Some("r4-explicit-txt-1"));
    assert_eq!(both_json["items"][1]["id"].as_str(), Some("r4-second-bin-1"));

    // Fallback parser with quirky header + `preview` bearing `filename="sidecar.png"`!
    let mut heic_fb = synthetic_heic_bytes();
    heic_fb.extend_from_slice(b"_R4_FB_UNIQUE");
    let png_fb = synthetic_png_bytes(52, 36);
    let mut mp_fb_pv = format!(
        "--{boundary}\r\nQuirkyHeaderWithoutColon\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fb_photo.heic\"\r\nContent-Type: image/heic\r\n\r\n"
    )
    .into_bytes();
    mp_fb_pv.extend_from_slice(&heic_fb);
    mp_fb_pv.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"sidecar.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    mp_fb_pv.extend_from_slice(&png_fb);
    mp_fb_pv.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_fb_pv = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_fb_pv)
        .send()
        .await
        .unwrap();
    assert_eq!(r_fb_pv.status(), 201);
    let fb_pv_json: serde_json::Value = r_fb_pv.json().await.unwrap();
    assert_eq!(
        fb_pv_json["items"].as_array().unwrap().len(),
        1,
        "fallback parser MUST NOT ingest named `preview` sidecar as a second transfer item!"
    );
    assert_eq!(fb_pv_json["item"]["has_preview"].as_bool(), Some(true));
    assert_eq!(fb_pv_json["item"]["image_width"].as_i64(), Some(52));
    assert_eq!(fb_pv_json["item"]["image_height"].as_i64(), Some(36));

    // 3. P1 #7: `mark_transfer_preview_ready` CAS rejects mismatched SHA (never returns wrong row!),
    //    and trailing sidecar repairs DB even when preview PNG already exists on disk!
    let fb_item_id = fb_pv_json["item"]["id"].as_str().unwrap();
    let wrong_cas = h
        .db
        .mark_transfer_preview_ready(fb_item_id, &"0".repeat(64), Some(999), Some(999))
        .unwrap();
    assert!(
        wrong_cas.is_none(),
        "mark_transfer_preview_ready with stale sha256 MUST return None!"
    );
    // Simulate previous crash after writing PNGs but before DB mark (`has_preview = 0, image_width = NULL`):
    {
        let conn = rusqlite::Connection::open(h.temp_root.join("data").join("airbridge.sqlite3")).unwrap();
        conn.execute(
            "UPDATE transfers SET has_preview = 0, image_width = NULL, image_height = NULL WHERE id = ?1",
            [fb_item_id],
        )
        .unwrap();
    }
    let mut mp_repair = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\n{fb_item_id}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fb_photo.heic\"\r\nContent-Type: image/heic\r\n\r\n"
    )
    .into_bytes();
    mp_repair.extend_from_slice(&heic_fb);
    mp_repair.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"sidecar.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    mp_repair.extend_from_slice(&png_fb);
    mp_repair.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_repair = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_repair)
        .send()
        .await
        .unwrap();
    assert_eq!(r_repair.status(), 200);
    let repaired = h.db.get_transfer_row_only(fb_item_id).unwrap().unwrap();
    assert!(repaired.has_preview, "existing PNG on disk must still repair DB has_preview=1!");
    assert_eq!(repaired.image_width, Some(52));
    assert_eq!(repaired.image_height, Some(36));

    // 4. P1 #3 + Lifecycle #4: Two-generation blob delete queue (`task_id` isolation) + >64 cursor advancement!
    let gen_txt = "SAME_SHA_TWO_GENERATION_GC_PAYLOAD_36B";
    let (gen1_item, _) = h
        .engine
        .ingest_text_with_meta(
            gen_txt,
            "inbound",
            None,
            None,
            "pwa",
            Some("r4-gen-1".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let shared_blob_path = PathBuf::from(&gen1_item.stored_path);
    assert!(shared_blob_path.exists());
    // Delete Gen 1 in DB and stage its `.gc-*.del` without finishing unlink yet:
    h.db.batch_transfers_db_only(airbridge::models::BatchAction::Delete, &[gen1_item.id.clone()])
        .unwrap();
    let staged_gen1 = h.db.stage_pending_blobs_for_unlink(0, 64);
    assert_eq!(staged_gen1.ready.len(), 1);
    let (gen1_task_id, gen1_trash) = staged_gen1.ready[0].clone();
    assert!(!shared_blob_path.exists());
    assert!(gen1_trash.exists());

    // Before Gen 1 finishes unlinking, upload Gen 2 at the EXACT same `stored_path` and delete Gen 2!
    let (gen2_item, _) = h
        .engine
        .ingest_text_with_meta(
            gen_txt,
            "inbound",
            None,
            None,
            "pwa",
            Some("r4-gen-2".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(PathBuf::from(&gen2_item.stored_path), shared_blob_path);
    assert!(shared_blob_path.exists());
    h.db.batch_transfers_db_only(airbridge::models::BatchAction::Delete, &[gen2_item.id.clone()])
        .unwrap();

    // Now finish Gen 1's unlink (`finish_unlinked_blob_deletes(&[gen1_task_id])`): Gen 2's queued delete MUST survive!
    std::fs::remove_file(&gen1_trash).unwrap();
    h.db.finish_unlinked_blob_deletes(&[gen1_task_id]);

    // Also insert 66 still-referenced tasks ahead of a tail delete to verify cursor drains past >64 rows!
    let (ref_keep, _) = h
        .engine
        .ingest_text("KEEP_REFERENCED_BLOB_FOR_CURSOR_TEST", "inbound", None, None, "pwa")
        .await
        .unwrap();
    {
        let conn = rusqlite::Connection::open(h.temp_root.join("data").join("airbridge.sqlite3")).unwrap();
        for _ in 0..66 {
            conn.execute(
                "INSERT INTO pending_blob_deletes (stored_path) VALUES (?1)",
                [&ref_keep.stored_path],
            )
            .unwrap();
        }
    }
    let (gen3_victim, _) = h
        .engine
        .ingest_text("UNREFERENCED_TAIL_AFTER_66_ROWS", "inbound", None, None, "pwa")
        .await
        .unwrap();
    let victim_blob = PathBuf::from(&gen3_victim.stored_path);
    assert!(victim_blob.exists());
    h.engine
        .batch_transfers(airbridge::models::BatchAction::Delete, &[gen3_victim.id])
        .await
        .unwrap();
    assert!(
        !shared_blob_path.exists(),
        "Gen 2 blob MUST be reclaimed even after Gen 1 task finished!"
    );
    assert!(
        !victim_blob.exists(),
        "GC cursor MUST advance past >64 preceding rows to reclaim tail blob!"
    );

    // 5. P1 #4: Truncated valid-UTF8 text remnant on disk MUST NOT return truncated `text_content` on replay!
    let full_replay_txt = "FULL_VERIFIED_REPLAY_TEXT_PAYLOAD_44_BYTES!!";
    let (t_orig, _) = h
        .engine
        .ingest_text_with_meta(
            full_replay_txt,
            "inbound",
            None,
            None,
            "pwa",
            Some("r4-txt-heal-resp".into()),
            None,
            None,
        )
        .await
        .unwrap();
    // Overwrite stored file with a valid shorter UTF-8 string ("SHORT_UTF8"):
    std::fs::write(&t_orig.stored_path, b"SHORT_UTF8").unwrap();
    assert_eq!(
        h.db.get_transfer("r4-txt-heal-resp").unwrap().unwrap().text_content,
        None,
        "hydrate_inline_text must reject truncated UTF-8 blob whose byte length != size_bytes!"
    );
    let (t_healed, was_replay) = h
        .engine
        .ingest_text_with_meta(
            full_replay_txt,
            "inbound",
            None,
            None,
            "pwa",
            Some("r4-txt-heal-resp".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(was_replay);
    assert_eq!(
        t_healed.text_content.as_deref(),
        Some(full_replay_txt),
        "healed replay response MUST return complete verified text_content, never truncated disk content!"
    );

    // 6. P1 #5: Truncated (0-byte & short non-zero) outbound original MUST fail download/pull/WebDAV/named-copy and NEVER ACK!
    let (out_item, _) = h
        .engine
        .ingest_text("INTACT_OUTBOUND_FOR_TRUNC_GUARD_34B!", "outbound", Some("guard.txt"), None, "desktop")
        .await
        .unwrap();
    if let Some(ref exp) = out_item.exported_path {
        let _ = std::fs::remove_file(exp);
    }
    for bad_bytes in [&b""[..], &b"SHORT"[..]] {
        std::fs::write(&out_item.stored_path, bad_bytes).unwrap();

        let qp = h
            .client
            .get(format!("{}/api/quick-pull", h.base_url))
            .header("X-Device-Token", &dev_token)
            .send()
            .await
            .unwrap();
        assert_eq!(qp.status(), 404);

        let raw_dl = h
            .client
            .get(format!("{}/api/transfers/{}/raw?download=1", h.base_url, out_item.id))
            .header("X-Device-Token", &dev_token)
            .send()
            .await
            .unwrap();
        assert_eq!(raw_dl.status(), 404);

        let basic = base64::engine::general_purpose::STANDARD.encode(format!("airbridge:{dev_token}"));
        let dav_dl = h
            .client
            .get(format!("{}/dav/%E6%9D%A5%E8%87%AA%E7%94%B5%E8%84%91/guard.txt", h.base_url))
            .header("Authorization", format!("Basic {basic}"))
            .send()
            .await
            .unwrap();
        assert_eq!(dav_dl.status(), 404);

        let fresh_row = h.db.get_transfer_row_only(&out_item.id).unwrap().unwrap();
        assert!(
            fresh_row.acknowledged_at.is_none(),
            "truncated file MUST NEVER be acknowledged!"
        );
        let named_err = airbridge::win_shell::ensure_clean_named_file(&fresh_row, &h.engine.staging_dir());
        assert!(
            named_err.is_err(),
            "ensure_clean_named_file MUST reject truncated stored_path copy!"
        );
    }
}

#[tokio::test]
async fn e2e_r5_snapshot_ack_sync_setup_gc_bom_lf_headers_raw_meta_and_preview_etags() {
    let h = TestHarness::start().await;
    let dev: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "R5VerifyPhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_id = dev["device"]["device_id"].as_str().unwrap().to_string();
    let dev_token = dev["token"].as_str().unwrap().to_string();
    let sc_resp: serde_json::Value = h
        .client
        .post(format!("{}/api/devices/{dev_id}/shortcut-token", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sc_token = sc_resp["token"].as_str().unwrap().to_string();

    // 1. P1 #1: `acknowledge_outbound_snapshot` rejects wrong SHA / inbound replacement on same ID!
    let (out_a, _) = h
        .engine
        .ingest_text_with_meta(
            "OUTBOUND_GEN_A_PAYLOAD",
            "outbound",
            Some("gen_a.txt"),
            None,
            "desktop",
            Some("r5-same-id-ack".into()),
            None,
            None,
        )
        .await
        .unwrap();
    // Delete Gen A and insert Inbound Gen B under the exact same ID!
    h.engine
        .batch_transfers(airbridge::models::BatchAction::Delete, &[out_a.id.clone()])
        .await
        .unwrap();
    let (in_b, _) = h
        .engine
        .ingest_text_with_meta(
            "INBOUND_GEN_B_REPLACEMENT",
            "inbound",
            Some("gen_b.txt"),
            None,
            "pwa",
            Some("r5-same-id-ack".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let stale_ack = h
        .db
        .acknowledge_outbound_snapshot(&out_a.id, &out_a.sha256, &out_a.created_at)
        .unwrap();
    assert!(
        stale_ack.is_none(),
        "stale outbound download MUST NOT acknowledge replacement record B!"
    );
    assert!(
        h.db.get_transfer_row_only(&in_b.id)
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_none()
    );

    // 2. P1 #2: Synchronous non-Tokio thread `setup` (`TransferEngine::new_with_runtime(..., Some(rt_handle))`) drains pending blobs!
    let sub_root = h.temp_root.join("sync_setup_test");
    let sub_data = sub_root.join("data");
    let sub_save = sub_root.join("saved");
    std::fs::create_dir_all(&sub_save).unwrap();
    let orphan_blob = sub_data.join("blobs").join("aa").join("sync_boot_orphan.bin");
    {
        let sub_db = Database::open(&sub_data, &sub_save).unwrap();
        std::fs::create_dir_all(orphan_blob.parent().unwrap()).unwrap();
        std::fs::write(&orphan_blob, b"ORPHAN_FROM_PREV_EXIT").unwrap();
        let conn = rusqlite::Connection::open(sub_data.join("airbridge.sqlite3")).unwrap();
        conn.execute(
            "INSERT INTO pending_blob_deletes (stored_path) VALUES (?1)",
            [orphan_blob.to_string_lossy().as_ref()],
        )
        .unwrap();
        drop(sub_db);
    }
    let rt_handle = tokio::runtime::Handle::current();
    // Construct Database + TransferEngine on a plain OS thread with NO thread-local Tokio context (mirrors Tauri `.setup()`):
    let sub_eng = std::thread::spawn(move || {
        assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "must run outside Tokio thread-local context!"
        );
        let reopened_db = Arc::new(Database::open(&sub_data, &sub_save).unwrap());
        let (tx, _) = broadcast::channel(16);
        TransferEngine::new_with_runtime(reopened_db, tx, None, Some(rt_handle))
    })
    .join()
    .unwrap();
    for _ in 0..40 {
        if !orphan_blob.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        !orphan_blob.exists(),
        "Tauri non-Tokio setup path with explicit rt_handle MUST reclaim pending blobs!"
    );
    sub_eng.abort_background_tasks();
    drop(sub_eng);

    // 3. P1 #4: UTF-8 BOM explicit `text` parity across main & fallback parsers, AND LF-header part with `\r\n\r\n` inside body!
    let boundary = "----AbR5VerifyBoundary88";
    let bom_txt = "\u{FEFF}hello"; // 8 bytes in UTF-8: EF BB BF 68 65 6C 6C 6F
    assert_eq!(bom_txt.len(), 8);
    let bom_sha = sha256_hex(bom_txt.as_bytes());

    let mp_bom_main = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr5-bom-main\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"expected_size\"\r\n\r\n8\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"expected_sha256\"\r\n\r\n{bom_sha}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\n{bom_txt}\r\n--{boundary}--\r\n"
    );
    let r_bom_main = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_bom_main.into_bytes())
        .send()
        .await
        .unwrap();
    assert_eq!(r_bom_main.status(), 201, "main parser MUST preserve UTF-8 BOM for size/SHA parity!");

    // Fallback parser with LF-only (`\n\n`) part header separator AND `\r\n\r\n` inside body!
    let body_with_crlf_blank = b"HEAD_BEFORE_BLANK\r\n\r\nTAIL_AFTER_BLANK";
    let crlf_sha = sha256_hex(body_with_crlf_blank);
    let mut mp_lf_hdr = format!(
        "--{boundary}\nQuirkyNoColonLine\nContent-Disposition: form-data; name=\"expected_sha256\"\n\n{crlf_sha}\n--{boundary}\nContent-Disposition: form-data; name=\"file\"; filename=\"lf_hdr.txt\"\nContent-Type: application/octet-stream\n\n"
    )
    .into_bytes();
    mp_lf_hdr.extend_from_slice(body_with_crlf_blank);
    mp_lf_hdr.extend_from_slice(format!("\n--{boundary}--\n").as_bytes());
    let r_lf_hdr = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_lf_hdr)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_lf_hdr.status(),
        201,
        "fallback parser with LF header separator must stop at first blank line, not body CRLFCRLF!"
    );

    // 4. P1 #5: Raw `text/plain` & raw `.json` on `/api/s/:token/send` MUST enforce `X-Expected-Size`, `X-Expected-Sha256`, and reject invalid `X-Transfer-Id`!
    let r_raw_txt_bad_sz = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("X-Expected-Size", "999")
        .body("short_plain_text")
        .send()
        .await
        .unwrap();
    assert_eq!(r_raw_txt_bad_sz.status(), 422);

    let r_raw_json_bad_sha = h
        .client
        .post(format!("{}/api/s/{sc_token}/send", h.base_url))
        .header("Content-Type", "application/json")
        .header("X-Expected-Sha256", "0".repeat(64))
        .body(r#"{"arbitrary_config_key": 42}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r_raw_json_bad_sha.status(), 422);

    let r_bad_id = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("X-Transfer-Id", "invalid/id/with/slashes")
        .body(&b"RAW_BINARY_PAYLOAD"[..])
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_id.status(), 400, "invalid explicit X-Transfer-Id must fail 400!");

    // 5. P2 #1: Preview representation ETag/Cache-Control separation (`-raw` no-cache -> `-pv` immutable)
    //    AND leading `preview` sidecar on same-ID replay repairing corrupted on-disk PNG + DB!
    let mut heic_r5 = synthetic_heic_bytes();
    heic_r5.extend_from_slice(b"_R5_ETAG_LEAD_PV");
    let png_r5 = synthetic_png_bytes(44, 28);

    // First upload undecodable HEIC WITHOUT preview sidecar:
    let mut mp_no_pv = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr5-lead-pv-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"raw_first.heic\"\r\nContent-Type: image/heic\r\n\r\n"
    )
    .into_bytes();
    mp_no_pv.extend_from_slice(&heic_r5);
    mp_no_pv.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_init_heic = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_no_pv)
        .send()
        .await
        .unwrap();
    assert_eq!(r_init_heic.status(), 201);

    // Fetch `/preview` while falling back to raw original -> MUST return `-raw` ETag and `private, no-cache` (NEVER `immutable`!)
    let pv_raw_res = h
        .client
        .get(format!("{}/api/transfers/r5-lead-pv-1/preview", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap();
    assert_eq!(pv_raw_res.status(), 200);
    let raw_etag = pv_raw_res.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let raw_cc = pv_raw_res.headers().get("cache-control").unwrap().to_str().unwrap().to_string();
    assert!(raw_etag.ends_with("-raw\""));
    assert_eq!(raw_cc, "private, no-cache");

    // Plant a corrupted `preview_path` on disk, then replay `r5-lead-pv-1` with a LEADING `preview` sidecar!
    let sha_r5 = sha256_hex(&heic_r5);
    let pv_disk_path = h.engine.preview_path_for(&sha_r5);
    std::fs::create_dir_all(pv_disk_path.parent().unwrap()).unwrap();
    std::fs::write(&pv_disk_path, b"CORRUPTED_NOT_A_PNG").unwrap();

    let mut mp_lead_pv = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr5-lead-pv-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"lead.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    mp_lead_pv.extend_from_slice(&png_r5);
    mp_lead_pv.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"raw_first.heic\"\r\nContent-Type: image/heic\r\n\r\n"
        )
        .as_bytes(),
    );
    mp_lead_pv.extend_from_slice(&heic_r5);
    mp_lead_pv.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_lead_replay = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_lead_pv)
        .send()
        .await
        .unwrap();
    assert_eq!(r_lead_replay.status(), 200);
    let repaired_row = h.db.get_transfer_row_only("r5-lead-pv-1").unwrap().unwrap();
    assert!(repaired_row.has_preview, "leading preview sidecar on replay MUST repair DB!");
    assert_eq!(repaired_row.image_width, Some(44));
    assert_eq!(repaired_row.image_height, Some(28));

    // Sending old `If-None-Match: "<sha>-raw"` now MUST NOT return 304 — it must serve 200 with `-pv` ETag & `immutable`!
    let pv_after_res = h
        .client
        .get(format!("{}/api/transfers/r5-lead-pv-1/preview", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .header("If-None-Match", &raw_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(pv_after_res.status(), 200, "old -raw ETag MUST NOT 304 after -pv PNG is generated!");
    let new_etag = pv_after_res.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let new_cc = pv_after_res.headers().get("cache-control").unwrap().to_str().unwrap().to_string();
    assert!(new_etag.ends_with("-pv\""));
    assert!(new_cc.contains("immutable"));
}

#[tokio::test]
async fn e2e_r6_expected_size_zero_whitespace_fallback_400_and_large_sidecar_dims() {
    let h = TestHarness::start().await;
    let dev: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "R6VerifyPhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_token = dev["token"].as_str().unwrap().to_string();
    let boundary = "----AbR6VerifyBoundary99";

    // 1. P1 #2 (Main CRLF parser): `expected_size=0` with whitespace `text="   "` (3 bytes) + valid second file MUST fail 422 SizeMismatch!
    let mp_sz0_main = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"expected_size\"\r\n\r\n0\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\n   \r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"ok.bin\"\r\nContent-Type: application/octet-stream\r\n\r\nGOOD_BYTES\r\n--{boundary}--\r\n"
    );
    let r_sz0_main = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_sz0_main)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_sz0_main.status(),
        422,
        "main parser MUST NOT skip whitespace text when expected_size=0 is declared!"
    );

    // 2. P1 #2 (Fallback LF-only parser): `expected_size=0` with whitespace `text="   "` + valid second file MUST fail 422 SizeMismatch
    //    AND commit 0 items to SQLite!
    let mp_sz0_fb = format!(
        "--{boundary}\nContent-Disposition: form-data; name=\"expected_size\"\n\n0\n--{boundary}\nContent-Disposition: form-data; name=\"text\"\n\n   \n--{boundary}\nContent-Disposition: form-data; name=\"file\"; filename=\"should_not_commit.bin\"\nContent-Type: application/octet-stream\n\nGOOD_BYTES\n--{boundary}--\n"
    );
    let r_sz0_fb = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_sz0_fb)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_sz0_fb.status(),
        422,
        "fallback parser MUST fail 422 on expected_size=0 with 3-byte whitespace text!"
    );
    let list_after_sz0: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?limit=10", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        list_after_sz0.is_empty(),
        "fallback pre-validation failure must commit 0 items!"
    );

    // 3. P1 #2 (Fallback LF-only parser 400 parity): malformed `expected_sha256` or `transfer_id` MUST return 400 (NOT 422)!
    let mp_bad_sha_fb = format!(
        "--{boundary}\nContent-Disposition: form-data; name=\"expected_sha256\"\n\nNOT_A_VALID_64_HEX_SHA\n--{boundary}\nContent-Disposition: form-data; name=\"text\"\n\nhello\n--{boundary}--\n"
    );
    let r_bad_sha_fb = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_bad_sha_fb)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_bad_sha_fb.status(),
        400,
        "fallback parser must return 400 Bad Request on malformed expected_sha256!"
    );

    let mp_bad_id_fb = format!(
        "--{boundary}\nContent-Disposition: form-data; name=\"transfer_id\"\n\ninvalid/id/slash\n--{boundary}\nContent-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\n\nABC\n--{boundary}--\n"
    );
    let r_bad_id_fb = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_bad_id_fb)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_bad_id_fb.status(),
        400,
        "fallback parser must return 400 Bad Request on malformed transfer_id!"
    );

    // 4. P2 #3: Large (>1600px) sidecar preview registration MUST record true original dimensions (2400x1800),
    //    NEVER the downscaled 1600x1200 `preview.png` dimensions — even when `preview.png` & `thumb.png` already exist on disk!
    let mut heic_r6 = synthetic_heic_bytes();
    heic_r6.extend_from_slice(b"_R6_4000_3000_SIDECAR");
    let big_sidecar = synthetic_png_bytes(2400, 1800);

    // Step 4a: First upload creates downscaled `preview.png` (1600x1200) and `thumb.png` (320x240) on disk
    let mut mp_heic_1 = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr6-heic-first\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"photo1.heic\"\r\nContent-Type: image/heic\r\n\r\n"
    )
    .into_bytes();
    mp_heic_1.extend_from_slice(&heic_r6);
    mp_heic_1.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"sidecar.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    mp_heic_1.extend_from_slice(&big_sidecar);
    mp_heic_1.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_heic_1 = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_heic_1)
        .send()
        .await
        .unwrap();
    assert_eq!(r_heic_1.status(), 201);
    let row1 = h.db.get_transfer_row_only("r6-heic-first").unwrap().unwrap();
    assert_eq!((row1.image_width, row1.image_height), (Some(2400), Some(1800)));

    // Verify on-disk `preview.png` really WAS downscaled to 1600x1200:
    let pv_on_disk = h.engine.preview_path_for(&row1.sha256);
    let pv_disk_dims = image::ImageReader::open(&pv_on_disk)
        .unwrap()
        .with_guessed_format()
        .unwrap()
        .into_dimensions()
        .unwrap();
    assert_eq!(pv_disk_dims, (1600, 1200));

    // Step 4b: Second upload with the SAME HEIC bytes (so 1600x1200 `preview.png` & `thumb.png` ALREADY exist on disk!)
    // first with a corrupt trailing sidecar, then repaired via `apply_sidecar_preview_for_row` with the 2400x1800 sidecar!
    let mut mp_heic_2 = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr6-heic-second\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"photo2.heic\"\r\nContent-Type: image/heic\r\n\r\n"
    )
    .into_bytes();
    mp_heic_2.extend_from_slice(&heic_r6);
    mp_heic_2.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"bad.png\"\r\nContent-Type: image/png\r\n\r\nNOT_AN_IMAGE\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let r_heic_2 = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_heic_2)
        .send()
        .await
        .unwrap();
    assert_eq!(r_heic_2.status(), 201);
    let row2_before = h.db.get_transfer_row_only("r6-heic-second").unwrap().unwrap();
    assert_ne!(
        (row2_before.image_width, row2_before.image_height),
        (Some(1600), Some(1200)),
        "must NEVER lock downscaled 1600x1200 preview dimensions into image_width/image_height!"
    );

    // Replay `r6-heic-second` with valid 2400x1800 leading sidecar -> MUST populate 2400x1800!
    let mut mp_heic_2_fix = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr6-heic-second\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"good.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    mp_heic_2_fix.extend_from_slice(&big_sidecar);
    mp_heic_2_fix.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"photo2.heic\"\r\nContent-Type: image/heic\r\n\r\n"
        )
        .as_bytes(),
    );
    mp_heic_2_fix.extend_from_slice(&heic_r6);
    mp_heic_2_fix.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_heic_2_fix = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_heic_2_fix)
        .send()
        .await
        .unwrap();
    assert_eq!(r_heic_2_fix.status(), 200);
    let row2_after = h.db.get_transfer_row_only("r6-heic-second").unwrap().unwrap();
    assert_eq!(
        (row2_after.image_width, row2_after.image_height),
        (Some(2400), Some(1800)),
        "subsequent valid 2400x1800 sidecar MUST record 2400x1800 original dimensions!"
    );
}

#[tokio::test]
async fn e2e_r7_snapshot_raw_ack_first_sidecar_orig_dims_and_commit_finalizer() {
    let h = TestHarness::start().await;
    let dev: serde_json::Value = h
        .client
        .post(format!("{}/api/devices", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({ "name": "R7VerifyPhone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_token = dev["token"].as_str().unwrap().to_string();
    let boundary = "----AbR7VerifyBoundary77";

    // 1. P1 #1: Snapshot-bound `/raw` and `/ack` reject stale snapshot when same `id` is replaced!
    let (item_a, _) = h
        .engine
        .ingest_text_with_meta_typed(
            "BODY_VERSION_A",
            "outbound",
            Some("same_slot.txt"),
            None,
            "desktop",
            Some("r7-same-id".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let raw_ok = h
        .client
        .get(format!(
            "{}/api/transfers/r7-same-id/raw?sha256={}&created_at={}",
            h.base_url,
            item_a.sha256,
            urlencoding_simple(&item_a.created_at)
        ))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(raw_ok.status(), 200);
    assert_eq!(
        raw_ok.headers().get("x-airbridge-sha256").unwrap().to_str().unwrap(),
        item_a.sha256
    );
    assert_eq!(raw_ok.text().await.unwrap(), "BODY_VERSION_A");

    // Delete A and insert B under the SAME `id = "r7-same-id"`!
    h.engine
        .batch_transfers(airbridge::models::BatchAction::Delete, &[String::from("r7-same-id")])
        .await
        .unwrap();
    let (item_b, _) = h
        .engine
        .ingest_text_with_meta_typed(
            "BODY_VERSION_B_DIFFERENT",
            "outbound",
            Some("same_slot.txt"),
            None,
            "desktop",
            Some("r7-same-id".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_ne!(item_a.sha256, item_b.sha256);

    // Fetching `/raw` with A's snapshot MUST return 409 Conflict (NOT B's body!)
    let raw_stale = h
        .client
        .get(format!(
            "{}/api/transfers/r7-same-id/raw?sha256={}&created_at={}",
            h.base_url,
            item_a.sha256,
            urlencoding_simple(&item_a.created_at)
        ))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(raw_stale.status(), 409);

    // Calling `/ack` with A's snapshot MUST return 409 Conflict AND leave B unacknowledged!
    let ack_stale = h
        .client
        .post(format!(
            "{}/api/transfers/r7-same-id/ack?sha256={}&created_at={}",
            h.base_url,
            item_a.sha256,
            urlencoding_simple(&item_a.created_at)
        ))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ack_stale.status(), 409);
    assert!(
        h.db.get_transfer_row_only("r7-same-id")
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_none(),
        "stale snapshot ACK for A MUST NOT mark replacement B as acknowledged!"
    );

    // Calling `/ack` with B's snapshot succeeds (200) and repeat call is idempotent (200)!
    for _ in 0..2 {
        let ack_b = h
            .client
            .post(format!(
                "{}/api/transfers/r7-same-id/ack?sha256={}&created_at={}",
                h.base_url,
                item_b.sha256,
                urlencoding_simple(&item_b.created_at)
            ))
            .header("X-Device-Token", &dev_token)
            .send()
            .await
            .unwrap();
        assert_eq!(ack_b.status(), 200);
    }
    assert!(
        h.db.get_transfer_row_only("r7-same-id")
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_some()
    );

    // 2. P2 #3: First-time upload of readable 2400x1800 PNG original accompanied by 600x450 `preview` sidecar
    //    MUST record true original 2400x1800 dimensions (NEVER the 600x450 sidecar dimensions)!
    let orig_png_2400 = synthetic_png_bytes(2400, 1800);
    let small_sidecar_600 = synthetic_png_bytes(600, 450);
    let mut mp_orig_vs_sidecar = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"transfer_id\"\r\n\r\nr7-orig-2400-sidecar-600\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"preview\"; filename=\"small_pv.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    mp_orig_vs_sidecar.extend_from_slice(&small_sidecar_600);
    mp_orig_vs_sidecar.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"full_2400.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    mp_orig_vs_sidecar.extend_from_slice(&orig_png_2400);
    mp_orig_vs_sidecar.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let r_orig_vs_sc = h
        .client
        .post(format!("{}/api/quick-send", h.base_url))
        .header("X-Device-Token", &dev_token)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(mp_orig_vs_sidecar)
        .send()
        .await
        .unwrap();
    assert_eq!(r_orig_vs_sc.status(), 201);
    let row_orig_vs_sc = h
        .db
        .get_transfer_row_only("r7-orig-2400-sidecar-600")
        .unwrap()
        .unwrap();
    assert_eq!(
        (row_orig_vs_sc.image_width, row_orig_vs_sc.image_height),
        (Some(2400), Some(1800)),
        "readable 2400x1800 original with 600x450 sidecar MUST record 2400x1800!"
    );

    // 3. P1 #2 (Deterministic barrier): App-owned finalizer completes `exported_path` + `TransferAdded` + `on_inbound_hooks`
    //    when caller future is GUARANTEED dropped while row is inserted in SQLite and export has NOT started!
    let sub_root = h.temp_root.join("r7_cancel_finalize");
    let sub_data = sub_root.join("data");
    let sub_save = sub_root.join("saved");
    std::fs::create_dir_all(&sub_save).unwrap();
    let sub_db = Arc::new(Database::open(&sub_data, &sub_save).unwrap());
    let (sub_tx, mut sub_rx) = broadcast::channel(16);
    let hook_ids: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hook_ids_c = hook_ids.clone();
    let mut sub_eng = TransferEngine::new(
        sub_db.clone(),
        sub_tx.clone(),
        Some(Arc::new(move |it| {
            hook_ids_c.lock().unwrap().push(it.sha256.clone());
        })),
    );
    let entered_barrier = Arc::new(tokio::sync::Notify::new());
    let release_barrier = Arc::new(tokio::sync::Notify::new());
    {
        let entered_c = entered_barrier.clone();
        let release_c = release_barrier.clone();
        sub_eng.set_post_insert_barrier(Some(Arc::new(move || {
            let e = entered_c.clone();
            let r = release_c.clone();
            Box::pin(async move {
                e.notify_one();
                r.notified().await;
            })
        })));
    }
    let big_payload = vec![b'Z'; 128 * 1024];
    let caller_was_dropped = {
        let mut fut = Box::pin(sub_eng.ingest_stream_typed(
            std::io::Cursor::new(big_payload),
            airbridge::transfer::IngestMeta {
                requested_id: Some("r7-cancel-mid-finalize".into()),
                direction: "inbound".into(),
                original_name: Some("cancel_test.bin".into()),
                content_type_hint: Some("application/octet-stream".into()),
                expected_sha256: None,
                expected_size: None,
                device: None,
                channel: "shortcut".into(),
                preview_bytes: None,
            },
        ));
        tokio::select! {
            _ = &mut fut => false,
            _ = entered_barrier.notified() => {
                let mid_row = sub_db.get_transfer_row_only("r7-cancel-mid-finalize").unwrap().unwrap();
                assert!(
                    mid_row.exported_path.is_none(),
                    "must pause right after SQLite insert BEFORE export runs!"
                );
                drop(fut);
                true
            }
        }
    };
    assert!(
        caller_was_dropped,
        "test barrier MUST guarantee caller future was dropped before finalizer ran!"
    );
    release_barrier.notify_one();
    for _ in 0..50 {
        if !hook_ids.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let finalized_row = sub_db
        .get_transfer_row_only("r7-cancel-mid-finalize")
        .unwrap()
        .unwrap();
    assert!(
        finalized_row.exported_path.is_some(),
        "app-owned finalizer MUST complete inbound export even after caller cancellation!"
    );
    assert_eq!(hook_ids.lock().unwrap().len(), 1);
    let ev = sub_rx.try_recv().expect("TransferAdded event must be broadcast!");
    assert!(matches!(ev, airbridge::models::RealtimeEvent::TransferAdded(_)));

    // 4. R8+R9: Stale finalizer for deleted/replaced record A paused AFTER physical export copy is published
    //    on disk (`pre_export_cas_barrier`) and BEFORE CAS writeback MUST:
    //    - NOT overwrite `exported_path` of same-ID replacement B,
    //    - physically roll back A's already-published export copy (`only_from_old_a.bin`),
    //    - emit `TransferDeleted { id, sha256: sha_a, created_at: created_a }` on delete and suppress any stale `TransferAdded(A)`!
    hook_ids.lock().unwrap().clear();
    sub_eng.set_post_insert_barrier(None);
    let entered_a = Arc::new(tokio::sync::Notify::new());
    let release_a = Arc::new(tokio::sync::Notify::new());
    {
        let entered_c = entered_a.clone();
        let release_c = release_a.clone();
        sub_eng.set_pre_export_cas_barrier(Some(Arc::new(move || {
            let e = entered_c.clone();
            let r = release_c.clone();
            Box::pin(async move {
                e.notify_one();
                r.notified().await;
            })
        })));
    }
    let mut plain_eng = sub_eng.clone();
    plain_eng.set_post_insert_barrier(None);
    plain_eng.set_pre_export_cas_barrier(None);

    let payload_a = b"OLD_PAYLOAD_A_FOR_SAME_ID".to_vec();
    let sha_a = sha256_hex(&payload_a);
    let published_a_path = sub_save.join("only_from_old_a.bin");
    {
        let mut fut_a = Box::pin(sub_eng.ingest_stream_typed(
            std::io::Cursor::new(payload_a),
            airbridge::transfer::IngestMeta {
                requested_id: Some("r8-same-id-export-race".into()),
                direction: "inbound".into(),
                original_name: Some("only_from_old_a.bin".into()),
                content_type_hint: Some("application/octet-stream".into()),
                expected_sha256: None,
                expected_size: None,
                device: None,
                channel: "shortcut".into(),
                preview_bytes: None,
            },
        ));
        tokio::select! {
            _ = &mut fut_a => panic!("fut_a must pause at pre_export_cas_barrier!"),
            _ = entered_a.notified() => {
                assert!(
                    published_a_path.is_file(),
                    "pre_export_cas_barrier MUST pause AFTER physical export copy is published on disk!"
                );
                let row_at_barrier = sub_db
                    .get_transfer_row_only("r8-same-id-export-race")
                    .unwrap()
                    .unwrap();
                assert!(
                    row_at_barrier.exported_path.is_none(),
                    "pre_export_cas_barrier MUST pause BEFORE CAS writes exported_path!"
                );
                drop(fut_a);
            }
        }
    }
    let row_a_before_del = sub_db
        .get_transfer_row_only("r8-same-id-export-race")
        .unwrap()
        .unwrap();
    while sub_rx.try_recv().is_ok() {}

    // Delete A via single-transfer delete (verifying full `(id, sha256, created_at)` event payload!)
    assert!(
        plain_eng
            .delete_single_transfer("r8-same-id-export-race", None)
            .await
            .unwrap()
    );
    let del_ev = sub_rx
        .try_recv()
        .expect("delete_single_transfer must emit TransferDeleted immediately!");
    match del_ev {
        airbridge::models::RealtimeEvent::TransferDeleted {
            id,
            sha256,
            created_at,
        } => {
            assert_eq!(id, "r8-same-id-export-race");
            assert_eq!(sha256, sha_a);
            assert_eq!(created_at, row_a_before_del.created_at);
        }
        other => panic!("expected TransferDeleted with snapshot identity, got {other:?}"),
    }

    let mut cfg = sub_db.get_settings().unwrap();
    cfg.auto_save_files = false;
    sub_db.save_settings(&cfg).unwrap();

    let payload_b = b"NEW_PAYLOAD_B_REPLACEMENT_ON_SAME_ID".to_vec();
    let sha_b = sha256_hex(&payload_b);
    let (item_b_race, _) = plain_eng
        .ingest_stream_typed(
            std::io::Cursor::new(payload_b),
            airbridge::transfer::IngestMeta {
                requested_id: Some("r8-same-id-export-race".into()),
                direction: "inbound".into(),
                original_name: Some("new_b.bin".into()),
                content_type_hint: Some("application/octet-stream".into()),
                expected_sha256: None,
                expected_size: None,
                device: None,
                channel: "shortcut".into(),
                preview_bytes: None,
            },
        )
        .await
        .unwrap();
    assert!(item_b_race.exported_path.is_none());
    while sub_rx.try_recv().is_ok() {}
    hook_ids.lock().unwrap().clear();

    // Re-enable `auto_save_files = true` and release A's paused finalizer (whose physical file is still on disk!)
    cfg.auto_save_files = true;
    sub_db.save_settings(&cfg).unwrap();
    release_a.notify_one();
    for _ in 0..100 {
        if !published_a_path.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let b_after_stale_a = sub_db
        .get_transfer_row_only("r8-same-id-export-race")
        .unwrap()
        .unwrap();
    assert_eq!(b_after_stale_a.sha256, sha_b);
    assert!(
        b_after_stale_a.exported_path.is_none(),
        "stale finalizer for A MUST NOT write A's exported_path onto replacement B!"
    );
    assert!(
        !published_a_path.exists(),
        "stale finalizer for A MUST roll back and remove its physically published exported copy!"
    );
    assert!(
        !hook_ids.lock().unwrap().contains(&sha_a),
        "stale finalizer for A MUST NOT fire inbound hook after A was invalidated!"
    );
    assert!(
        sub_rx.try_recv().is_err(),
        "stale finalizer for A MUST NOT broadcast stale TransferAdded!"
    );

    // 5. R9 P2 #1: Windows sharing violation (`MirrorCleanupResult::RetryLater`) during inbound export rollback
    //    MUST persist into `pending_mirror_deletes` with `expected_parent` and delete cleanly on `flush_pending_mirrors()`!
    let entered_lock = Arc::new(tokio::sync::Notify::new());
    let release_lock = Arc::new(tokio::sync::Notify::new());
    {
        let entered_c = entered_lock.clone();
        let release_c = release_lock.clone();
        sub_eng.set_pre_export_cas_barrier(Some(Arc::new(move || {
            let e = entered_c.clone();
            let r = release_c.clone();
            Box::pin(async move {
                e.notify_one();
                r.notified().await;
            })
        })));
    }
    let locked_export_path = sub_save.join("sharing_violation_a2.bin");
    let bystander_path = sub_save.join("user_bystander.txt");
    std::fs::write(&bystander_path, b"USER_FILE_DO_NOT_TOUCH").unwrap();
    let payload_a2 = b"LOCKED_EXPORT_ROLLBACK_PAYLOAD_A2".to_vec();
    {
        let mut fut_a2 = Box::pin(sub_eng.ingest_stream_typed(
            std::io::Cursor::new(payload_a2),
            airbridge::transfer::IngestMeta {
                requested_id: Some("r9-sharing-rollback".into()),
                direction: "inbound".into(),
                original_name: Some("sharing_violation_a2.bin".into()),
                content_type_hint: Some("application/octet-stream".into()),
                expected_sha256: None,
                expected_size: None,
                device: None,
                channel: "shortcut".into(),
                preview_bytes: None,
            },
        ));
        tokio::select! {
            _ = &mut fut_a2 => panic!("fut_a2 must pause at pre_export_cas_barrier!"),
            _ = entered_lock.notified() => {
                assert!(locked_export_path.is_file());
                drop(fut_a2);
            }
        }
    }
    // Hold an OS handle WITHOUT `FILE_SHARE_DELETE` (`share_mode(1 | 2)`) so rollback hits `ERROR_SHARING_VIOLATION` (`RetryLater`)!
    let blocking_reader = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2)
            .open(&locked_export_path)
            .expect("open without FILE_SHARE_DELETE")
    };
    assert!(
        plain_eng
            .delete_single_transfer("r9-sharing-rollback", None)
            .await
            .unwrap()
    );
    release_lock.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert!(
        locked_export_path.is_file(),
        "while external non-delete-sharing handle is held, file remains on disk and must be queued in pending_mirror_deletes!"
    );
    drop(blocking_reader);
    sub_db.flush_pending_mirrors();
    assert!(
        !locked_export_path.exists(),
        "flush_pending_mirrors MUST clean up RetryLater inbound rollback once sharing lock releases!"
    );
    assert!(
        bystander_path.is_file(),
        "unrelated user files in save_dir MUST remain completely untouched!"
    );

    // 6. R9 P2 #2: Snapshot ACK (`POST /api/transfers/:id/ack?sha256=...&created_at=...`) is idempotent (200 OK, never 409)
    //    even across unarchive + repeated / concurrent ACK of the exact same outbound snapshot!
    let (ack_item, _) = h
        .engine
        .ingest_text(
            "R9_IDEMPOTENT_ACK_BODY",
            "outbound",
            Some("r9_ack.txt"),
            None,
            "desktop",
        )
        .await
        .unwrap();
    // Archive then unarchive `ack_item`, then fire two concurrent snapshot ACKs against the HTTP server:
    h.engine
        .update_transfer_meta(&ack_item.id, None, None, None, Some(true))
        .await
        .unwrap();
    h.engine
        .update_transfer_meta(&ack_item.id, None, None, None, Some(false))
        .await
        .unwrap();
    let ack_url = format!(
        "{}/api/transfers/{}/ack?sha256={}&created_at={}",
        h.base_url,
        urlencoding_simple(&ack_item.id),
        urlencoding_simple(&ack_item.sha256),
        urlencoding_simple(&ack_item.created_at),
    );
    let (ack_r1, ack_r2) = tokio::join!(
        h.client
            .post(&ack_url)
            .header("X-Device-Token", &dev_token)
            .send(),
        h.client
            .post(&ack_url)
            .header("X-Device-Token", &dev_token)
            .send()
    );
    let ack_s1 = ack_r1.unwrap().status();
    let ack_s2 = ack_r2.unwrap().status();
    assert_eq!(ack_s1, reqwest::StatusCode::OK);
    assert_eq!(ack_s2, reqwest::StatusCode::OK);

    // 6b. Deterministically traverse the exact unarchive + concurrent ACK second-read (`reread`) branch:
    let (ack_item2, _) = h
        .engine
        .ingest_text(
            "R10_DETERMINISTIC_REREAD_ACK_BODY",
            "outbound",
            Some("r10_ack_reread.txt"),
            None,
            "desktop",
        )
        .await
        .unwrap();
    // Start archived so the first `acknowledge_outbound_snapshot_emitting` returns `None`:
    h.db.update_transfer_meta(&ack_item2.id, None, None, None, Some(true))
        .unwrap();
    let (ack_ev_tx, mut ack_ev_rx) = broadcast::channel(8);
    let db_h1 = h.db.clone();
    let id_h1 = ack_item2.id.clone();
    let db_h2 = h.db.clone();
    let ev_h2 = ack_ev_tx.clone();
    let id_h2 = ack_item2.id.clone();
    let sha_h2 = ack_item2.sha256.clone();
    let cr_h2 = ack_item2.created_at.clone();
    let reread_res = airbridge::server::acknowledge_outbound_snapshot_idempotent_with_hooks(
        &h.db,
        &ack_ev_tx,
        &ack_item2.id,
        &ack_item2.sha256,
        &ack_item2.created_at,
        move || {
            // Unarchive right before `current` read so `current` sees `archived_at == None && acknowledged_at == None`!
            db_h1
                .update_transfer_meta(&id_h1, None, None, None, Some(false))
                .unwrap();
        },
        move || {
            // Concurrent request wins the ACK right before our retry UPDATE runs, forcing retry UPDATE -> `None` -> `reread`!
            let won = db_h2
                .acknowledge_outbound_snapshot_emitting(&id_h2, &sha_h2, &cr_h2, Some(&ev_h2))
                .unwrap();
            assert!(won.is_some());
        },
    )
    .expect("reread branch must return 200 OK TransferItem!");
    assert!(reread_res.acknowledged_at.is_some());
    assert!(ack_ev_rx.try_recv().is_ok(), "winning request emitted 1 TransferUpdated");
    assert!(
        ack_ev_rx.try_recv().is_err(),
        "idempotent reread branch MUST NOT emit a duplicate TransferUpdated!"
    );

    // 7. R10 P1 #1: Desktop single-item DELETE, PATCH (pin/archive), and POST /rotate with `(sha256, created_at)`
    //    MUST return 409 Conflict (and NEVER delete/mutate replacement B) if B replaced A on the same ID!
    let (desk_a, _) = h
        .engine
        .ingest_text_with_meta_typed(
            "DESKTOP_OLD_A_BODY",
            "outbound",
            Some("desk_a.txt"),
            None,
            "desktop",
            Some("r10-desk-same-id".into()),
            None,
            None,
        )
        .await
        .unwrap();
    h.engine
        .delete_single_transfer("r10-desk-same-id", Some((&desk_a.sha256, &desk_a.created_at)))
        .await
        .unwrap();
    let (desk_b, _) = h
        .engine
        .ingest_text_with_meta_typed(
            "DESKTOP_NEW_B_BODY",
            "outbound",
            Some("desk_b.txt"),
            None,
            "desktop",
            Some("r10-desk-same-id".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_ne!(desk_a.sha256, desk_b.sha256);

    // Stale DELETE for A's snapshot MUST return 409 and keep B intact!
    let stale_del = h
        .client
        .delete(format!(
            "{}/api/transfers/r10-desk-same-id?sha256={}&created_at={}",
            h.base_url,
            desk_a.sha256,
            urlencoding_simple(&desk_a.created_at),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_del.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        h.db.get_transfer_row_only("r10-desk-same-id")
            .unwrap()
            .unwrap()
            .sha256,
        desk_b.sha256
    );

    // Stale PATCH (pin) for A's snapshot MUST return 409 and leave B unpinned!
    let stale_patch = h
        .client
        .patch(format!("{}/api/transfers/r10-desk-same-id", h.base_url))
        .json(&serde_json::json!({
            "pinned": true,
            "expected_sha256": desk_a.sha256,
            "expected_created_at": desk_a.created_at,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_patch.status(), reqwest::StatusCode::CONFLICT);
    assert!(
        !h.db
            .get_transfer_row_only("r10-desk-same-id")
            .unwrap()
            .unwrap()
            .pinned
    );

    // Stale POST /rotate for A's snapshot MUST return 409 and leave B rotation_deg == 0!
    let stale_rot = h
        .client
        .post(format!("{}/api/transfers/r10-desk-same-id/rotate", h.base_url))
        .json(&serde_json::json!({
            "delta": 90,
            "expected_sha256": desk_a.sha256,
            "expected_created_at": desk_a.created_at,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_rot.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        h.db.get_transfer_row_only("r10-desk-same-id")
            .unwrap()
            .unwrap()
            .rotation_deg,
        0
    );

    // Matching PATCH and DELETE for B's snapshot MUST succeed (200 OK)!
    let ok_patch = h
        .client
        .patch(format!("{}/api/transfers/r10-desk-same-id", h.base_url))
        .json(&serde_json::json!({
            "pinned": true,
            "expected_sha256": desk_b.sha256,
            "expected_created_at": desk_b.created_at,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_patch.status(), reqwest::StatusCode::OK);
    let ok_del = h
        .client
        .delete(format!(
            "{}/api/transfers/r10-desk-same-id?sha256={}&created_at={}",
            h.base_url,
            desk_b.sha256,
            urlencoding_simple(&desk_b.created_at),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_del.status(), reqwest::StatusCode::OK);
    assert!(h.db.get_transfer_row_only("r10-desk-same-id").unwrap().is_none());

    // 8. R10 P2 #2: `enqueue_pending_export_rollback_with_parent` surfaces SQLite write failure (`Err`) instead of silently dropping!
    {
        let full_dir = h.temp_root.join("r10_sqlite_err_probe");
        let full_db = Database::open(&full_dir, &sub_save).unwrap();
        // Force SQLite read-only (`query_only = ON`) on the underlying file via a temporary connection? Note WAL `query_only` is per-conn,
        // whereas setting a `BEFORE INSERT` trigger on `pending_mirror_deletes` deterministically triggers `RAISE(ABORT, ...)` on `full_db.conn`!
        {
            let raw_conn = rusqlite::Connection::open(full_dir.join("airbridge.sqlite3")).unwrap();
            raw_conn
                .execute_batch(
                    "CREATE TRIGGER fail_pm_insert BEFORE INSERT ON pending_mirror_deletes
                     BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;",
                )
                .unwrap();
        }
        let err_res = full_db.enqueue_pending_export_rollback_with_parent(
            "C:\\fake\\export.bin",
            "C:\\fake",
            128,
            Some(&desk_a.sha256),
            None,
        );
        assert!(
            err_res.is_err(),
            "enqueue_pending_export_rollback_with_parent MUST propagate SQLite write error!"
        );
        {
            let raw_conn = rusqlite::Connection::open(full_dir.join("airbridge.sqlite3")).unwrap();
            raw_conn
                .execute_batch("DROP TRIGGER fail_pm_insert;")
                .unwrap();
        }
        let ok_res = full_db.enqueue_pending_export_rollback_with_parent(
            "C:\\fake\\export.bin",
            "C:\\fake",
            128,
            Some(&desk_a.sha256),
            None,
        );
        assert!(ok_res.is_ok());
    }

    // 9. R11 P1 #1: Snapshot-bound `POST /api/transfers/batch` (`items: [{ id, sha256, created_at }]`)
    //    MUST NOT delete or archive replacement `B` (or `B`'s blob) if `B` replaced `A` on the same ID!
    let (batch_a, _) = h
        .engine
        .ingest_text_with_meta_typed(
            "R11_BATCH_OLD_A_PAYLOAD",
            "outbound",
            Some("r11_batch_a.txt"),
            None,
            "desktop",
            Some("r11-batch-same-id".into()),
            None,
            None,
        )
        .await
        .unwrap();
    h.engine
        .delete_single_transfer(
            "r11-batch-same-id",
            Some((&batch_a.sha256, &batch_a.created_at)),
        )
        .await
        .unwrap();
    let (batch_b, _) = h
        .engine
        .ingest_text_with_meta_typed(
            "R11_BATCH_NEW_B_PAYLOAD",
            "outbound",
            Some("r11_batch_b.txt"),
            None,
            "desktop",
            Some("r11-batch-same-id".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_ne!(batch_a.sha256, batch_b.sha256);

    let stale_batch_arch = h
        .client
        .post(format!("{}/api/transfers/batch", h.base_url))
        .json(&serde_json::json!({
            "action": "archive",
            "items": [{
                "id": "r11-batch-same-id",
                "sha256": batch_a.sha256,
                "created_at": batch_a.created_at,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_batch_arch.status(), reqwest::StatusCode::OK);
    let stale_arch_json: serde_json::Value = stale_batch_arch.json().await.unwrap();
    assert_eq!(stale_arch_json["changed"], 0);
    assert!(
        h.db.get_transfer_row_only("r11-batch-same-id")
            .unwrap()
            .unwrap()
            .archived_at
            .is_none()
    );

    let stale_batch_del = h
        .client
        .post(format!("{}/api/transfers/batch", h.base_url))
        .json(&serde_json::json!({
            "action": "delete",
            "items": [{
                "id": "r11-batch-same-id",
                "sha256": batch_a.sha256,
                "created_at": batch_a.created_at,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_batch_del.status(), reqwest::StatusCode::OK);
    let stale_del_json: serde_json::Value = stale_batch_del.json().await.unwrap();
    assert_eq!(stale_del_json["changed"], 0);
    let surviving_b = h
        .db
        .get_transfer_row_only("r11-batch-same-id")
        .unwrap()
        .expect("replacement B must survive stale batch delete of A!");
    assert_eq!(surviving_b.sha256, batch_b.sha256);
    assert!(
        std::path::Path::new(&surviving_b.stored_path).is_file(),
        "replacement B blob must NOT be unlinked by stale batch delete of A!"
    );

    let ok_batch_del = h
        .client
        .post(format!("{}/api/transfers/batch", h.base_url))
        .json(&serde_json::json!({
            "action": "delete",
            "items": [{
                "id": "r11-batch-same-id",
                "sha256": batch_b.sha256,
                "created_at": batch_b.created_at,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_batch_del.status(), reqwest::StatusCode::OK);
    let ok_del_json: serde_json::Value = ok_batch_del.json().await.unwrap();
    assert_eq!(ok_del_json["changed"], 1);
    assert!(h.db.get_transfer_row_only("r11-batch-same-id").unwrap().is_none());

    // 10. R11 Perf/Concurrency #1: Concurrent `POST /api/transfers/:id/rotate` (`delta: 90` + `delta: 90`)
    //     MUST atomically accumulate `0 -> 180` in SQLite without lost updates!
    let (rot_item, _) = h
        .engine
        .ingest_text(
            "R11_CONCURRENT_ROTATE_TARGET",
            "outbound",
            Some("r11_rot.txt"),
            None,
            "desktop",
        )
        .await
        .unwrap();
    let rot_url = format!(
        "{}/api/transfers/{}/rotate",
        h.base_url,
        urlencoding_simple(&rot_item.id)
    );
    let rot_body = serde_json::json!({
        "delta": 90,
        "expected_sha256": rot_item.sha256,
        "expected_created_at": rot_item.created_at,
    });
    let (rot_r1, rot_r2) = tokio::join!(
        h.client.post(&rot_url).json(&rot_body).send(),
        h.client.post(&rot_url).json(&rot_body).send()
    );
    assert_eq!(rot_r1.unwrap().status(), reqwest::StatusCode::OK);
    assert_eq!(rot_r2.unwrap().status(), reqwest::StatusCode::OK);
    assert_eq!(
        h.db.get_transfer_row_only(&rot_item.id)
            .unwrap()
            .unwrap()
            .rotation_deg,
        180,
        "two concurrent +90 rotations must yield 180, never 90!"
    );

    // 11. R11 P1 #3 + R12 Self-Audit: Snapshot-bound `GET /raw?download=1&sha256=...&created_at=...`
    //     and `GET /preview?sha256=...&created_at=...` return 409 Conflict on same-ID replacement B
    //     and NEVER auto-acknowledge B!
    let (dl_a, _) = h
        .engine
        .ingest_stream_typed(
            std::io::Cursor::new(b"OLD_DOWNLOAD_BIN_A".to_vec()),
            airbridge::transfer::IngestMeta {
                requested_id: Some("r11-dl-same-id".into()),
                direction: "outbound".into(),
                original_name: Some("dl_a.bin".into()),
                content_type_hint: Some("application/octet-stream".into()),
                expected_sha256: None,
                expected_size: None,
                device: None,
                channel: "desktop".into(),
                preview_bytes: None,
            },
        )
        .await
        .unwrap();
    h.engine
        .delete_single_transfer("r11-dl-same-id", Some((&dl_a.sha256, &dl_a.created_at)))
        .await
        .unwrap();
    let (dl_b, _) = h
        .engine
        .ingest_stream_typed(
            std::io::Cursor::new(b"NEW_DOWNLOAD_BIN_B".to_vec()),
            airbridge::transfer::IngestMeta {
                requested_id: Some("r11-dl-same-id".into()),
                direction: "outbound".into(),
                original_name: Some("dl_b.bin".into()),
                content_type_hint: Some("application/octet-stream".into()),
                expected_sha256: None,
                expected_size: None,
                device: None,
                channel: "desktop".into(),
                preview_bytes: None,
            },
        )
        .await
        .unwrap();
    let stale_dl_res = h
        .client
        .get(format!(
            "{}/api/transfers/r11-dl-same-id/raw?download=1&sha256={}&created_at={}",
            h.base_url,
            dl_a.sha256,
            urlencoding_simple(&dl_a.created_at),
        ))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(stale_dl_res.status(), reqwest::StatusCode::CONFLICT);
    assert!(
        h.db.get_transfer_row_only("r11-dl-same-id")
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_none(),
        "409 snapshot conflict on /raw?download=1 MUST NOT auto-acknowledge replacement B!"
    );
    let stale_pv_res = h
        .client
        .get(format!(
            "{}/api/transfers/r11-dl-same-id/preview?sha256={}&created_at={}",
            h.base_url,
            dl_a.sha256,
            urlencoding_simple(&dl_a.created_at),
        ))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(stale_pv_res.status(), reqwest::StatusCode::CONFLICT);

    let ok_dl_res = h
        .client
        .get(format!(
            "{}/api/transfers/r11-dl-same-id/raw?download=1&sha256={}&created_at={}",
            h.base_url,
            dl_b.sha256,
            urlencoding_simple(&dl_b.created_at),
        ))
        .header("X-Device-Token", &dev_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_dl_res.status(), reqwest::StatusCode::OK);
    assert_eq!(ok_dl_res.bytes().await.unwrap().as_ref(), b"NEW_DOWNLOAD_BIN_B");
    assert!(
        h.db.get_transfer_row_only("r11-dl-same-id")
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_some()
    );

    // 12. R11 Boundary #4: `unpersisted_rollbacks` capped-backoff worker retains RetryLater items across
    //     transient SQLite write failures and automatically cleans up once SQLite/file lock recovers!
    {
        let rb_data = h.temp_root.join("r11_rb_worker_data");
        let rb_save = h.temp_root.join("r11_rb_worker_save");
        std::fs::create_dir_all(&rb_save).unwrap();
        let rb_db = Arc::new(Database::open(&rb_data, &rb_save).unwrap());
        let mut s = rb_db.get_settings().unwrap();
        s.auto_save_files = true;
        s.save_dir = rb_save.to_string_lossy().into_owned();
        rb_db.save_settings(&s).unwrap();

        let (rb_ev_tx, _) = broadcast::channel(32);
        let rb_entered = Arc::new(tokio::sync::Notify::new());
        let rb_release = Arc::new(tokio::sync::Notify::new());
        let rb_ent_c = rb_entered.clone();
        let rb_rel_c = rb_release.clone();

        let mut rb_eng = TransferEngine::new(rb_db.clone(), rb_ev_tx.clone(), None);
        rb_eng.set_pre_export_cas_barrier(Some(Arc::new(move || {
            let ent = rb_ent_c.clone();
            let rel = rb_rel_c.clone();
            Box::pin(async move {
                ent.notify_one();
                rel.notified().await;
            })
        })));
        let rb_plain_eng = Arc::new(TransferEngine::new(rb_db.clone(), rb_ev_tx, None));
        let rb_eng = Arc::new(rb_eng);
        let rb_eng_ingest = rb_eng.clone();

        let rb_task = tokio::spawn(async move {
            rb_eng_ingest
                .ingest_stream_typed(
                    std::io::Cursor::new(b"UNPERSISTED_ROLLBACK_BYTES".to_vec()),
                    airbridge::transfer::IngestMeta {
                        requested_id: Some("r11-unpersisted-rb".into()),
                        direction: "inbound".into(),
                        original_name: Some("rb_worker.bin".into()),
                        content_type_hint: Some("application/octet-stream".into()),
                        expected_sha256: None,
                        expected_size: None,
                        device: None,
                        channel: "shortcut".into(),
                        preview_bytes: None,
                    },
                )
                .await
        });

        rb_entered.notified().await;
        let rb_export_path = rb_save.join("rb_worker.bin");
        assert!(rb_export_path.is_file());
        let rb_lock_handle = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1 | 2)
                .open(&rb_export_path)
                .expect("hold non-delete-sharing handle")
        };
        // Inject transient SQLite failure on `pending_mirror_deletes` BEFORE releasing CAS barrier:
        {
            let raw_conn = rusqlite::Connection::open(rb_data.join("airbridge.sqlite3")).unwrap();
            raw_conn
                .execute_batch(
                    "CREATE TRIGGER fail_rb_pm BEFORE INSERT ON pending_mirror_deletes
                     BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;",
                )
                .unwrap();
        }
        assert!(
            rb_plain_eng
                .delete_single_transfer("r11-unpersisted-rb", None)
                .await
                .unwrap()
        );
        rb_release.notify_one();
        let _ = rb_task.await.unwrap();
        // Let worker hit at least 2 failed attempts while both SQLite trigger and file lock are active:
        tokio::time::sleep(std::time::Duration::from_millis(190)).await;
        assert!(rb_export_path.is_file());

        // Now recover SQLite and release the external file handle -> worker MUST clean up automatically!
        {
            let raw_conn = rusqlite::Connection::open(rb_data.join("airbridge.sqlite3")).unwrap();
            raw_conn.execute_batch("DROP TRIGGER fail_rb_pm;").unwrap();
        }
        drop(rb_lock_handle);
        for _ in 0..25 {
            if !rb_export_path.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        assert!(
            !rb_export_path.exists(),
            "unpersisted_rollbacks worker MUST clean up RetryLater export once SQLite & handle recover!"
        );
        rb_eng.abort_background_tasks();
        rb_plain_eng.abort_background_tasks();
    }

    // 13. R12 P2 #7: SQLite `LIKE` search escapes `_`, `%`, and `\` so literal substring queries
    //     match frontend `.includes()` 1-to-1 while preserving `idx_transfers_active_cursor`!
    let (_wild_false_pos, _) = h
        .engine
        .ingest_text(
            "plain_unrelated_body",
            "outbound",
            Some("r12_docXinvoice_99.txt"),
            None,
            "desktop",
        )
        .await
        .unwrap();
    let (wild_exact, _) = h
        .engine
        .ingest_text(
            "plain_unrelated_body",
            "outbound",
            Some("r12_doc_invoice_99.txt"),
            None,
            "desktop",
        )
        .await
        .unwrap();
    let search_res: Vec<serde_json::Value> = h
        .client
        .get(format!(
            "{}/api/transfers?q=r12_doc_invoice_99&summary=1",
            h.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_res.len(), 1);
    assert_eq!(search_res[0]["id"].as_str(), Some(wild_exact.id.as_str()));
    let plan_lines = h
        .db
        .explain_list_transfers_plan(
            None,
            None,
            Some("r12_doc_invoice_99"),
            100,
            0,
            Some(false),
            None,
        )
        .unwrap();
    assert!(
        plan_lines
            .iter()
            .any(|l| l.contains("idx_transfers_active_cursor")),
        "ESCAPEd LIKE query MUST still use idx_transfers_active_cursor, got: {plan_lines:?}"
    );

    // 14. R12 P2 #8: Explicit empty snapshot parameters (`sha256=`, `sha256=&created_at=`, `expected_sha256: ""`)
    //     MUST return 400 Bad Request and NEVER downgrade to unconditional execution or auto-ACK!
    let (empty_snap_item, _) = h
        .engine
        .ingest_stream_typed(
            std::io::Cursor::new(b"R12_EMPTY_SNAP_GUARD_BIN".to_vec()),
            airbridge::transfer::IngestMeta {
                requested_id: Some("r12-empty-snap".into()),
                direction: "outbound".into(),
                original_name: Some("r12_empty_snap.bin".into()),
                content_type_hint: Some("application/octet-stream".into()),
                expected_sha256: None,
                expected_size: None,
                device: None,
                channel: "desktop".into(),
                preview_bytes: None,
            },
        )
        .await
        .unwrap();
    for bad_qs in ["download=1&sha256=", "download=1&sha256=&created_at="] {
        let bad_raw = h
            .client
            .get(format!(
                "{}/api/transfers/{}/raw?{bad_qs}",
                h.base_url, empty_snap_item.id
            ))
            .header("X-Device-Token", &dev_token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            bad_raw.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "explicit empty snapshot query `{bad_qs}` must be rejected with 400!"
        );
    }
    assert!(
        h.db.get_transfer_row_only(&empty_snap_item.id)
            .unwrap()
            .unwrap()
            .acknowledged_at
            .is_none(),
        "rejected empty-snapshot download MUST NOT auto-ACK item!"
    );
    let bad_del = h
        .client
        .delete(format!(
            "{}/api/transfers/{}?sha256=&created_at=",
            h.base_url, empty_snap_item.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_del.status(), reqwest::StatusCode::BAD_REQUEST);
    let bad_patch = h
        .client
        .patch(format!("{}/api/transfers/{}", h.base_url, empty_snap_item.id))
        .json(&serde_json::json!({
            "pinned": true,
            "expected_sha256": "",
            "expected_created_at": "",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_patch.status(), reqwest::StatusCode::BAD_REQUEST);

    // 15. R13 P2 #6: Conditional & generation-ordered rollback persistence NEVER clobbers newer generation B (`fidB`) with stale A (`fidA`)!
    {
        let rb_dir = h.db.data_dir.join("r13_rb_guard");
        std::fs::create_dir_all(&rb_dir).unwrap();
        let rb_db = airbridge::db::Database::open(&rb_dir, &rb_dir).unwrap();
        let shared_mirror = rb_dir.join("shared_slot.bin").to_string_lossy().into_owned();
        let parent_str = rb_dir.to_string_lossy().into_owned();
        rb_db
            .enqueue_pending_export_rollback_with_parent_seq(
                &shared_mirror,
                &parent_str,
                2048,
                Some(&"b".repeat(64)),
                Some("vol1:idxB"),
                200,
            )
            .unwrap();
        // Stale background retry A (even with higher retry timestamp, different file_id) MUST return Ok(false):
        let cond_stale_a = rb_db
            .enqueue_pending_export_rollback_if_absent_or_same(
                &shared_mirror,
                &parent_str,
                1024,
                Some(&"a".repeat(64)),
                Some("vol1:idxA"),
                Some(250),
            )
            .unwrap();
        assert!(!cond_stale_a, "stale retry A must NOT overwrite newer persisted B!");
        // Paused synchronous path A with older op_seq (150 < 200) MUST ALSO leave B untouched:
        rb_db
            .enqueue_pending_export_rollback_with_parent_seq(
                &shared_mirror,
                &parent_str,
                1024,
                Some(&"a".repeat(64)),
                Some("vol1:idxA"),
                150,
            )
            .unwrap();
        // Same-identity refresh on B with op_seq >= 200 MUST return Ok(true):
        let cond_same_b = rb_db
            .enqueue_pending_export_rollback_if_absent_or_same(
                &shared_mirror,
                &parent_str,
                2048,
                Some(&"b".repeat(64)),
                Some("vol1:idxB"),
                Some(210),
            )
            .unwrap();
        assert!(cond_same_b, "same-identity B refresh must succeed while B is still intact!");
        let raw_conn = rusqlite::Connection::open(rb_dir.join("airbridge.sqlite3")).unwrap();
        let (stored_fid, stored_sha, stored_seq): (String, String, i64) = raw_conn
            .query_row(
                "SELECT expected_file_id, expected_sha256, op_seq FROM pending_mirror_deletes WHERE mirror_path = ?1",
                rusqlite::params![shared_mirror],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(stored_fid, "vol1:idxB");
        assert_eq!(stored_sha, "b".repeat(64));
        assert_eq!(stored_seq, 210);
    }

    // 16. R13 Query Consistency #1: SQLite ASCII case-insensitive LIKE on `name` + `text_preview` (280 chars)
    let long_body_r13 = format!("{}TAIL_ONLY_NEEDLE_R13", "p".repeat(300));
    let (accent_item, _) = h
        .engine
        .ingest_text(
            &long_body_r13,
            "outbound",
            Some("r13_É_accent.txt"),
            None,
            "desktop",
        )
        .await
        .unwrap();
    let lower_accent_res: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?q=r13_%C3%A9_accent&summary=1", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        lower_accent_res.is_empty(),
        "non-ASCII lowercase `é` must not false-match `É` under SQLite ASCII LIKE!"
    );
    let exact_accent_res: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?q=r13_%C3%89_accent&summary=1", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exact_accent_res.len(), 1);
    assert_eq!(exact_accent_res[0]["id"].as_str(), Some(accent_item.id.as_str()));
    let tail_res: Vec<serde_json::Value> = h
        .client
        .get(format!("{}/api/transfers?q=TAIL_ONLY_NEEDLE_R13&summary=1", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(tail_res.is_empty(), ">280-char body suffix outside text_preview must return 0 rows!");

    sub_eng.abort_background_tasks();
}

async fn inbound_fixture(h: &TestHarness, name: &str) -> (airbridge::models::TransferItem, PathBuf) {
    let (item, _) = h.engine.ingest_stream(
        &b"file"[..],
        airbridge::transfer::IngestMeta {
            requested_id: None,
            direction: "inbound".into(),
            original_name: Some(name.to_string()),
            content_type_hint: Some("application/octet-stream".into()),
            expected_sha256: None,
            expected_size: Some(4),
            device: None,
            channel: "shortcut".into(),
            preview_bytes: None,
        },
    ).await.unwrap();
    let path = PathBuf::from(item.exported_path.as_ref().unwrap());
    assert_eq!(path.parent(), Some(h.save_dir.as_path()));
    assert_eq!(std::fs::read(&path).unwrap(), b"file");
    (item, path)
}

fn snapshot(item: &airbridge::models::TransferItem) -> serde_json::Value {
    serde_json::json!({"id": item.id, "sha256": item.sha256, "created_at": item.created_at})
}

async fn delete_fixture(
    h: &TestHarness,
    item: &airbridge::models::TransferItem,
    recycle: bool,
) -> serde_json::Value {
    let response = h.client
        .delete(format!("{}/api/transfers/{}", h.base_url, item.id))
        .header("X-AirBridge-Instance", &h.instance_token)
        .query(&[("sha256", item.sha256.as_str()), ("created_at", item.created_at.as_str()),
                 ("recycle_inbound", if recycle { "true" } else { "false" })])
        .send().await.unwrap();
    assert_eq!(response.status(), 200);
    let json: serde_json::Value = response.json().await.unwrap();
    assert_eq!(json["ok"], true);
    assert!(h.db.get_transfer_row_only(&item.id).unwrap().is_none());
    json["local"].clone()
}

#[tokio::test]
async fn e2e_inbound_recycle_requires_snapshot_and_explicit_consent() {
    let h = TestHarness::start().await;
    let (item, path) = inbound_fixture(&h, "record-only.bin").await;
    let url = format!("{}/api/transfers/{}", h.base_url, item.id);
    let denied = h.client.delete(format!("{url}?recycle_inbound=true"))
        .header("X-AirBridge-Instance", &h.instance_token).send().await.unwrap();
    assert_eq!(denied.status(), 400);
    let denied = h.client.post(format!("{}/api/transfers/batch", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({"action":"delete","ids":[item.id],"recycle_inbound":true}))
        .send().await.unwrap();
    assert_eq!(denied.status(), 400);
    let stale = h.client.delete(format!("{url}?recycle_inbound=true&sha256=wrong&created_at=wrong"))
        .header("X-AirBridge-Instance", &h.instance_token).send().await.unwrap();
    assert_eq!(stale.status(), 409);
    assert!(h.db.get_transfer_row_only(&item.id).unwrap().is_some());
    assert_eq!(delete_fixture(&h, &item, false).await, serde_json::json!({
        "recycled":0, "modified":0, "in_use":0, "missing":0, "shared":0, "skipped":0
    }));
    assert_eq!(std::fs::read(&path).unwrap(), b"file");

    let (legacy, legacy_path) = inbound_fixture(&h, "legacy.bin").await;
    let res = h.client.delete(format!("{}/api/transfers/{}", h.base_url, legacy.id))
        .header("X-AirBridge-Instance", &h.instance_token).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(std::fs::read(legacy_path).unwrap(), b"file");

    let (dav, dav_path) = inbound_fixture(&h, "dav-retained.bin").await;
    let res = h.client.delete(format!("{}/dav/{}/{}", h.base_url, urlencoding_simple("发往电脑"), dav.name))
        .header("X-AirBridge-Instance", &h.instance_token).send().await.unwrap();
    assert_eq!(res.status(), 204);
    assert!(h.db.get_transfer_row_only(&dav.id).unwrap().is_none());
    assert_eq!(std::fs::read(dav_path).unwrap(), b"file");

    let source = h.temp_root.join("original.bin");
    std::fs::write(&source, b"outbound").unwrap();
    let outgoing = h.engine.ingest_local_path(&source, "desktop").await.unwrap();
    let mirror = PathBuf::from(outgoing.exported_path.as_ref().unwrap());
    assert_ne!(mirror, source);
    assert!(mirror.is_file() && outgoing.acknowledged_at.is_none());
    assert_eq!(delete_fixture(&h, &outgoing, true).await["recycled"], 0);
    assert_eq!(std::fs::read(source).unwrap(), b"outbound");
    assert!(!mirror.exists());
}

#[tokio::test]
async fn e2e_inbound_recycle_preserves_edits_replacements_and_locked_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let h = TestHarness::start().await;
    for (name, edit) in [("same-size.bin", &b"edit"[..]), ("resized.bin", &b"long edit"[..])] {
        let (item, path) = inbound_fixture(&h, name).await;
        std::fs::write(&path, edit).unwrap();
        assert_eq!(delete_fixture(&h, &item, true).await["modified"], 1);
        assert_eq!(std::fs::read(path).unwrap(), edit);
    }
    let (item, path) = inbound_fixture(&h, "replaced.bin").await;
    std::fs::rename(&path, h.save_dir.join("moved-original.bin")).unwrap();
    std::fs::write(&path, b"file").unwrap();
    assert_eq!(delete_fixture(&h, &item, true).await["modified"], 1);
    assert_eq!(std::fs::read(path).unwrap(), b"file");

    let (item, path) = inbound_fixture(&h, "locked.bin").await;
    let handle = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    let local = tokio::time::timeout(std::time::Duration::from_secs(5), delete_fixture(&h, &item, true))
        .await.expect("must not wait for the user to close the file");
    assert_eq!(local["in_use"], 1);
    drop(handle);
    h.db.flush_pending_mirrors();
    assert_eq!(std::fs::read(path).unwrap(), b"file");

    let (item, path) = inbound_fixture(&h, "hardlink.bin").await;
    std::fs::hard_link(&path, h.save_dir.join("second-link.bin")).unwrap();
    assert_eq!(delete_fixture(&h, &item, true).await["skipped"], 1);
    assert_eq!(std::fs::read(path).unwrap(), b"file");

    let (item, path) = inbound_fixture(&h, "no-identity.bin").await;
    let conn = rusqlite::Connection::open(h.temp_root.join("data").join("airbridge.sqlite3")).unwrap();
    conn.execute("UPDATE transfers SET exported_file_id = NULL WHERE id = ?1", [&item.id]).unwrap();
    drop(conn);
    assert_eq!(delete_fixture(&h, &item, true).await["skipped"], 1);
    assert_eq!(std::fs::read(path).unwrap(), b"file");
}

#[tokio::test]
async fn e2e_inbound_recycle_counts_archived_references_and_unique_batch_files() {
    let h = TestHarness::start().await;
    // A path-only archived reference with no file ID, plus an ID-only reference
    // whose old name no longer exists. Either must protect the surviving export.
    for by_id in [false, true] {
        let (item, path) = inbound_fixture(&h, if by_id { "by-id.bin" } else { "by-path.bin" }).await;
        let mut archived = item.clone();
        archived.id = Uuid::new_v4().to_string();
        archived.archived_at = Some(item.created_at.clone());
        let other = h.save_dir.join("temporary-alias.bin");
        std::fs::rename(&path, &other).unwrap();
        archived.exported_path = Some(if by_id {
            other.to_string_lossy().into_owned()
        } else {
            path.to_string_lossy().to_uppercase().replace('\\', "/")
        });
        h.db.insert_transfer(&archived).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(delete_fixture(&h, &item, true).await["shared"], 1);
        assert_eq!(std::fs::read(path).unwrap(), b"file");
    }

    let (item, path) = inbound_fixture(&h, "shared-batch.bin").await;
    let mut second = item.clone();
    second.id = Uuid::new_v4().to_string();
    h.db.insert_transfer(&second).unwrap();
    std::fs::write(&path, b"edit").unwrap();
    let (missing, absent) = inbound_fixture(&h, "absent.bin").await;
    std::fs::rename(&absent, h.save_dir.join("renamed.bin")).unwrap();
    let res = h.client.post(format!("{}/api/transfers/batch", h.base_url))
        .header("X-AirBridge-Instance", &h.instance_token)
        .json(&serde_json::json!({
            "action":"delete", "recycle_inbound":true,
            "items":[snapshot(&item),snapshot(&second),snapshot(&missing),snapshot(&item)]
        })).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["changed"], 3);
    assert_eq!(body["local"], serde_json::json!({
        "recycled":0, "modified":1, "in_use":0, "missing":1, "shared":0, "skipped":0
    }));
    assert_eq!(std::fs::read(path).unwrap(), b"edit");

    // Opt in for one real Shell operation only. Ordinary runs leave the bin untouched.
    if std::env::var("AIRBRIDGE_TEST_RECYCLE_ONCE").as_deref() == Ok("1") {
        let name = format!("airbridge-smoke-{}.bin", Uuid::new_v4());
        let (item, path) = inbound_fixture(&h, &name).await;
        let local = delete_fixture(&h, &item, true).await;
        assert_eq!(local["recycled"], 1, "unexpected Shell result: {local}");
        assert!(!path.exists());
    }
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
