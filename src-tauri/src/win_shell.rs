use crate::db::constant_time_eq;
mod recycle;
pub(crate) use recycle::{recycle_exports, LocalCleanup};
use crate::models::TransferItem;
use image::ImageReader;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;
use windows::core::{HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GlobalFree, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, ERROR_FILE_EXISTS, GENERIC_READ, HANDLE,
    HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, MoveFileExW, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_INFO, FILE_SHARE_READ,
    MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, BITMAPINFOHEADER, BI_RGB, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IDataObject, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    IDropSource, CF_DIB, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_MOVE,
};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DROPFILES, FileOpenDialog, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SHDoDragDrop, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, GetAncestor, GetCursorPos, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW,
    ShowWindow, SystemParametersInfoW, UnhookWindowsHookEx, GA_ROOT, GWL_EXSTYLE, GW_OWNER,
    HCBT_ACTIVATE, HHOOK, HWND_MESSAGE, HWND_TOPMOST, SPI_GETWORKAREA, SWP_HIDEWINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
    SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WH_CBT, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

static CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    unsafe fn init_sta() -> Self {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[derive(Clone, Copy)]
struct DialogCenterState {
    owner_raw: isize,
    owner_rect: RECT,
    work_rect: RECT,
    done: bool,
}

thread_local! {
    static DIALOG_CENTER: Cell<Option<DialogCenterState>> = const { Cell::new(None) };
}

unsafe extern "system" fn center_dialog_cbt_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HCBT_ACTIVATE as i32 {
        if let Some(mut st) = DIALOG_CENTER.with(|c| c.get()) {
            if !st.done {
                let dlg_hwnd = HWND(wparam.0 as *mut _);
                let dlg_raw = dlg_hwnd.0 as isize;
                let owner_matches = if st.owner_raw != 0 {
                    dlg_raw != st.owner_raw
                        && GetWindow(dlg_hwnd, GW_OWNER)
                            .map(|o| (o.0 as isize) == st.owner_raw)
                            .unwrap_or(false)
                } else {
                    true
                };

                if owner_matches {
                    let mut dlg_rect = RECT::default();
                    if GetWindowRect(dlg_hwnd, &mut dlg_rect).is_ok() {
                        let dlg_w = dlg_rect.right - dlg_rect.left;
                        let dlg_h = dlg_rect.bottom - dlg_rect.top;
                        if dlg_w >= 160 && dlg_h >= 120 {
                            let owner_w = st.owner_rect.right - st.owner_rect.left;
                            let owner_h = st.owner_rect.bottom - st.owner_rect.top;
                            let mut x = st.owner_rect.left + (owner_w - dlg_w) / 2;
                            let mut y = st.owner_rect.top + (owner_h - dlg_h) / 2;
                            let max_x = (st.work_rect.right - dlg_w).max(st.work_rect.left);
                            let max_y = (st.work_rect.bottom - dlg_h).max(st.work_rect.top);
                            x = x.clamp(st.work_rect.left, max_x);
                            y = y.clamp(st.work_rect.top, max_y);
                            if SetWindowPos(
                                dlg_hwnd,
                                None,
                                x,
                                y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                            )
                            .is_ok()
                            {
                                st.done = true;
                                DIALOG_CENTER.with(|c| c.set(Some(st)));
                            }
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe fn show_dialog_centered(
    dialog: &IFileOpenDialog,
    hwnd_raw: isize,
) -> Result<bool, String> {
    let root_hwnd = if hwnd_raw != 0 {
        let h = HWND(hwnd_raw as *mut _);
        let r = GetAncestor(h, GA_ROOT);
        if !r.is_invalid() && !r.0.is_null() {
            r
        } else {
            h
        }
    } else {
        HWND::default()
    };

    let mut work_rect = RECT::default();
    let _ = SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some(&mut work_rect as *mut _ as *mut _),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    );

    let mut owner_rect = work_rect;
    let owner_raw = if !root_hwnd.is_invalid() && !root_hwnd.0.is_null() {
        let _ = GetWindowRect(root_hwnd, &mut owner_rect);
        let hmon = MonitorFromWindow(root_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            work_rect = mi.rcWork;
        }
        root_hwnd.0 as isize
    } else {
        0
    };

    DIALOG_CENTER.with(|c| {
        c.set(Some(DialogCenterState {
            owner_raw,
            owner_rect,
            work_rect,
            done: false,
        }));
    });

    let hook: Option<HHOOK> = SetWindowsHookExW(
        WH_CBT,
        Some(center_dialog_cbt_proc),
        None,
        GetCurrentThreadId(),
    )
    .ok();

    let owner_opt = if owner_raw != 0 { Some(root_hwnd) } else { None };
    let res = dialog.Show(owner_opt);

    if let Some(h) = hook {
        let _ = UnhookWindowsHookEx(h);
    }
    DIALOG_CENTER.with(|c| c.set(None));

    match res {
        Ok(()) => Ok(true),
        Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(false),
        Err(e) => Err(format!("打开系统选择器失败：{e}")),
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn apply_apple_like_window_style(hwnd_raw: isize, is_capsule: bool) {
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            size_of::<u32>() as u32,
        );
        // Opaque DWM rounded window on both main & capsule: enables WebView2 DirectComposition hardware
        // independent-flip path without per-pixel premultiplied alpha blending or hidden Mica backdrop blur!
        if is_capsule {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let _ = SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                ex | (WS_EX_NOACTIVATE.0 as isize) | (WS_EX_TOOLWINDOW.0 as isize),
            );
        }
    }
}

pub fn hide_capsule_window(hwnd_raw: isize) {
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

pub fn show_capsule_no_activate(hwnd_raw: isize, position: &str) {
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );

        // Prefer active cursor monitor work area, falling back to foreground window monitor
        let mut pt = POINT::default();
        let hmon = if GetCursorPos(&mut pt).is_ok() {
            MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
        } else {
            let fg = GetForegroundWindow();
            MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        };
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            work = mi.rcWork;
        }

        // First move window onto target monitor so GetDpiForWindow reflects target monitor DPI
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            work.right - 340,
            work.bottom - 80,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        );
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 };
        let w = (336.0 * scale).round() as i32;
        let h = (72.0 * scale).round() as i32;
        let margin = (14.0 * scale).round() as i32;
        let x = (work.right - w - margin).max(work.left + 8);
        let y = if position == "top-right" {
            work.top + (16.0 * scale).round() as i32
        } else {
            (work.bottom - h - margin).max(work.top)
        };

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

pub fn decode_image_with_wic(path: &Path) -> Result<(Vec<u8>, u32, u32), String> {
    let wide = to_wide(&path.to_string_lossy());
    unsafe {
        let _com = ComGuard::init_sta();
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC 初始化失败：{e}"))?;

        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|e| format!("WIC 不支持该图像编码：{e}"))?;

        let frame = decoder.GetFrame(0).map_err(|e| format!("读取图像帧失败：{e}"))?;
        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("创建像素转换器失败：{e}"))?;

        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("转换 RGBA 像素失败：{e}"))?;

        let mut w = 0u32;
        let mut h = 0u32;
        converter
            .GetSize(&mut w, &mut h)
            .map_err(|e| format!("读取尺寸失败：{e}"))?;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err("图像尺寸超出安全范围".into());
        }

        let stride = w * 4;
        let total = (stride as usize) * (h as usize);
        let mut buf = vec![0u8; total];
        converter
            .CopyPixels(null_mut(), stride, &mut buf)
            .map_err(|e| format!("拷贝解码像素失败：{e}"))?;

        Ok((buf, w, h))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorCleanupResult {
    Dequeue,
    RetryLater,
}

/// Atomically renames `src` to `dst` without ever overwriting an existing `dst`!
pub fn atomic_move_no_overwrite(src: &Path, dst: &Path) -> std::io::Result<()> {
    let src_w = to_wide(&src.to_string_lossy());
    let dst_w = to_wide(&dst.to_string_lossy());
    unsafe {
        match MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        ) {
            Ok(()) => Ok(()),
            Err(e) => {
                let code = e.code();
                if code == ERROR_ALREADY_EXISTS.to_hresult() || code == ERROR_FILE_EXISTS.to_hresult() {
                    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, e.to_string()))
                } else {
                    Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
                }
            }
        }
    }
}

/// Opens `path` ONCE with `GENERIC_READ | DELETE` and `FILE_SHARE_READ` (blocking concurrent writers/renames),
/// verifies size + Win32 file identity + SHA-256 on that exact handle, and marks `FileDispositionInfo` on the same handle!
pub fn delete_verified_mirror_single_handle(
    path: &Path,
    expected_size: Option<i64>,
    expected_sha256: Option<&str>,
    expected_file_id: Option<&str>,
) -> MirrorCleanupResult {
    delete_verified_in_parent_single_handle(
        path,
        None,
        expected_size,
        expected_sha256,
        expected_file_id,
    )
}

pub fn delete_verified_in_parent_single_handle(
    path: &Path,
    expected_parent: Option<&Path>,
    expected_size: Option<i64>,
    expected_sha256: Option<&str>,
    expected_file_id: Option<&str>,
) -> MirrorCleanupResult {
    // Never delete legacy v2 queue entries that lack content/identity proof!
    if expected_sha256.is_none() && expected_file_id.is_none() {
        return MirrorCleanupResult::Dequeue;
    }
    if let Some(parent) = expected_parent {
        if path.parent() != Some(parent) {
            return MirrorCleanupResult::Dequeue;
        }
    }

    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .access_mode(GENERIC_READ.0 | DELETE.0)
        .share_mode(FILE_SHARE_READ.0)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return MirrorCleanupResult::Dequeue,
        Err(_) => {
            // File is currently open for write/delete over SMB or local editor -> retry later!
            return MirrorCleanupResult::RetryLater;
        }
    };

    let raw_handle = HANDLE(file.as_raw_handle() as *mut _);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let info_ok = unsafe { GetFileInformationByHandle(raw_handle, &mut info).is_ok() };
    if !info_ok {
        return MirrorCleanupResult::RetryLater;
    }

    let actual_size = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
    if let Some(exp_sz) = expected_size {
        if actual_size != exp_sz.max(0) as u64 {
            // User modified size -> preserve user's edited copy!
            return MirrorCleanupResult::Dequeue;
        }
    }

    if let Some(exp_fid) = expected_file_id {
        let actual_fid = format!(
            "{:08x}:{:08x}:{:08x}",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        );
        if actual_fid != exp_fid {
            // Replaced by another file -> preserve user's file!
            return MirrorCleanupResult::Dequeue;
        }
    }

    if let Some(exp_sha) = expected_sha256 {
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 65536];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(_) => return MirrorCleanupResult::RetryLater,
            }
        }
        let actual_sha = hex::encode(hasher.finalize());
        if !constant_time_eq(&actual_sha, exp_sha) {
            // User modified content in-place (even same byte size!) -> preserve user's file!
            return MirrorCleanupResult::Dequeue;
        }
    }

    let disp = FILE_DISPOSITION_INFO {
        DeleteFile: true.into(),
    };
    let deleted = unsafe {
        SetFileInformationByHandle(
            raw_handle,
            FileDispositionInfo,
            &disp as *const _ as *const _,
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
        .is_ok()
    };
    if deleted {
        MirrorCleanupResult::Dequeue
    } else {
        MirrorCleanupResult::RetryLater
    }
}

pub fn win32_file_identity_from_file(file: &std::fs::File) -> Option<(String, u32)> {
    let handle = HANDLE(file.as_raw_handle() as *mut _);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        if GetFileInformationByHandle(handle, &mut info).is_ok() {
            let id = format!(
                "{:08x}:{:08x}:{:08x}",
                info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
            );
            return Some((id, info.nNumberOfLinks));
        }
    }
    None
}

pub fn win32_file_identity(path: &Path) -> Option<(String, u32)> {
    let file = std::fs::File::open(path).ok()?;
    win32_file_identity_from_file(&file)
}

/// Queries the canonical lowercase executable path of a live Win32 process `pid`.
pub fn query_process_exe_canonical(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 2048];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_h,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(proc_h);
        if !ok || size == 0 {
            return None;
        }
        let raw_str = String::from_utf16_lossy(&buf[..size as usize]);
        let p = PathBuf::from(raw_str);
        let canon = p.canonicalize().unwrap_or(p);
        Some(canon.to_string_lossy().to_ascii_lowercase())
    }
}

fn named_file_prep_gate(transfer_id: &str) -> Arc<Mutex<()>> {
    static GATES: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map_mutex = GATES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_mutex.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 512 {
        map.retain(|_, v| Arc::strong_count(v) > 1);
    }
    map.entry(transfer_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub fn ensure_clean_named_file(item: &TransferItem, staging_dir: &Path) -> Result<PathBuf, String> {
    if item.direction == "inbound" {
        if let Some(exp) = &item.exported_path {
            let p = PathBuf::from(exp);
            if let Ok(m) = std::fs::metadata(&p) {
                if m.is_file() && m.len() == item.size_bytes.max(0) as u64 {
                    return Ok(p);
                }
            }
        }
    }
    let sha_tag = &item.sha256[..item.sha256.len().min(16)];
    let safe_id: String = item
        .id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(64)
        .collect();
    let bucket_key = format!(
        "{}-{}",
        if safe_id.is_empty() { "item" } else { &safe_id },
        if sha_tag.is_empty() { "0" } else { sha_tag }
    );
    let gate = named_file_prep_gate(&bucket_key);
    let _guard = gate.lock().unwrap_or_else(|e| e.into_inner());

    let src = PathBuf::from(&item.stored_path);
    if !src.exists() {
        return Err("原件文件不存在".into());
    }
    let drag_dir = staging_dir.join("named").join(&bucket_key);
    std::fs::create_dir_all(&drag_dir).map_err(|e| format!("创建临时导出目录失败：{e}"))?;
    let safe_leaf = crate::transfer::sanitize_filename(&item.name, "file", "dat");
    let clean_target = drag_dir.join(&safe_leaf);
    if clean_target.parent() != Some(drag_dir.as_path()) {
        return Err("非法临时文件路径".into());
    }
    let expected_len = item.size_bytes.max(0) as u64;
    let is_valid_file = |p: &Path| -> bool {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.len() == expected_len)
            .unwrap_or(false)
    };
    if !is_valid_file(&clean_target) {
        let part_target = drag_dir.join(format!(".tmp-{}.part", Uuid::new_v4()));
        match std::fs::copy(&src, &part_target) {
            Ok(copied) if copied == expected_len => {}
            Ok(copied) => {
                let _ = std::fs::remove_file(&part_target);
                return Err(format!("原件长度异常：期望 {expected_len} 字节，实际 {copied} 字节"));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&part_target);
                return Err(format!("准备命名文件失败：{e}"));
            }
        }
        if let Err(e) = std::fs::rename(&part_target, &clean_target) {
            if is_valid_file(&clean_target) {
                let _ = std::fs::remove_file(&part_target);
                return Ok(clean_target);
            }
            // Existing `clean_target` is locked on Windows with a stale/invalid size: publish into an isolated fresh bucket
            // so the caller still receives a complete file bearing the exact clean leaf name!
            let alt_dir = staging_dir
                .join("named")
                .join(format!("{bucket_key}-{}", Uuid::new_v4()));
            if std::fs::create_dir_all(&alt_dir).is_ok() {
                let alt_target = alt_dir.join(&safe_leaf);
                if alt_target.parent() == Some(alt_dir.as_path())
                    && std::fs::rename(&part_target, &alt_target).is_ok()
                {
                    return Ok(alt_target);
                }
            }
            let _ = std::fs::remove_file(&part_target);
            return Err(format!("发布命名文件失败：{e}"));
        }
    }
    Ok(clean_target)
}

pub fn detect_system_ui_language() -> &'static str {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // PRIMARYLANGID(langid) == LANG_CHINESE (0x04) covers Simplified & Traditional Chinese Windows UIs
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    if (lang_id & 0x03ff) == 0x04 {
        "zh"
    } else {
        "en"
    }
}

struct OwnedHGlobal(Option<HGLOBAL>);

impl OwnedHGlobal {
    fn new(h: HGLOBAL) -> Self {
        Self(Some(h))
    }

    fn into_handle_transferred(mut self) -> HANDLE {
        let h = self.0.take().expect("OwnedHGlobal already consumed");
        HANDLE(h.0)
    }
}

impl Drop for OwnedHGlobal {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = GlobalFree(Some(h));
            }
        }
    }
}

pub fn copy_text_to_system_clipboard(
    owner_hwnd_raw: isize,
    text: &str,
    is_en: bool,
) -> Result<(), String> {
    let hmem = alloc_unicode_text_hglobal(text)?;
    publish_prepared_clipboard(owner_hwnd_raw, Some(hmem), None, None, is_en)
}

pub fn copy_transfer_to_system_clipboard(
    owner_hwnd_raw: isize,
    item: &TransferItem,
    preview_png: &Path,
    staging_dir: &Path,
    mode: &str,
    is_en: bool,
) -> Result<String, String> {
    if mode == "text"
        || item.kind == "text"
        || (mode == "auto" && item.kind == "code" && item.text_content.is_some())
    {
        let content;
        let text = if let Some(t) = &item.text_content {
            t
        } else {
            content = std::fs::read_to_string(&item.stored_path).map_err(|e| {
                if is_en {
                    format!("Failed to read text: {e}")
                } else {
                    format!("读取文本失败：{e}")
                }
            })?;
            &content
        };
        copy_text_to_system_clipboard(owner_hwnd_raw, text, is_en)?;
        return Ok(if is_en {
            "Copied text to clipboard".into()
        } else {
            "已复制文本到剪贴板".into()
        });
    }

    let named_file = ensure_clean_named_file(item, staging_dir)?;
    let hdrop_hmem = alloc_hdrop_hglobal(&named_file)?;

    if item.kind == "image" && mode != "file" {
        if let Some((rgba, w, h)) = load_rgba_for_clipboard(Path::new(&item.stored_path), preview_png) {
            // Build bottom-up BGRA CF_DIB directly inside target HGLOBAL BEFORE acquiring OpenClipboard,
            // then drop `rgba` immediately so peak RAM is 1x fewer full-frame buffer and clipboard lock hold is <50us!
            let dib_res = alloc_cf_dib_bgra_hglobal(&rgba, w, h);
            drop(rgba);
            if let Ok(dib_hmem) = dib_res {
                publish_prepared_clipboard(
                    owner_hwnd_raw,
                    None,
                    Some(dib_hmem),
                    Some(hdrop_hmem),
                    is_en,
                )?;
                return Ok(if is_en {
                    "Copied image to clipboard".into()
                } else {
                    "已复制图像到剪贴板".into()
                });
            }
        }
    }

    publish_prepared_clipboard(owner_hwnd_raw, None, None, Some(hdrop_hmem), is_en)?;
    Ok(if is_en {
        format!("Copied \"{}\" to clipboard", item.name)
    } else {
        format!("已复制「{}」到剪贴板", item.name)
    })
}

fn load_rgba_for_clipboard(stored_path: &Path, preview_png: &Path) -> Option<(Vec<u8>, u32, u32)> {
    let source = if stored_path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp"))
    {
        stored_path
    } else if preview_png.exists() {
        preview_png
    } else {
        stored_path
    };

    if let Ok(reader) = ImageReader::open(source) {
        if let Ok(reader) = reader.with_guessed_format() {
            if let Ok(img) = reader.decode() {
                // Consume DynamicImage without cloning when already Rgba8
                let rgba = img.into_rgba8();
                let (w, h) = rgba.dimensions();
                return Some((rgba.into_raw(), w, h));
            }
        }
    }
    decode_image_with_wic(stored_path).ok()
}

fn alloc_cf_dib_bgra_hglobal(rgba: &[u8], width: u32, height: u32) -> Result<OwnedHGlobal, String> {
    let hdr_size = size_of::<BITMAPINFOHEADER>();
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "图像行宽溢出".to_string())?;
    let img_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "图像像素大小溢出".to_string())?;
    let total_bytes = hdr_size
        .checked_add(img_bytes)
        .ok_or_else(|| "DIB 缓冲大小溢出".to_string())?;
    if rgba.len() < img_bytes {
        return Err("RGBA 像素长度不足".into());
    }

    let bmi = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: width as i32,
        biHeight: height as i32, // Positive height = standard bottom-up DIB for maximum app compatibility
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: img_bytes as u32,
        biXPelsPerMeter: 3780,
        biYPelsPerMeter: 3780,
        biClrUsed: 0,
        biClrImportant: 0,
    };

    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_bytes)
            .map_err(|e| format!("分配剪贴板图像内存失败：{e}"))?;
        let owned = OwnedHGlobal::new(hmem);
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            return Err("锁定剪贴板图像内存失败".into());
        }
        copy_nonoverlapping(&bmi as *const _ as *const u8, ptr, hdr_size);

        let dst_pixels = std::slice::from_raw_parts_mut(ptr.add(hdr_size), img_bytes);
        for y in 0..(height as usize) {
            let src_row = &rgba[y * row_bytes..(y + 1) * row_bytes];
            let dst_y = (height as usize) - 1 - y;
            let dst_row = &mut dst_pixels[dst_y * row_bytes..(dst_y + 1) * row_bytes];
            for (d, s) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
                d[0] = s[2]; // B
                d[1] = s[1]; // G
                d[2] = s[0]; // R
                d[3] = s[3]; // A
            }
        }
        let _ = GlobalUnlock(hmem);
        Ok(owned)
    }
}

fn alloc_global_owned(bytes: &[u8]) -> Result<OwnedHGlobal, String> {
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
            .map_err(|e| format!("分配剪贴板内存失败：{e}"))?;
        let owned = OwnedHGlobal::new(hmem);
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return Err("锁定剪贴板内存失败".into());
        }
        copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(hmem);
        Ok(owned)
    }
}

fn alloc_unicode_text_hglobal(text: &str) -> Result<OwnedHGlobal, String> {
    let wide = to_wide(text);
    let raw_bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    alloc_global_owned(raw_bytes)
}

fn alloc_hdrop_hglobal(file_path: &Path) -> Result<OwnedHGlobal, String> {
    let drop_bytes = build_cf_hdrop_bytes(file_path);
    alloc_global_owned(&drop_bytes)
}

fn build_cf_hdrop_bytes(file_path: &Path) -> Vec<u8> {
    let canonical = file_path.canonicalize().unwrap_or_else(|_| file_path.to_path_buf());
    let mut clean_str = canonical.to_string_lossy().into_owned();
    if let Some(stripped) = clean_str.strip_prefix(r"\\?\") {
        clean_str = stripped.to_string();
    }
    let mut wide: Vec<u16> = OsStr::new(&clean_str).encode_wide().collect();
    wide.push(0); // file null terminator
    wide.push(0); // double-null list terminator

    let df = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut buf = vec![0u8; size_of::<DROPFILES>() + wide.len() * 2];
    unsafe {
        copy_nonoverlapping(&df as *const _ as *const u8, buf.as_mut_ptr(), size_of::<DROPFILES>());
        copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            buf.as_mut_ptr().add(size_of::<DROPFILES>()),
            wide.len() * 2,
        );
    }
    buf
}

fn fallback_clipboard_hwnd() -> Option<HWND> {
    static MSG_HWND: OnceLock<isize> = OnceLock::new();
    let raw = *MSG_HWND.get_or_init(|| unsafe {
        let class_name = to_wide("STATIC");
        let win_name = to_wide("AirBridgeClipboardOwner");
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(win_name.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(HINSTANCE::default()),
            None,
        )
        .map(|h| h.0 as isize)
        .unwrap_or(0)
    });
    (raw != 0).then(|| HWND(raw as *mut _))
}

fn publish_prepared_clipboard(
    owner_hwnd_raw: isize,
    text_hmem: Option<OwnedHGlobal>,
    dib_hmem: Option<OwnedHGlobal>,
    hdrop_hmem: Option<OwnedHGlobal>,
    is_en: bool,
) -> Result<(), String> {
    let _serial = CLIPBOARD_LOCK.lock().map_err(|_| {
        if is_en {
            "Clipboard lock error".to_string()
        } else {
            "剪贴板同步锁异常".to_string()
        }
    })?;
    let owner_opt = if owner_hwnd_raw != 0 {
        Some(HWND(owner_hwnd_raw as *mut _))
    } else {
        fallback_clipboard_hwnd()
    };
    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(owner_opt).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !opened {
            return Err(if is_en {
                "System clipboard is busy in another app — please try again".into()
            } else {
                "系统剪贴板正被其他程序占用，请稍后重试".into()
            });
        }

        let res: Result<(), String> = (|| {
            EmptyClipboard().map_err(|e| {
                if is_en {
                    format!("Failed to clear clipboard: {e}")
                } else {
                    format!("清空系统剪贴板失败：{e}")
                }
            })?;

            if let Some(hmem) = text_hmem {
                let raw = hmem.0.expect("text HGLOBAL");
                SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(raw.0))).map_err(|e| {
                    if is_en {
                        format!("Failed to write clipboard text: {e}")
                    } else {
                        format!("写入剪贴板文本失败：{e}")
                    }
                })?;
                let _ = hmem.into_handle_transferred();
            }

            if let Some(hmem) = dib_hmem {
                let raw = hmem.0.expect("dib HGLOBAL");
                SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(raw.0))).map_err(|e| {
                    if is_en {
                        format!("Failed to write clipboard image: {e}")
                    } else {
                        format!("写入剪贴板图像失败：{e}")
                    }
                })?;
                let _ = hmem.into_handle_transferred();
            }

            if let Some(hmem) = hdrop_hmem {
                let raw = hmem.0.expect("hdrop HGLOBAL");
                SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(raw.0))).map_err(|e| {
                    if is_en {
                        format!("Failed to write clipboard file: {e}")
                    } else {
                        format!("写入剪贴板文件失败：{e}")
                    }
                })?;
                let _ = hmem.into_handle_transferred();
            }
            Ok(())
        })();

        let _ = CloseClipboard();
        res
    }
}

pub fn is_primary_mouse_drag_active(hwnd_raw: isize) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
        fn IsWindow(hwnd: *mut core::ffi::c_void) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
    }
    const SM_SWAPBUTTON: i32 = 23;
    const VK_LBUTTON: i32 = 0x01;
    const VK_RBUTTON: i32 = 0x02;
    unsafe {
        if hwnd_raw != 0 && IsWindow(hwnd_raw as *mut _) == 0 {
            return false;
        }
        let vkey = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        (GetAsyncKeyState(vkey) as u16 & 0x8000) != 0
    }
}

pub fn perform_native_file_drag(hwnd_raw: isize, file_path: &Path) -> Result<(), String> {
    let canonical = file_path
        .canonicalize()
        .map_err(|_| "待拖拽文件不存在".to_string())?;
    let mut clean_str = canonical.to_string_lossy().into_owned();
    if let Some(stripped) = clean_str.strip_prefix(r"\\?\") {
        clean_str = stripped.to_string();
    }
    let wide = to_wide(&clean_str);
    let hwnd = HWND(hwnd_raw as *mut _);

    unsafe {
        let _com = ComGuard::init_sta();
        let shell_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
            .map_err(|e| format!("构造系统文件项失败：{e}"))?;
        let data_obj: IDataObject = shell_item
            .BindToHandler(None, &BHID_DataObject)
            .map_err(|e| format!("构造拖拽数据对象失败：{e}"))?;

        let _ = SHDoDragDrop(
            Some(hwnd),
            &data_obj,
            None::<&IDropSource>,
            DROPEFFECT_COPY | DROPEFFECT_MOVE,
        );
    }
    Ok(())
}

pub fn open_with_default_app(path: &Path) -> Result<(), String> {
    let canonical = path.canonicalize().map_err(|_| "文件不存在".to_string())?;
    let mut clean_str = canonical.to_string_lossy().into_owned();
    if let Some(stripped) = clean_str.strip_prefix(r"\\?\") {
        clean_str = stripped.to_string();
    }
    let verb = to_wide("open");
    let file = to_wide(&clean_str);
    unsafe {
        let res = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as usize) <= 32 {
            return Err("无法调用系统默认应用打开该文件".into());
        }
    }
    Ok(())
}

pub fn reveal_in_explorer(path: &Path, select_item: bool) -> Result<(), String> {
    let canonical = path.canonicalize().map_err(|_| "路径不存在".to_string())?;
    let mut clean_str = canonical.to_string_lossy().into_owned();
    if let Some(stripped) = clean_str.strip_prefix(r"\\?\") {
        clean_str = stripped.to_string();
    }
    let sys_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let explorer = Path::new(&sys_root).join("explorer.exe");

    let mut cmd = std::process::Command::new(explorer);
    if select_item {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(format!(r#"/select,"{clean_str}""#));
    } else {
        cmd.arg(&clean_str);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("打开资源管理器失败：{e}"))
}

pub fn pick_folder_dialog(hwnd_raw: isize, title: &str) -> Result<Option<PathBuf>, String> {
    unsafe {
        let _com = ComGuard::init_sta();
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("打开目录选择器失败：{e}"))?;
        let opts = dialog.GetOptions().map_err(|e| e.to_string())?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .map_err(|e| e.to_string())?;
        let wtitle = to_wide(title);
        let _ = dialog.SetTitle(PCWSTR(wtitle.as_ptr()));

        if !show_dialog_centered(&dialog, hwnd_raw)? {
            return Ok(None);
        }
        let item = dialog.GetResult().map_err(|e| e.to_string())?;
        let pwstr: PWSTR = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| e.to_string())?;
        let path_str = pwstr.to_string().map_err(|e| e.to_string())?;
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        Ok(Some(PathBuf::from(path_str)))
    }
}

pub fn pick_multiple_files_dialog(hwnd_raw: isize, title: &str) -> Result<Vec<PathBuf>, String> {
    unsafe {
        let _com = ComGuard::init_sta();
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("打开文件选择器失败：{e}"))?;
        let opts = dialog.GetOptions().map_err(|e| e.to_string())?;
        dialog
            .SetOptions(
                opts | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST,
            )
            .map_err(|e| e.to_string())?;
        let wtitle = to_wide(title);
        let _ = dialog.SetTitle(PCWSTR(wtitle.as_ptr()));

        if !show_dialog_centered(&dialog, hwnd_raw)? {
            return Ok(Vec::new());
        }
        let results = dialog.GetResults().map_err(|e| e.to_string())?;
        let count = results.GetCount().map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(item) = results.GetItemAt(i) {
                if let Ok(pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    if let Ok(s) = pwstr.to_string() {
                        out.push(PathBuf::from(s));
                    }
                    windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
                }
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PdfPageSize {
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PdfDocMeta {
    pub page_count: u32,
    pub target_phys_long_edge: u32,
    pub pages: Vec<PdfPageSize>,
}

struct ComInitGuard(bool);

impl ComInitGuard {
    fn new_mta() -> Self {
        use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let should_uninit = hr == S_OK || hr == S_FALSE;
        let _ = RPC_E_CHANGED_MODE;
        Self(should_uninit)
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

fn pdf_budget_for_page_count(page_count: u32) -> (u32, u64) {
    if page_count <= 2 {
        // 1-2 page invoices/forms: crisp 2880px physical long edge (~21 MiB single RGBA surface)
        (2880, 5_600_000)
    } else {
        // 3+ page documents: 2048px physical long edge (~11 MiB per visible page)
        (2048, 3_000_000)
    }
}

fn parse_png_ihdr_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

static WINRT_PDF_PX_PER_DIP_MILLI: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

fn open_winrt_pdf_document(pdf_path: &Path) -> Result<windows::Data::Pdf::PdfDocument, String> {
    use windows::core::HSTRING;
    use windows::Data::Pdf::PdfDocument;
    use windows::Storage::StorageFile;

    let canon = pdf_path
        .canonicalize()
        .map_err(|e| format!("无法解析 PDF 路径：{e}"))?;
    let raw = canon.to_string_lossy();
    let dos_path = raw.strip_prefix(r"\\?\").unwrap_or(&raw);

    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(dos_path))
        .map_err(|e| format!("打开 PDF 文件句柄失败：{e}"))?
        .get()
        .map_err(|e| format!("读取 PDF 存储对象失败：{e}"))?;

    let doc = PdfDocument::LoadFromFileAsync(&file)
        .map_err(|e| format!("解析 PDF 文档失败：{e}"))?
        .get()
        .map_err(|e| format!("加载 PDF 内容失败：{e}"))?;

    if doc.IsPasswordProtected().unwrap_or(false) {
        return Err("PDF 文档受密码保护".into());
    }
    Ok(doc)
}

pub fn inspect_pdf_document(pdf_path: &Path) -> Result<PdfDocMeta, String> {
    let _com = ComInitGuard::new_mta();
    let doc = open_winrt_pdf_document(pdf_path)?;
    let count = doc.PageCount().map_err(|e| format!("读取页数失败：{e}"))?;
    if count == 0 {
        return Err("PDF 文档不包含有效页面".into());
    }
    let inspect_limit = count.min(200);
    let (target_phys_long_edge, _) = pdf_budget_for_page_count(inspect_limit);
    let mut pages = Vec::with_capacity(inspect_limit as usize);
    for idx in 0..inspect_limit {
        let page = doc.GetPage(idx).map_err(|e| format!("读取第 {} 页失败：{e}", idx + 1))?;
        let sz = page.Size().map_err(|e| format!("读取页面尺寸失败：{e}"))?;
        let _ = page.Close();
        pages.push(PdfPageSize {
            width: sz.Width.max(1.0),
            height: sz.Height.max(1.0),
        });
    }
    Ok(PdfDocMeta {
        page_count: inspect_limit,
        target_phys_long_edge,
        pages,
    })
}

fn render_winrt_page_to_vec(
    page: &windows::Data::Pdf::PdfPage,
    dst_dip_w: u32,
    dst_dip_h: u32,
) -> Result<Vec<u8>, String> {
    use windows::Data::Pdf::PdfPageRenderOptions;
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    use windows::UI::Color;

    let opts = PdfPageRenderOptions::new().map_err(|e| e.to_string())?;
    opts.SetDestinationWidth(dst_dip_w.max(1))
        .map_err(|e| e.to_string())?;
    opts.SetDestinationHeight(dst_dip_h.max(1))
        .map_err(|e| e.to_string())?;
    opts.SetBackgroundColor(Color {
        A: 255,
        R: 255,
        G: 255,
        B: 255,
    })
    .map_err(|e| e.to_string())?;
    let _ = opts.SetIsIgnoringHighContrast(true);

    let mem_stream = InMemoryRandomAccessStream::new().map_err(|e| e.to_string())?;
    page.RenderWithOptionsToStreamAsync(&mem_stream, &opts)
        .map_err(|e| format!("启动 PDF 页面渲染失败：{e}"))?
        .get()
        .map_err(|e| format!("渲染 PDF 页面位图失败：{e}"))?;

    mem_stream.Seek(0).map_err(|e| e.to_string())?;
    let total_bytes = mem_stream.Size().map_err(|e| e.to_string())? as usize;
    if total_bytes == 0 {
        return Err("PDF 页面渲染结果为空".into());
    }
    let reader = DataReader::CreateDataReader(&mem_stream).map_err(|e| e.to_string())?;
    reader
        .LoadAsync(total_bytes as u32)
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?;
    let mut out = vec![0u8; total_bytes];
    reader.ReadBytes(&mut out).map_err(|e| e.to_string())?;
    let _ = reader.Close();
    let _ = mem_stream.Close();
    Ok(out)
}

pub fn render_pdf_page_png(pdf_path: &Path, page_index: u32) -> Result<Vec<u8>, String> {
    use std::sync::atomic::Ordering;

    let _com = ComInitGuard::new_mta();
    let doc = open_winrt_pdf_document(pdf_path)?;
    let count = doc.PageCount().map_err(|e| e.to_string())?;
    if page_index >= count {
        return Err("请求的 PDF 页码超出范围".into());
    }
    let inspect_limit = count.min(200);
    let (max_phys_edge, max_phys_area) = pdf_budget_for_page_count(inspect_limit);

    let page = doc
        .GetPage(page_index)
        .map_err(|e| format!("读取 PDF 页面失败：{e}"))?;
    let sz = page.Size().map_err(|e| e.to_string())?;
    let w = sz.Width.max(1.0) as f64;
    let h = sz.Height.max(1.0) as f64;

    // One-time (<2ms) empirical calibration of WinRT's DIP -> physical PNG pixel multiplier
    let mut milli = WINRT_PDF_PX_PER_DIP_MILLI.load(Ordering::Relaxed);
    if milli == 0 {
        let probe_h = ((120.0 * h / w).round() as u32).max(1);
        if let Ok(probe_png) = render_winrt_page_to_vec(&page, 120, probe_h) {
            if let Some((actual_w, _)) = parse_png_ihdr_dimensions(&probe_png) {
                let measured = ((actual_w as f64 / 120.0) * 1000.0).round() as u32;
                milli = measured.clamp(500, 4000);
                WINRT_PDF_PX_PER_DIP_MILLI.store(milli, Ordering::Relaxed);
            }
        }
        if milli == 0 {
            milli = 1000;
        }
    }
    let px_per_dip = (milli as f64 / 1000.0).clamp(0.5, 4.0);

    // Enforce both physical long-edge cap and total pixel-area cap before WinRT allocates surface
    let longest = w.max(h);
    let edge_scale = max_phys_edge as f64 / longest;
    let area_scale = (max_phys_area as f64 / (w * h)).sqrt();
    let phys_scale = edge_scale.min(area_scale).clamp(0.05, 6.0);
    let target_phys_w = (w * phys_scale).round().max(1.0);
    let target_phys_h = (h * phys_scale).round().max(1.0);

    let dst_dip_w = (target_phys_w / px_per_dip).round().max(1.0) as u32;
    let dst_dip_h = (target_phys_h / px_per_dip).round().max(1.0) as u32;

    let out = render_winrt_page_to_vec(&page, dst_dip_w, dst_dip_h)?;
    let _ = page.Close();

    // Self-correct calibration if display DPI changed mid-session
    if let Some((actual_w, _)) = parse_png_ihdr_dimensions(&out) {
        let observed_milli = ((actual_w as f64 / dst_dip_w.max(1) as f64) * 1000.0).round() as u32;
        if observed_milli >= 500 && observed_milli <= 4000 && observed_milli.abs_diff(milli) > 40 {
            WINRT_PDF_PX_PER_DIP_MILLI.store(observed_milli, Ordering::Relaxed);
        }
    }

    Ok(out)
}
