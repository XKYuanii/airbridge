use airbridge::db::Database;
use airbridge::server::{AppState, ServerController};
use airbridge::transfer::TransferEngine;
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;

#[tokio::main]
async fn main() {
    let data_dir = env::var("AIRBRIDGE_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| env::temp_dir().join("airbridge-qa-data"));
    let save_dir = data_dir.join("saved");
    let frontend_dist = env::var("AIRBRIDGE_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../frontend/dist"));
    let instance_token = env::var("AIRBRIDGE_INSTANCE_TOKEN").unwrap_or_else(|_| "qa-local-token".into());
    let port: u16 = env::var("AIRBRIDGE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);

    std::fs::create_dir_all(&save_dir).unwrap();
    let db = Arc::new(Database::open(&data_dir, &save_dir).unwrap());
    let mut s = db.get_settings().unwrap();
    s.listen_lan = false;
    s.capsule_banner = true;
    s.auto_clipboard = true;
    db.save_settings(&s).unwrap();

    let (events_tx, _) = broadcast::channel(128);
    let engine = Arc::new(TransferEngine::new(db.clone(), events_tx.clone(), None));
    let controller = Arc::new(ServerController::new());

    let logger = Arc::new(airbridge::reqlog::RequestLogger::new(&data_dir));
    let state = AppState {
        db: db.clone(),
        engine,
        events: events_tx,
        instance_token,
        mdns_host: "studio-pc.local".into(),
        frontend_dist: Some(frontend_dist),
        asset_lookup: None,
        clipboard_writer: None,
        controller: controller.clone(),
        logger,
    };

    let db_for_port = db.clone();
    let bound_port = controller.start_or_reload(state, false, port).await.unwrap();
    if let Ok(mut saved) = db_for_port.get_settings() {
        saved.port = bound_port;
        let _ = db_for_port.save_settings(&saved);
    }
    println!("AIRBRIDGE_READY http://127.0.0.1:{bound_port}");
    std::future::pending::<()>().await;
}
