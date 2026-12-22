pub mod bark;
pub mod db;
pub mod mdns;
pub mod models;
pub mod qr;
pub mod reqlog;
pub mod server;
pub mod transfer;
pub mod webdav;
pub mod win_shell;

use db::{sha256_hex, Database};
use models::{CapsulePayload, RealtimeEvent, RuntimeInfo, TransferItem};
use server::{AppState, AssetLookup, ServerController};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tauri::menu::MenuBuilder;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, State, WebviewWindow, WindowEvent};
use tokio::sync::broadcast;
use transfer::TransferEngine;
use uuid::Uuid;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenProcess, SetEvent, WaitForSingleObject, INFINITE,
    PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_ENTRY: &str = "AirBridgeDesktop";

#[derive(Default, Clone, Copy)]
struct WindowDragGate {
    doc_gen: u64,
    max_seen_seq: u64,
    canceled_up_to: u64,
}

static NEXT_DRAG_DOC_GEN: AtomicU64 = AtomicU64::new(1);

type ActiveCapsuleNotice = Arc<std::sync::Mutex<Option<(u64, String, String, String)>>>;

#[derive(serde::Serialize, Clone)]
struct FocusTransferPayload {
    id: String,
    sha256: Option<String>,
    created_at: Option<String>,
}

#[derive(serde::Serialize, Clone)]
struct CapsuleItemUpdatedPayload {
    notice_id: u64,
    item: TransferItem,
}

struct DesktopState {
    info: RuntimeInfo,
    app_state: AppState,
    capsule_seq: Arc<AtomicU64>,
    active_capsule_notice: ActiveCapsuleNotice,
    active_drags: Arc<std::sync::Mutex<std::collections::HashMap<String, WindowDragGate>>>,
    self_drag_active: Arc<AtomicUsize>,
    _instance_mutex: SendHandle,
}

// SHDoDragDrop pumps a nested message loop. IPC completion is not the end of the gesture.
struct SelfDragGuard(Arc<AtomicUsize>);

impl SelfDragGuard {
    fn enter(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for SelfDragGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}
impl Drop for SendHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn tokio_rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to initialize Tokio runtime")
    })
}

fn resolve_paths() -> (PathBuf, PathBuf, Option<PathBuf>) {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    let data_dir = if let Some(custom) = env::var_os("AIRBRIDGE_DATA").filter(|s| !s.is_empty()) {
        PathBuf::from(custom)
    } else {
        let local_app = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| exe_dir.clone());
        local_app.join("AirBridge").join("data")
    };

    let save_dir = env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .map(|u| u.join("Downloads").join("隔空快传"))
        .unwrap_or_else(|| data_dir.join("Received"));

    let mut dist_candidates = vec![
        exe_dir.join("../frontend/dist"),
        exe_dir.join("../../frontend/dist"),
        exe_dir.join("../../../frontend/dist"),
        PathBuf::from("frontend/dist"),
        PathBuf::from("../frontend/dist"),
    ];
    let frontend_dist = dist_candidates
        .drain(..)
        .find(|p| p.join("index.html").is_file());

    (data_dir, save_dir, frontend_dist)
}

fn current_exe_canonical_key() -> String {
    env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok().or(Some(p)))
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn acquire_single_instance(
    workspace_hash: &str,
    data_dir: &Path,
) -> Option<(SendHandle, SendHandle, SendHandle)> {
    let _ = std::fs::create_dir_all(data_dir);
    let marker_path = data_dir.join("running.exe_path");
    let pid_marker_path = data_dir.join("running.instance");
    let my_exe = current_exe_canonical_key();
    let my_pid = std::process::id();

    let wake_name = win_shell::to_wide(&format!(r"Local\AirBridge.Wake.{workspace_hash}"));
    let quit_name = win_shell::to_wide(&format!(r"Local\AirBridge.Quit.{workspace_hash}"));
    let mutex_name = win_shell::to_wide(&format!(r"Local\AirBridge.Mutex.{workspace_hash}"));
    unsafe {
        let wake = CreateEventW(None, false, false, PCWSTR(wake_name.as_ptr())).ok()?;
        let quit = CreateEventW(None, false, false, PCWSTR(quit_name.as_ptr())).ok()?;
        // `bInitialOwner = true`: the primary instance actually owns the mutex until process exit!
        let mutex = CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let legacy_exe = std::fs::read_to_string(&marker_path)
                .unwrap_or_default()
                .trim()
                .to_string();
            let parsed_instance = std::fs::read_to_string(&pid_marker_path)
                .ok()
                .and_then(|raw| {
                    let mut lines = raw.lines();
                    let pid = lines.next()?.trim().parse::<u32>().ok()?;
                    let exe = lines.next().unwrap_or("").trim().to_string();
                    Some((pid, exe))
                });

            // Verify `running.instance` against BOTH the live OS process image path AND `running.exe_path`!
            // If an intermediate v1/v2 ran (`legacy_exe != inst_exe`) or the PID exited / was recycled by Windows,
            // fall back cleanly to `legacy_exe` + mutex handover!
            let (verified_pid, running_exe) = match parsed_instance {
                Some((pid, inst_exe))
                    if pid != 0
                        && pid != my_pid
                        && !inst_exe.is_empty()
                        && (legacy_exe.is_empty() || legacy_exe == inst_exe)
                        && win_shell::query_process_exe_canonical(pid)
                            .as_deref()
                            .is_some_and(|live| live == inst_exe) =>
                {
                    (Some(pid), inst_exe)
                }
                _ => (None, legacy_exe),
            };

            let should_handover = !my_exe.is_empty()
                && (running_exe.is_empty() || running_exe != my_exe);

            if should_handover {
                // User launched a different version binary (e.g. comparing v1..v5): ask old instance to exit & wait for full OS termination!
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(quit);
                if let Some(pid) = verified_pid {
                    if let Ok(proc_h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                        let proc_wait = WaitForSingleObject(proc_h, 4500);
                        let _ = CloseHandle(proc_h);
                        if proc_wait != WAIT_OBJECT_0 {
                            let _ = CloseHandle(wake);
                            let _ = CloseHandle(quit);
                            let _ = CloseHandle(mutex);
                            return None;
                        }
                    }
                    let wait = WaitForSingleObject(mutex, 4500);
                    if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
                        let _ = CloseHandle(wake);
                        let _ = CloseHandle(quit);
                        let _ = CloseHandle(mutex);
                        return None;
                    }
                } else {
                    // Legacy v1/v2 did not own the mutex or write PID: close our handle so the kernel object
                    // is destroyed as soon as v1/v2 exits, then re-create with `bInitialOwner = true`!
                    let _ = CloseHandle(mutex);
                    let mut acquired = None;
                    for _ in 0..90 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        if let Ok(m2) = CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) {
                            if GetLastError() != ERROR_ALREADY_EXISTS {
                                acquired = Some(m2);
                                break;
                            }
                            let _ = CloseHandle(m2);
                        }
                    }
                    let Some(m2) = acquired else {
                        let _ = CloseHandle(wake);
                        let _ = CloseHandle(quit);
                        return None;
                    };
                    let _ = std::fs::write(&marker_path, &my_exe);
                    let _ = std::fs::write(&pid_marker_path, format!("{my_pid}\n{my_exe}\n"));
                    return Some((SendHandle(m2), SendHandle(wake), SendHandle(quit)));
                }
            } else {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(wake);
                let _ = CloseHandle(wake);
                let _ = CloseHandle(quit);
                let _ = CloseHandle(mutex);
                return None;
            }
        }
        let _ = std::fs::write(&marker_path, &my_exe);
        let _ = std::fs::write(&pid_marker_path, format!("{my_pid}\n{my_exe}\n"));
        Some((SendHandle(mutex), SendHandle(wake), SendHandle(quit)))
    }
}

// Ask WebView2 to release idle renderer memory in the tray. Do not suspend JS:
// the event stream and the notification window must keep receiving transfers.
fn set_webview_idle(window: &WebviewWindow, idle: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows::core::Interface;

    let _ = window.with_webview(move |view| unsafe {
        // Older installed runtimes may lack ICoreWebView2_19.
        if let Ok(core) = view.controller().CoreWebView2().and_then(|c| c.cast::<ICoreWebView2_19>()) {
            let _ = core.SetMemoryUsageTargetLevel(if idle {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            });
        }
    });
}

fn focus_main_window(app: &AppHandle, open_target: Option<FocusTransferPayload>) {
    if let Some(w) = app.get_webview_window("main") {
        set_webview_idle(&w, false);
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        let _ = w.emit("window-visibility", true);
        if let Some(target) = open_target {
            let _ = w.emit("focus-transfer", target);
        }
    }
}

fn window_hwnd_isize(window: &WebviewWindow) -> isize {
    window.hwnd().map(|h| h.0 as isize).unwrap_or(0)
}

#[tauri::command]
fn get_runtime_info(state: State<DesktopState>) -> RuntimeInfo {
    let (_, port) = state.app_state.controller.current_binding();
    let (save_dir, language) = state
        .app_state
        .db
        .get_settings()
        .map(|s| (s.save_dir, s.language))
        .unwrap_or_else(|_| (state.info.save_dir.clone(), state.info.language.clone()));
    RuntimeInfo {
        backend_url: format!("http://127.0.0.1:{port}"),
        save_dir,
        language,
        ..state.info.clone()
    }
}

#[tauri::command]
fn minimize_window(window: WebviewWindow) -> tauri::Result<()> {
    window.minimize()
}

#[tauri::command]
fn toggle_maximize(window: WebviewWindow) -> tauri::Result<()> {
    if window.is_maximized()? {
        window.unmaximize()
    } else {
        window.maximize()
    }
}

#[tauri::command]
fn is_maximized(window: WebviewWindow) -> tauri::Result<bool> {
    window.is_maximized()
}

#[tauri::command]
fn hide_to_tray(window: WebviewWindow) -> tauri::Result<()> {
    window.hide()?;
    set_webview_idle(&window, true);
    window.emit("window-visibility", false)
}

fn verify_expected_snapshot(
    item: &TransferItem,
    expected_sha256: Option<&str>,
    expected_created_at: Option<&str>,
) -> bool {
    match (expected_sha256, expected_created_at) {
        (None, None) => true,
        (Some(raw_sha), Some(raw_created)) => {
            let exp_sha = raw_sha.trim();
            let exp_created = raw_created.trim();
            !exp_sha.is_empty()
                && !exp_created.is_empty()
                && db::constant_time_eq(&item.sha256, exp_sha)
                && item.created_at == exp_created
        }
        _ => false,
    }
}

#[tauri::command]
fn show_main_window(
    transfer_id: Option<String>,
    notice_id: Option<u64>,
    expected_sha256: Option<String>,
    expected_created_at: Option<String>,
    app: AppHandle,
    state: State<DesktopState>,
) {
    hide_capsule_for_seq(
        &app,
        state.capsule_seq.clone(),
        state.active_capsule_notice.clone(),
        notice_id,
    );
    let verified_target = transfer_id.and_then(|tid| {
        if expected_sha256.is_none() && expected_created_at.is_none() {
            if let Ok(Some(row)) = state.app_state.db.get_transfer_row_only(&tid) {
                return Some(FocusTransferPayload {
                    id: tid,
                    sha256: Some(row.sha256),
                    created_at: Some(row.created_at),
                });
            }
            return Some(FocusTransferPayload {
                id: tid,
                sha256: None,
                created_at: None,
            });
        }
        let Ok(Some(row)) = state.app_state.db.get_transfer_row_only(&tid) else {
            return None;
        };
        if !verify_expected_snapshot(&row, expected_sha256.as_deref(), expected_created_at.as_deref()) {
            return None;
        }
        Some(FocusTransferPayload {
            id: tid,
            sha256: Some(row.sha256),
            created_at: Some(row.created_at),
        })
    });
    focus_main_window(&app, verified_target);
}

fn hide_capsule_for_seq(
    app: &AppHandle,
    seq: Arc<AtomicU64>,
    active_notice: ActiveCapsuleNotice,
    notice_id: Option<u64>,
) {
    if let Some(id) = notice_id {
        if seq.load(Ordering::SeqCst) != id {
            return;
        }
    }
    if let Ok(mut slot) = active_notice.lock() {
        if slot
            .as_ref()
            .is_some_and(|(nid, _, _, _)| notice_id.is_none() || Some(*nid) == notice_id)
        {
            *slot = None;
        }
    }
    if let Some(cap) = app.get_webview_window("capsule") {
        let _ = cap.emit("capsule-dismiss", notice_id);
        let _ = app.run_on_main_thread(move || {
            if let Some(id) = notice_id {
                if seq.load(Ordering::SeqCst) != id {
                    return;
                }
            }
            let _ = cap.hide();
            set_webview_idle(&cap, true);
            if let Ok(hwnd) = cap.hwnd() {
                win_shell::hide_capsule_window(hwnd.0 as isize);
            }
        });
    }
}

#[tauri::command]
fn present_capsule(notice_id: Option<u64>, app: AppHandle, state: State<DesktopState>) {
    if let Some(id) = notice_id {
        if state.capsule_seq.load(Ordering::SeqCst) != id {
            return;
        }
    }
    let active_ok = state
        .active_capsule_notice
        .lock()
        .ok()
        .is_some_and(|g| match notice_id {
            Some(id) => g.as_ref().is_some_and(|(nid, _, _, _)| *nid == id),
            None => g.is_some(),
        });
    if !active_ok {
        return;
    }
    let seq = state.capsule_seq.clone();
    let active_notice = state.active_capsule_notice.clone();
    let pos = state
        .app_state
        .db
        .get_settings()
        .map(|s| s.capsule_position)
        .unwrap_or_else(|_| "bottom-right".into());
    if let Some(cap) = app.get_webview_window("capsule") {
        let _ = app.run_on_main_thread(move || {
            if let Some(id) = notice_id {
                if seq.load(Ordering::SeqCst) != id {
                    return;
                }
            }
            let still_active = active_notice
                .lock()
                .ok()
                .is_some_and(|g| match notice_id {
                    Some(id) => g.as_ref().is_some_and(|(nid, _, _, _)| *nid == id),
                    None => g.is_some(),
                });
            if !still_active {
                return;
            }
            set_webview_idle(&cap, false);
            if let Ok(hwnd) = cap.hwnd() {
                win_shell::show_capsule_no_activate(hwnd.0 as isize, &pos);
            }
        });
    }
}

#[tauri::command]
fn dismiss_capsule(notice_id: Option<u64>, app: AppHandle, state: State<DesktopState>) {
    hide_capsule_for_seq(
        &app,
        state.capsule_seq.clone(),
        state.active_capsule_notice.clone(),
        notice_id,
    );
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn start_window_drag(window: WebviewWindow) -> tauri::Result<()> {
    window.start_dragging()
}

#[tauri::command]
fn register_drag_session(window: WebviewWindow, state: State<DesktopState>) -> u64 {
    let doc_gen = NEXT_DRAG_DOC_GEN.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut map) = state.active_drags.lock() {
        let gate = map.entry(window.label().to_string()).or_default();
        gate.doc_gen = doc_gen;
        gate.max_seen_seq = 0;
        gate.canceled_up_to = 0;
    }
    doc_gen
}

#[tauri::command]
fn cancel_native_file_drag(
    doc_gen: Option<u64>,
    drag_seq: Option<u64>,
    window: WebviewWindow,
    state: State<DesktopState>,
) {
    let label = window.label();
    if let Ok(mut map) = state.active_drags.lock() {
        let gate = map.entry(label.to_string()).or_default();
        let Some(dg) = doc_gen.filter(|&g| g > 0) else {
            return;
        };
        if dg < gate.doc_gen {
            return;
        }
        if dg > gate.doc_gen {
            gate.doc_gen = dg;
            gate.max_seen_seq = 0;
            gate.canceled_up_to = 0;
        }
        match drag_seq {
            Some(seq) => {
                gate.max_seen_seq = gate.max_seen_seq.max(seq);
                gate.canceled_up_to = gate.canceled_up_to.max(seq);
            }
            None => {
                gate.canceled_up_to = gate.max_seen_seq;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn start_native_file_drag(
    transfer_id: String,
    doc_gen: Option<u64>,
    drag_seq: Option<u64>,
    expected_sha256: Option<String>,
    expected_created_at: Option<String>,
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<(), String> {
    let Some(dg) = doc_gen.filter(|&g| g > 0) else {
        return Err("无效的拖拽会话代次".to_string());
    };
    let Some(seq) = drag_seq.filter(|&s| s > 0) else {
        return Err("无效的拖拽手势序号".to_string());
    };
    let label = window.label().to_string();
    {
        let mut map = state.active_drags.lock().map_err(|_| "拖拽状态锁异常".to_string())?;
        let gate = map.entry(label.clone()).or_default();
        if dg < gate.doc_gen {
            return Ok(());
        }
        if dg > gate.doc_gen {
            gate.doc_gen = dg;
            gate.max_seen_seq = seq;
            gate.canceled_up_to = 0;
        } else {
            if seq <= gate.canceled_up_to || seq < gate.max_seen_seq {
                return Ok(());
            }
            gate.max_seen_seq = seq;
        }
    }

    let item = state
        .app_state
        .db
        .get_transfer_row_only(&transfer_id)?
        .ok_or_else(|| "文件记录不存在".to_string())?;
    if !verify_expected_snapshot(&item, expected_sha256.as_deref(), expected_created_at.as_deref()) {
        return Ok(());
    }
    let staging = state.app_state.engine.staging_dir();
    let drag_file = tokio::task::spawn_blocking(move || {
        win_shell::ensure_clean_named_file(&item, &staging)
    })
    .await
    .map_err(|e| format!("准备拖拽文件任务异常：{e}"))??;

    let hwnd = window_hwnd_isize(&window);
    let still_this_gesture = state
        .active_drags
        .lock()
        .map(|map| {
            map.get(&label)
                .is_some_and(|g| g.doc_gen == dg && g.max_seen_seq == seq && g.canceled_up_to < seq)
        })
        .unwrap_or(false);
    if !still_this_gesture || !win_shell::is_primary_mouse_drag_active(hwnd) {
        return Ok(());
    }

    let active_drags = state.active_drags.clone();
    let self_drag_active = state.self_drag_active.clone();
    let (decided_tx, decided_rx) = tokio::sync::oneshot::channel::<()>();
    app.run_on_main_thread(move || {
        let valid = active_drags
            .lock()
            .ok()
            .is_some_and(|mut map| {
                if let Some(gate) = map.get_mut(&label) {
                    if gate.doc_gen == dg && gate.max_seen_seq == seq && gate.canceled_up_to < seq {
                        gate.canceled_up_to = seq;
                        return true;
                    }
                }
                false
            });
        let should_enter_ole = valid && win_shell::is_primary_mouse_drag_active(hwnd);
        // Signal IPC completion ONLY after the UI thread has atomically claimed or rejected the gesture
        // so frontend `finally` never unhooks `pointerup` before this decision!
        let _ = decided_tx.send(());
        if should_enter_ole {
            let _guard = SelfDragGuard::enter(self_drag_active);
            let _ = win_shell::perform_native_file_drag(hwnd, &drag_file);
        }
    })
    .map_err(|e| format!("启动原生拖拽失败：{e}"))?;

    let _ = decided_rx.await;
    Ok(())
}

#[tauri::command]
async fn copy_transfer_to_clipboard(
    transfer_id: String,
    mode: Option<String>,
    expected_sha256: Option<String>,
    expected_created_at: Option<String>,
    window: WebviewWindow,
    state: State<'_, DesktopState>,
) -> Result<String, String> {
    let is_en = state
        .app_state
        .db
        .get_settings()
        .map(|s| s.language == "en")
        .unwrap_or(false);
    let item = state
        .app_state
        .db
        .get_transfer(&transfer_id)?
        .ok_or_else(|| {
            if is_en {
                "Transfer record not found".to_string()
            } else {
                "文件记录不存在".to_string()
            }
        })?;
    if !verify_expected_snapshot(&item, expected_sha256.as_deref(), expected_created_at.as_deref()) {
        return Err(if is_en {
            "Transfer content changed — please retry copy".to_string()
        } else {
            "记录内容已更新，请重新复制".to_string()
        });
    }
    let preview_png = state.app_state.engine.preview_path_for(&item.sha256);
    let staging = state.app_state.engine.staging_dir();
    let hwnd = window_hwnd_isize(&window);
    let mode_str = mode.unwrap_or_else(|| "auto".to_string());
    tokio::task::spawn_blocking(move || {
        win_shell::copy_transfer_to_system_clipboard(
            hwnd,
            &item,
            &preview_png,
            &staging,
            &mode_str,
            is_en,
        )
    })
    .await
    .map_err(|e| {
        if is_en {
            format!("Clipboard task failed: {e}")
        } else {
            format!("复制任务异常：{e}")
        }
    })?
}

#[tauri::command]
fn reveal_transfer_in_explorer(
    transfer_id: String,
    expected_sha256: Option<String>,
    expected_created_at: Option<String>,
    state: State<DesktopState>,
) -> Result<(), String> {
    let item = state
        .app_state
        .db
        .get_transfer_row_only(&transfer_id)?
        .ok_or_else(|| "文件记录不存在".to_string())?;
    if !verify_expected_snapshot(&item, expected_sha256.as_deref(), expected_created_at.as_deref()) {
        return Err("记录内容已更新，请刷新后重试".to_string());
    }
    let target = item
        .exported_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from(&item.stored_path));
    win_shell::reveal_in_explorer(&target, true)
}

#[tauri::command]
async fn open_transfer_default(
    transfer_id: String,
    expected_sha256: Option<String>,
    expected_created_at: Option<String>,
    state: State<'_, DesktopState>,
) -> Result<(), String> {
    let item = state
        .app_state
        .db
        .get_transfer_row_only(&transfer_id)?
        .ok_or_else(|| "文件记录不存在".to_string())?;
    if !verify_expected_snapshot(&item, expected_sha256.as_deref(), expected_created_at.as_deref()) {
        return Err("记录内容已更新，请刷新后重试".to_string());
    }
    let staging = state.app_state.engine.staging_dir();
    tokio::task::spawn_blocking(move || {
        let target = win_shell::ensure_clean_named_file(&item, &staging)?;
        win_shell::open_with_default_app(&target)
    })
    .await
    .map_err(|e| format!("打开文件任务异常：{e}"))?
}

#[tauri::command]
fn open_save_dir(state: State<DesktopState>) -> Result<(), String> {
    let settings = state.app_state.db.get_settings()?;
    let dir = PathBuf::from(&settings.save_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建目录失败：{e}"))?;
    win_shell::reveal_in_explorer(&dir, false)
}

#[tauri::command]
async fn pick_save_dir(window: WebviewWindow, state: State<'_, DesktopState>) -> Result<Option<String>, String> {
    let is_en = state
        .app_state
        .db
        .get_settings()
        .map(|s| s.language == "en")
        .unwrap_or(false);
    let dialog_title = if is_en {
        "Select Default Inbound Save Folder"
    } else {
        "选择手机来件默认保存文件夹"
    };
    let hwnd = window_hwnd_isize(&window);
    let picked = tokio::task::spawn_blocking(move || win_shell::pick_folder_dialog(hwnd, dialog_title))
        .await
        .map_err(|e| e.to_string())??;

    if let Some(folder) = picked {
        let path_str = folder.to_string_lossy().into_owned();
        let next_dir = path_str.clone();
        server::update_settings_serialized(&state.app_state, move |prev| {
            let mut next = prev.clone();
            next.save_dir = next_dir;
            Ok(next)
        })
        .await
        .map_err(|(_, body)| body.0.get("error").and_then(|v| v.as_str()).unwrap_or("保存文件夹设置失败").to_string())?;
        Ok(Some(path_str))
    } else {
        Ok(None)
    }
}

#[derive(serde::Serialize)]
struct StagedLocalFile {
    path: String,
    name: String,
    size_bytes: u64,
}

fn inspect_external_files(data: &Path, paths: Vec<PathBuf>) -> Result<Vec<StagedLocalFile>, String> {
    let private = db::windows_path_key(&data.to_string_lossy());
    let resolved = data.canonicalize().map_err(|e| e.to_string())?;
    let resolved = db::windows_path_key(&resolved.to_string_lossy());
    let is_private = |key: &str| {
        [&private, &resolved].iter().any(|root| {
            key == root.as_str() || key.strip_prefix(root.as_str()).is_some_and(|s| s.starts_with('\\'))
        })
    };
    let mut seen = std::collections::HashSet::new();
    Ok(paths.into_iter().filter_map(|path| {
        if !path.is_absolute() || is_private(&db::windows_path_key(path.to_str()?)) {
            return None;
        }
        // Resolve junctions and short names before checking the directory boundary.
        let actual = path.canonicalize().ok()?;
        let key = db::windows_path_key(actual.to_str()?);
        if is_private(&key) || !seen.insert(key) {
            return None;
        }
        let meta = actual.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(StagedLocalFile {
            name: actual.file_name()?.to_str()?.to_owned(),
            path: actual.to_str()?.to_owned(),
            size_bytes: meta.len(),
        })
    }).collect())
}

#[tauri::command]
async fn pick_staging_files(
    window: WebviewWindow,
    state: State<'_, DesktopState>,
) -> Result<Vec<StagedLocalFile>, String> {
    let is_en = state
        .app_state
        .db
        .get_settings()
        .map(|s| s.language == "en")
        .unwrap_or(false);
    let dialog_title = if is_en {
        "Add Files to Draft"
    } else {
        "选择待发送文件"
    };
    let hwnd = window_hwnd_isize(&window);
    let data = state.app_state.db.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let paths = win_shell::pick_multiple_files_dialog(hwnd, dialog_title)?;
        inspect_external_files(&data, paths)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn inspect_dropped_paths(
    paths: Vec<String>,
    state: State<'_, DesktopState>,
) -> Result<Vec<StagedLocalFile>, String> {
    let data = state.app_state.db.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        inspect_external_files(&data, paths.into_iter().map(PathBuf::from).collect())
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn import_dropped_paths(
    paths: Vec<String>,
    state: State<'_, DesktopState>,
) -> Result<Vec<TransferItem>, String> {
    // Validate again at send time. Staging does not grant permission to import a path later.
    let checked = inspect_dropped_paths(paths, state.clone()).await?;
    let path_bufs = checked.into_iter().map(|f| PathBuf::from(f.path)).collect();
    import_local_files_to_outbox(&state.app_state, path_bufs).await
}

async fn import_local_files_to_outbox(
    app_state: &AppState,
    paths: Vec<PathBuf>,
) -> Result<Vec<TransferItem>, String> {
    let mut created = Vec::new();
    for p in paths {
        if p.is_file() {
            let item = app_state.engine.ingest_local_path(&p, "desktop").await?;
            created.push(item);
        }
    }
    if let (Some(first), Ok(settings)) = (created.first(), app_state.db.get_settings()) {
        if !settings.bark_url.trim().is_empty() {
            let (_, port) = app_state.controller.current_binding();
            let lan_ips = mdns::detect_lan_ipv4s();
            let ip = lan_ips.first().cloned().unwrap_or_else(|| app_state.mdns_host.clone());
            let is_en = settings.language == "en";
            bark::notify_bark_async(
                settings.bark_url,
                first.clone(),
                format!("http://{ip}:{port}/drop"),
                is_en,
            );
        }
    }
    Ok(created)
}

fn autostart_cmd() -> Result<String, String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    Ok(format!("\"{}\" --minimized", exe.display()))
}

#[tauri::command]
fn get_autostart() -> Result<bool, String> {
    let expected = autostart_cmd()?;
    let res = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_READ)
        .and_then(|k| k.get_value::<String, _>(RUN_ENTRY));
    match res {
        Ok(val) => Ok(val == expected),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("读取开机自启状态失败：{e}")),
    }
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
        .map_err(|e| format!("写入注册表自启项失败：{e}"))?;
    if enabled {
        let cmd = autostart_cmd()?;
        key.set_value(RUN_ENTRY, &cmd)
            .map_err(|e| format!("启用开机自启失败：{e}"))?;
    } else if let Err(e) = key.delete_value(RUN_ENTRY) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("关闭开机自启失败：{e}"));
        }
    }
    Ok(())
}

fn build_tray_menu_for_lang(
    app: &AppHandle,
    is_en: bool,
) -> tauri::Result<(tauri::menu::Menu<tauri::Wry>, &'static str)> {
    let (open_lbl, folder_lbl, quit_lbl, tip) = if is_en {
        (
            "Open AirBridge",
            "Open Save Folder",
            "Quit AirBridge",
            "AirBridge · Ready for iPhone Sync",
        )
    } else {
        (
            "打开隔空快传",
            "打开来件保存目录",
            "退出隔空快传",
            "隔空快传 · iPhone 静默互通就绪",
        )
    };
    let menu = MenuBuilder::new(app)
        .text("open", open_lbl)
        .text("folder", folder_lbl)
        .separator()
        .text("quit", quit_lbl)
        .build()?;
    Ok((menu, tip))
}

#[tauri::command]
fn sync_native_language(lang: String, app: AppHandle) -> Result<(), String> {
    let is_en = lang == "en";
    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.set_title(if is_en { "AirBridge" } else { "隔空快传" });
    }
    if let Some(cap_win) = app.get_webview_window("capsule") {
        let _ = cap_win.set_title(if is_en {
            "AirBridge Notification"
        } else {
            "隔空快传通知"
        });
    }
    if let Some(tray) = app.tray_by_id("main-tray") {
        if let Ok((menu, tip)) = build_tray_menu_for_lang(&app, is_en) {
            let _ = tray.set_menu(Some(menu));
            let _ = tray.set_tooltip(Some(tip));
        }
    }
    Ok(())
}

pub fn run() {
    if env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_none() {
        env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--enable-gpu-rasterization --enable-zero-copy --ignore-gpu-blocklist --disable-renderer-backgrounding",
        );
    }
    let start_minimized = env::args().any(|a| a == "--minimized" || a == "--silent");
    let (data_dir, default_save_dir, frontend_dist) = resolve_paths();
    let workspace_id = sha256_hex(data_dir.to_string_lossy().as_bytes())[..16].to_string();

    let Some((instance_mutex, wake_event, quit_event)) =
        acquire_single_instance(&workspace_id, &data_dir)
    else {
        return;
    };

    let db = Arc::new(
        Database::open(&data_dir, &default_save_dir).expect("无法初始化本地 AirBridge 数据库"),
    );
    let initial_settings = db.get_settings().expect("无法读取应用设置");
    if initial_settings.auto_save_files && !initial_settings.save_dir.trim().is_empty() {
        let save_dir_bg = initial_settings.save_dir.clone();
        std::thread::spawn(move || {
            let _ = std::fs::create_dir_all(save_dir_bg);
        });
    }

    let (events_tx, _) = broadcast::channel(256);
    let instance_token = Uuid::new_v4().to_string();
    let mdns_host = mdns::default_mdns_hostname();
    let controller = Arc::new(ServerController::new());
    let capsule_seq = Arc::new(AtomicU64::new(0));
    let active_capsule_notice: ActiveCapsuleNotice = Arc::new(std::sync::Mutex::new(None));
    let deferred_app: Arc<OnceLock<(AppHandle, std::collections::HashSet<String>)>> =
        Arc::new(OnceLock::new());

    // Build inbound hook (serialized HWND clipboard + accurate Capsule notification!)
    let db_for_hook = db.clone();
    let deferred_for_hook = deferred_app.clone();
    let data_for_hook = data_dir.clone();
    let seq_for_hook = capsule_seq.clone();
    let active_for_hook = active_capsule_notice.clone();
    let inbound_hook = Arc::new(move |item: TransferItem| {
        if !db_for_hook.is_transfer_snapshot_active(
            &item.id,
            &item.sha256,
            &item.created_at,
            "inbound",
        ) {
            return;
        }
        let Some((handle_for_hook, _)) = deferred_for_hook.get() else {
            return;
        };
        let Ok(settings) = db_for_hook.get_settings() else {
            return;
        };
        let _ = handle_for_hook.emit("inbound-arrived", item.clone());

        let reserved_notice_id = if settings.capsule_banner {
            // Allocate monotonic `notice_id` AND update `active_capsule_notice` atomically under the SAME mutex
            // so two concurrent arrivals can NEVER write an older `notice_id` over a newer one!
            let mut guard = active_for_hook.lock().unwrap_or_else(|e| e.into_inner());
            let nid = seq_for_hook.fetch_add(1, Ordering::SeqCst) + 1;
            *guard = Some((
                nid,
                item.id.clone(),
                item.sha256.clone(),
                item.created_at.clone(),
            ));
            Some(nid)
        } else {
            None
        };

        let preview_png = data_for_hook
            .join("previews")
            .join(format!("{}.png", item.sha256));
        let staging = data_for_hook.join("staging");
        let h_inner = handle_for_hook.clone();
        let seq_inner = seq_for_hook.clone();
        let db_inner = db_for_hook.clone();
        let active_inner = active_for_hook.clone();

        std::thread::spawn(move || {
            if !db_inner.is_transfer_snapshot_active(
                &item.id,
                &item.sha256,
                &item.created_at,
                "inbound",
            ) {
                if let Some(notice_id) = reserved_notice_id {
                    let mut guard = active_inner.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.as_ref().map(|(nid, _, _, _)| *nid) == Some(notice_id) {
                        *guard = None;
                    }
                }
                return;
            }
            let main_hwnd = h_inner
                .get_webview_window("main")
                .and_then(|w| w.hwnd().ok())
                .map(|h| h.0 as isize)
                .unwrap_or(0);
            let is_en = settings.language == "en";
            let clipboard_copied = if settings.auto_clipboard {
                win_shell::copy_transfer_to_system_clipboard(
                    main_hwnd,
                    &item,
                    &preview_png,
                    &staging,
                    "auto",
                    is_en,
                )
                .is_ok()
            } else {
                false
            };

            if let Some(notice_id) = reserved_notice_id {
                if seq_inner.load(Ordering::SeqCst) != notice_id {
                    return;
                }
                if let Some(cap) = h_inner.get_webview_window("capsule") {
                    let mut guard = active_inner.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.as_ref().map(|(nid, _, _, _)| *nid) != Some(notice_id) {
                        return;
                    }
                    let mut fresh_item = item;
                    match db_inner.get_transfer_row_only(&fresh_item.id) {
                        Ok(Some(row))
                            if row.sha256 == fresh_item.sha256
                                && row.created_at == fresh_item.created_at
                                && row.archived_at.is_none() =>
                        {
                            fresh_item.has_preview = row.has_preview;
                            fresh_item.image_width = row.image_width;
                            fresh_item.image_height = row.image_height;
                            fresh_item.name = row.name;
                            fresh_item.rotation_deg = row.rotation_deg;
                        }
                        Ok(_) => {
                            *guard = None;
                            return;
                        }
                        Err(_) => {}
                    }
                    let payload = CapsulePayload {
                        notice_id,
                        item: fresh_item,
                        theme_mode: settings.theme_mode,
                        palette: settings.palette,
                        language: settings.language,
                        auto_clipboard: settings.auto_clipboard,
                        clipboard_copied,
                    };
                    let _ = cap.emit("capsule-show", payload);
                }
            }
        });
    });

    let engine = Arc::new(TransferEngine::new_with_runtime(
        db.clone(),
        events_tx.clone(),
        Some(inbound_hook),
        Some(tokio_rt().handle().clone()),
    ));
    let engine_for_boot = engine.clone();
    tokio_rt().spawn(async move {
        engine_for_boot.sync_outbound_mirrors().await;
    });

    let deferred_for_assets = deferred_app.clone();
    let asset_lookup: Option<AssetLookup> = Some(Arc::new(move |key: &str| {
        let (resolver_handle, exact_asset_keys) = deferred_for_assets.get()?;
        let clean = key.trim_start_matches('/');
        if exact_asset_keys.is_empty() || !exact_asset_keys.contains(clean) {
            return None;
        }
        resolver_handle
            .asset_resolver()
            .get(clean.to_string())
            .map(|asset| {
                let mime = if clean.ends_with(".webmanifest") {
                    "application/manifest+json".to_string()
                } else if !clean.ends_with(".html") && asset.mime_type.starts_with("text/html") {
                    mime_guess::from_path(clean)
                        .first_or_octet_stream()
                        .essence_str()
                        .to_string()
                } else {
                    asset.mime_type
                };
                (asset.bytes, mime)
            })
    }));

    let logger = Arc::new(reqlog::RequestLogger::new(&data_dir));
    let clipboard_app = deferred_app.clone();
    let app_state = AppState {
        db: db.clone(),
        engine,
        events: events_tx.clone(),
        instance_token: instance_token.clone(),
        mdns_host: mdns_host.clone(),
        frontend_dist,
        asset_lookup,
        clipboard_writer: Some(Arc::new(move |text, is_en| {
            let hwnd = clipboard_app.get()
                .and_then(|(app, _)| app.get_webview_window("main"))
                .and_then(|w| w.hwnd().ok())
                .ok_or_else(|| "电脑剪贴板尚未就绪，请稍后重试".to_string())?;
            win_shell::copy_text_to_system_clipboard(hwnd.0 as isize, text, is_en)
        })),
        controller: controller.clone(),
        logger,
    };

    // Bind local HTTP/LAN server & register `DesktopState` BEFORE `tauri::Builder` creates any WebView window
    // so early `<15ms` `get_runtime_info` invocations from `main` / `capsule` NEVER encounter `state not managed`!
    let state_for_srv = app_state.clone();
    let actual_port = tokio_rt()
        .block_on(async move {
            state_for_srv
                .controller
                .start_or_reload(
                    state_for_srv.clone(),
                    initial_settings.listen_lan,
                    initial_settings.port,
                )
                .await
        })
        .expect("无法启动本地传输引擎");

    let init_is_en = initial_settings.language == "en";
    let runtime_info = RuntimeInfo {
        backend_url: format!("http://127.0.0.1:{actual_port}"),
        instance_token,
        app_version: env!("CARGO_PKG_VERSION"),
        data_dir: data_dir.clone(),
        save_dir: initial_settings.save_dir.clone(),
        language: initial_settings.language.clone(),
        mdns_host,
        is_tauri: true,
    };

    let desktop_state = DesktopState {
        info: runtime_info,
        app_state,
        capsule_seq: capsule_seq.clone(),
        active_capsule_notice: active_capsule_notice.clone(),
        active_drags: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        self_drag_active: Arc::new(AtomicUsize::new(0)),
        _instance_mutex: instance_mutex,
    };

    tauri::Builder::default()
        .manage(desktop_state)
        .setup(move |app| {
            let handle = app.handle().clone();
            let exact_keys: std::collections::HashSet<String> = handle
                .asset_resolver()
                .iter()
                .map(|(k, _)| k.trim_start_matches('/').to_string())
                .collect();
            let _ = deferred_app.set((handle.clone(), exact_keys));

            // Forward late `TransferUpdated` (e.g. trailing/repaired sidecar `has_preview: false -> true`)
            // to the visible capsule notification ONLY when `(id, sha256, created_at)` matches the active notice!
            let mut cap_events_rx = events_tx.subscribe();
            let handle_for_cap_events = handle.clone();
            let active_for_cap_events = active_capsule_notice.clone();
            let seq_for_cap_events = capsule_seq.clone();
            let db_for_cap_events = db.clone();
            tokio_rt().spawn(async move {
                loop {
                    match cap_events_rx.recv().await {
                        Ok(RealtimeEvent::TransferUpdated(updated)) => {
                            let matched_nid = {
                                let guard = active_for_cap_events
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                match *guard {
                                    Some((nid, ref cid, ref csha, ref ccreated))
                                        if cid == &updated.id
                                            && csha == &updated.sha256
                                            && ccreated == &updated.created_at =>
                                    {
                                        Some(nid)
                                    }
                                    _ => None,
                                }
                            };
                            if let Some(nid) = matched_nid {
                                if updated.archived_at.is_some() {
                                    hide_capsule_for_seq(
                                        &handle_for_cap_events,
                                        seq_for_cap_events.clone(),
                                        active_for_cap_events.clone(),
                                        Some(nid),
                                    );
                                } else if let Some(cap) =
                                    handle_for_cap_events.get_webview_window("capsule")
                                {
                                    let _ = cap.emit(
                                        "capsule-item-updated",
                                        CapsuleItemUpdatedPayload {
                                            notice_id: nid,
                                            item: updated,
                                        },
                                    );
                                }
                            }
                        }
                        Ok(RealtimeEvent::TransferDeleted {
                            id,
                            sha256,
                            created_at,
                        }) => {
                            let matched_nid = {
                                let guard = active_for_cap_events
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                match *guard {
                                    Some((nid, ref cid, ref csha, ref ccreated))
                                        if cid == &id
                                            && csha == &sha256
                                            && ccreated == &created_at =>
                                    {
                                        Some(nid)
                                    }
                                    _ => None,
                                }
                            };
                            if let Some(nid) = matched_nid {
                                hide_capsule_for_seq(
                                    &handle_for_cap_events,
                                    seq_for_cap_events.clone(),
                                    active_for_cap_events.clone(),
                                    Some(nid),
                                );
                            }
                        }
                        Ok(RealtimeEvent::TransfersBatchChanged) => {
                            let stale_nid = {
                                let guard = active_for_cap_events
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                guard.clone().and_then(|(nid, cid, csha, ccreated)| {
                                    (!db_for_cap_events.is_transfer_snapshot_active(
                                        &cid, &csha, &ccreated, "inbound",
                                    ))
                                    .then_some(nid)
                                })
                            };
                            if let Some(nid) = stale_nid {
                                hide_capsule_for_seq(
                                    &handle_for_cap_events,
                                    seq_for_cap_events.clone(),
                                    active_for_cap_events.clone(),
                                    Some(nid),
                                );
                            }
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // Reconcile active capsule notice once from SQLite after broadcast lag!
                            let snap = active_for_cap_events
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            if let Some((nid, cid, csha, ccreated)) = snap {
                                match db_for_cap_events.get_transfer_row_only(&cid) {
                                    Ok(Some(row))
                                        if row.sha256 == csha
                                            && row.created_at == ccreated
                                            && row.archived_at.is_none() =>
                                    {
                                        if let Some(cap) =
                                            handle_for_cap_events.get_webview_window("capsule")
                                        {
                                            let _ = cap.emit(
                                                "capsule-item-updated",
                                                CapsuleItemUpdatedPayload {
                                                    notice_id: nid,
                                                    item: row,
                                                },
                                            );
                                        }
                                    }
                                    Ok(_) => {
                                        hide_capsule_for_seq(
                                            &handle_for_cap_events,
                                            seq_for_cap_events.clone(),
                                            active_for_cap_events.clone(),
                                            Some(nid),
                                        );
                                    }
                                    Err(_) => {}
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            // Style windows (Windows 11 rounded corners + Mica + non-activating capsule)
            if let Some(main_win) = app.get_webview_window("main") {
                if init_is_en {
                    let _ = main_win.set_title("AirBridge");
                }
                if let Ok(hwnd) = main_win.hwnd() {
                    win_shell::apply_apple_like_window_style(hwnd.0 as isize, false);
                }
                if start_minimized {
                    set_webview_idle(&main_win, true);
                } else {
                    let _ = main_win.show();
                    let _ = main_win.set_focus();
                }
            }
            if let Some(cap_win) = app.get_webview_window("capsule") {
                set_webview_idle(&cap_win, true);
                if init_is_en {
                    let _ = cap_win.set_title("AirBridge Notification");
                }
                if let Ok(hwnd) = cap_win.hwnd() {
                    win_shell::apply_apple_like_window_style(hwnd.0 as isize, true);
                }
            }

            // Setup System Tray
            let (tray_menu, tray_tip) = build_tray_menu_for_lang(&handle, init_is_en)?;

            let mut tray_builder = TrayIconBuilder::with_id("main-tray")
                .menu(&tray_menu)
                .tooltip(tray_tip)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => focus_main_window(app, None),
                    "folder" => {
                        if let Some(st) = app.try_state::<DesktopState>() {
                            if let Ok(s) = st.app_state.db.get_settings() {
                                let p = PathBuf::from(s.save_dir);
                                let _ = std::fs::create_dir_all(&p);
                                let _ = win_shell::reveal_in_explorer(&p, false);
                            }
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        focus_main_window(tray.app_handle(), None);
                    }
                });

            if let Some(default_icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(default_icon);
            }
            tray_builder.build(app)?;

            // Single-instance wake listener thread
            let wake_handle = handle.clone();
            std::thread::spawn(move || {
                let wake = wake_event;
                loop {
                    let status = unsafe { WaitForSingleObject(wake.0, INFINITE) };
                    if status != WAIT_OBJECT_0 {
                        break;
                    }
                    let h = wake_handle.clone();
                    let _ = wake_handle.run_on_main_thread(move || focus_main_window(&h, None));
                }
            });

            // Cross-version handover quit listener thread
            let quit_handle = handle.clone();
            std::thread::spawn(move || {
                let quit = quit_event;
                let status = unsafe { WaitForSingleObject(quit.0, INFINITE) };
                if status == WAIT_OBJECT_0 {
                    quit_handle.exit(0);
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed) {
                if let Some(st) = window.app_handle().try_state::<DesktopState>() {
                    if let Ok(mut map) = st.active_drags.lock() {
                        if let Some(gate) = map.get_mut(window.label()) {
                            gate.canceled_up_to = gate.max_seen_seq;
                        }
                    }
                }
            }
            if window.label() == "main" {
                match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        if let Some(main) = window.app_handle().get_webview_window("main") {
                            let _ = hide_to_tray(main);
                        }
                    }
                    WindowEvent::DragDrop(drop_ev) if window.state::<DesktopState>()
                        .self_drag_active.load(Ordering::SeqCst) > 0 => {
                        if !matches!(drop_ev, DragDropEvent::Over { .. }) {
                            let _ = window.emit("native-drag-hover", false);
                        }
                    }
                    WindowEvent::DragDrop(drop_ev) => match drop_ev {
                        DragDropEvent::Enter { .. } | DragDropEvent::Over { .. } => {
                            let _ = window.emit("native-drag-hover", true);
                        }
                        DragDropEvent::Leave => {
                            let _ = window.emit("native-drag-hover", false);
                        }
                        DragDropEvent::Drop { paths, .. } => {
                            let _ = window.emit("native-drag-hover", false);
                            let strs: Vec<String> = paths
                                .iter()
                                .map(|p| p.to_string_lossy().into_owned())
                                .collect();
                            let _ = window.emit("native-files-dropped", strs);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_runtime_info,
            minimize_window,
            toggle_maximize,
            is_maximized,
            hide_to_tray,
            show_main_window,
            present_capsule,
            dismiss_capsule,
            quit_app,
            start_window_drag,
            register_drag_session,
            start_native_file_drag,
            cancel_native_file_drag,
            copy_transfer_to_clipboard,
            reveal_transfer_in_explorer,
            open_transfer_default,
            open_save_dir,
            pick_save_dir,
            pick_staging_files,
            inspect_dropped_paths,
            import_dropped_paths,
            get_autostart,
            set_autostart,
            sync_native_language,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AirBridge application");
}
