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

struct TestHarness {
    base_url: String,
    instance_token: String,
    temp_root: PathBuf,
    save_dir: PathBuf,
    db: Arc<Database>,
    engine: Arc<TransferEngine>,
    client: reqwest::Client,
}

impl TestHarness {
    async fn start() -> Self {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("airbridge-test-{}", Uuid::new_v4()));
        let data_dir = temp_root.join("data");
        let save_dir = temp_root.join("saved");
        std::fs::create_dir_all(&save_dir).unwrap();

        let db = Arc::new(Database::open(&data_dir, &save_dir).unwrap());
        let mut s = db.get_settings().unwrap();
        s.listen_lan = false; // bind 127.0.0.1 ephemeral port for clean isolated test
        s.port = 0;
        s.capsule_banner = false;
        s.auto_clipboard = false;
        s.auto_save_files = true;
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
            asset_lookup: None,
            controller: controller.clone(),
            logger,
        };

        let port = controller.start_or_reload(state, false, 0).await.unwrap();
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            instance_token,
            temp_root,
            save_dir,
            db,
            engine,
            client: reqwest::Client::new(),
        }
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.temp_root);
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
    // Re-opening Database runs startup flush_pending_mirrors
    let reopened = Database::open(&h.temp_root.join("data"), &h.save_dir).unwrap();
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
