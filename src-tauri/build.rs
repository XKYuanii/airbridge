fn main() {
    println!("cargo:rerun-if-changed=icons");
    let commands = &[
        "get_runtime_info",
        "minimize_window",
        "toggle_maximize",
        "is_maximized",
        "hide_to_tray",
        "show_main_window",
        "present_capsule",
        "dismiss_capsule",
        "quit_app",
        "start_window_drag",
        "register_drag_session",
        "start_native_file_drag",
        "cancel_native_file_drag",
        "copy_transfer_to_clipboard",
        "reveal_transfer_in_explorer",
        "open_transfer_default",
        "open_save_dir",
        "pick_save_dir",
        "pick_staging_files",
        "inspect_dropped_paths",
        "import_dropped_paths",
        "get_autostart",
        "set_autostart",
        "sync_native_language",
    ];
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(commands)),
    )
    .expect("failed to generate Tauri command manifest");
}
