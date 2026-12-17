//! One-shot recycling for user-visible inbound exports. Never enqueue for later deletion.
use super::{constant_time_eq, to_wide, ComGuard};
use crate::db::{ExportCandidate, RecyclePlan};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::OnceLock;
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
    E_ABORT, E_NOINTERFACE, E_POINTER, HANDLE, S_OK,
};
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Vtbl,
    IShellItem, SHCreateItemFromParsingName, COPYENGINE_E_PATH_NOT_FOUND_SRC,
    COPYENGINE_E_SHARING_VIOLATION_SRC, FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE,
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_NO_CONNECTED_ELEMENTS, FOF_SILENT,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
};

#[derive(Default, serde::Serialize)]
pub(crate) struct LocalCleanup {
    recycled: usize,
    modified: usize,
    in_use: usize,
    missing: usize,
    shared: usize,
    skipped: usize,
}

#[derive(Clone, Copy)]
enum Keep {
    Modified,
    InUse,
    Missing,
    Skipped,
}

pub(crate) async fn recycle_exports(plan: RecyclePlan) -> LocalCleanup {
    let mut totals = LocalCleanup {
        shared: plan.shared,
        skipped: plan.skipped,
        ..Default::default()
    };
    let n = plan.files.len();
    if n == 0 {
        return totals;
    }
    tokio::task::spawn_blocking(move || {
        let sta = unsafe { ComGuard::init_sta() };
        for file in plan.files {
            match recycle_one(file, sta.should_uninit) {
                Ok(()) => totals.recycled += 1,
                Err(Keep::Modified) => totals.modified += 1,
                Err(Keep::InUse) => totals.in_use += 1,
                Err(Keep::Missing) => totals.missing += 1,
                Err(Keep::Skipped) => totals.skipped += 1,
            }
        }
        totals
    })
    .await
    .unwrap_or_else(|_| LocalCleanup {
        shared: plan.shared,
        skipped: plan.skipped + n,
        ..Default::default()
    })
}

fn classify(hr: HRESULT) -> Keep {
    if hr == ERROR_SHARING_VIOLATION.to_hresult()
        || hr == ERROR_LOCK_VIOLATION.to_hresult()
        || hr == COPYENGINE_E_SHARING_VIOLATION_SRC
    {
        Keep::InUse
    } else if hr == ERROR_FILE_NOT_FOUND.to_hresult()
        || hr == ERROR_PATH_NOT_FOUND.to_hresult()
        || hr == COPYENGINE_E_PATH_NOT_FOUND_SRC
    {
        Keep::Missing
    } else {
        Keep::Skipped
    }
}

fn io_error(error: io::Error) -> Keep {
    error
        .raw_os_error()
        .map(|n| classify(HRESULT::from_win32(n as u32)))
        .unwrap_or(Keep::Skipped)
}

fn check_path(raw: &str) -> Result<(), Keep> {
    // Only unambiguous local absolute drive paths. Don't pass device paths, ADS,
    // UNC paths or names silently normalized by the Shell to DeleteItem.
    let bytes = raw.as_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || &bytes[1..3] != b":\\"
        || raw[3..].contains([':', '/', '\0'])
        || raw[3..]
            .split('\\')
            .any(|s| s.is_empty() || s.ends_with(['.', ' ']))
    {
        return Err(Keep::Skipped);
    }
    let root = to_wide(&raw[..3]);
    // DRIVE_REMOVABLE = 2, DRIVE_FIXED = 3 (WindowsProgramming feature not needed).
    if !matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3) {
        return Err(Keep::Skipped);
    }
    let path = Path::new(raw);
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = std::fs::symlink_metadata(part).map_err(io_error)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || (part == path && !meta.is_file())
        {
            return Err(Keep::Skipped);
        }
    }
    Ok(())
}

fn verified_handle(file: &ExportCandidate, hash: bool) -> Result<(File, u64), Keep> {
    check_path(&file.path)?;
    let mut opts = OpenOptions::new();
    opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    if hash {
        opts.read(true).share_mode(FILE_SHARE_READ.0);
    } else {
        opts.access_mode(FILE_READ_ATTRIBUTES.0);
    }
    let mut handle = opts.open(&file.path).map_err(io_error)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(handle.as_raw_handle()), &mut info) }
        .map_err(|e| classify(e.code()))?;
    if info.nNumberOfLinks != 1
        || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0)
            != 0
    {
        return Err(Keep::Skipped);
    }
    let id = format!(
        "{:08x}:{:08x}:{:08x}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    );
    let size = ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64;
    if file.file_id.as_deref() != Some(&id) || size != file.size as u64 {
        return Err(Keep::Modified);
    }
    if hash {
        let mut sha = Sha256::new();
        let mut buf = [0_u8; 65536];
        loop {
            let n = handle.read(&mut buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
        }
        if !constant_time_eq(&hex::encode(sha.finalize()), &file.sha256) {
            return Err(Keep::Modified);
        }
    }
    let time = info.ftLastWriteTime;
    Ok((
        handle,
        ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64,
    ))
}

fn recycle_one(file: ExportCandidate, sta_ready: bool) -> Result<(), Keep> {
    if file.file_id.as_deref().is_none_or(|s| s.trim().is_empty())
        || file.size < 0
        || file.sha256.len() != 64
        || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Keep::Skipped);
    }
    let (proof, write_time) = verified_handle(&file, true)?;
    if !sta_ready {
        return Err(Keep::Skipped);
    }
    let wide = to_wide(&file.path);
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
            .map_err(|_| Keep::Skipped)?;
        op.SetOperationFlags(
            FOFX_RECYCLEONDELETE
                | FOFX_ADDUNDORECORD
                | FOF_NO_CONNECTED_ELEMENTS
                | FOF_SILENT
                | FOF_NOCONFIRMATION
                | FOF_NOERRORUI,
        )
        .map_err(|_| Keep::Skipped)?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
            .map_err(|e| classify(e.code()))?;
        let sink = Sink::create(file, write_time);
        op.DeleteItem(&item, &sink)
            .map_err(|e| classify(e.code()))?;
        let state = &*sink.as_raw().cast::<Sink>();
        // Shell needs delete sharing. Release the read lock only after preparing
        // this one operation, then recheck the identity here and in PreDeleteItem.
        drop(proof);
        state.recheck()?;
        let performed = op.PerformOperations();
        let aborted = op.GetAnyOperationsAborted();
        if let Some(&reason) = state.veto.get() {
            return Err(reason);
        }
        let result = HRESULT(state.result.load(Ordering::Acquire));
        if result.is_err() && result != E_ABORT {
            return Err(classify(result));
        }
        performed.map_err(|e| classify(e.code()))?;
        if aborted.map_err(|_| Keep::Skipped)?.as_bool()
            || result.is_err()
            || !state.approved.load(Ordering::Acquire)
            || !state.in_bin.load(Ordering::Acquire)
        {
            return Err(Keep::Skipped);
        }
    }
    Ok(())
}

// One COM object per file. The interface owns the initial Box reference, and
// Shell can retain it via AddRef. All callbacks use the exact windows 0.61 ABI.
type Ptr = *mut c_void;
#[repr(C)]
struct Sink {
    vtable: &'static IFileOperationProgressSink_Vtbl,
    refs: AtomicU32,
    approved: AtomicBool,
    veto: OnceLock<Keep>,
    result: AtomicI32,
    in_bin: AtomicBool,
    file: ExportCandidate,
    write_time: u64,
}

impl Sink {
    fn create(file: ExportCandidate, write_time: u64) -> IFileOperationProgressSink {
        let state = Box::new(Self {
            vtable: &Self::TABLE,
            refs: AtomicU32::new(1),
            approved: AtomicBool::new(false),
            veto: OnceLock::new(),
            result: AtomicI32::new(E_ABORT.0),
            in_bin: AtomicBool::new(false),
            file,
            write_time,
        });
        unsafe { IFileOperationProgressSink::from_raw(Box::into_raw(state).cast()) }
    }

    fn recheck(&self) -> Result<(), Keep> {
        let (_, time) = verified_handle(&self.file, false)?;
        if time != self.write_time {
            return Err(Keep::Modified);
        }
        Ok(())
    }

    unsafe extern "system" fn query(this: Ptr, iid: *const GUID, out: *mut Ptr) -> HRESULT {
        if iid.is_null() || out.is_null() {
            return E_POINTER;
        }
        *out = std::ptr::null_mut();
        if *iid != IUnknown::IID && *iid != IFileOperationProgressSink::IID {
            return E_NOINTERFACE;
        }
        Self::add_ref(this);
        *out = this;
        S_OK
    }

    unsafe extern "system" fn add_ref(this: Ptr) -> u32 {
        (*this.cast::<Sink>()).refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: Ptr) -> u32 {
        let left = (*this.cast::<Sink>()).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this.cast::<Sink>()));
        }
        left
    }

    unsafe extern "system" fn pre_delete(this: Ptr, flags: u32, _: Ptr) -> HRESULT {
        let state = &*this.cast::<Sink>();
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            let _ = state.veto.set(Keep::Skipped);
            return E_ABORT;
        }
        if let Err(reason) = state.recheck() {
            let _ = state.veto.set(reason);
            return E_ABORT;
        }
        state.approved.store(true, Ordering::Release);
        S_OK
    }

    unsafe extern "system" fn post_delete(
        this: Ptr,
        _: u32,
        _: Ptr,
        hr: HRESULT,
        new_item: Ptr,
    ) -> HRESULT {
        let state = &*this.cast::<Sink>();
        state.in_bin.store(!new_item.is_null(), Ordering::Release);
        state.result.store(hr.0, Ordering::Release);
        S_OK
    }

    unsafe extern "system" fn ok(_: Ptr) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn finish(_: Ptr, _: HRESULT) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn progress(_: Ptr, _: u32, _: u32) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn pre_name(_: Ptr, _: u32, _: Ptr, _: PCWSTR) -> HRESULT {
        E_ABORT
    }
    unsafe extern "system" fn post_name(
        _: Ptr,
        _: u32,
        _: Ptr,
        _: PCWSTR,
        _: HRESULT,
        _: Ptr,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn pre_move(_: Ptr, _: u32, _: Ptr, _: Ptr, _: PCWSTR) -> HRESULT {
        E_ABORT
    }
    unsafe extern "system" fn post_move(
        _: Ptr,
        _: u32,
        _: Ptr,
        _: Ptr,
        _: PCWSTR,
        _: HRESULT,
        _: Ptr,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn post_new(
        _: Ptr,
        _: u32,
        _: Ptr,
        _: PCWSTR,
        _: PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ptr,
    ) -> HRESULT {
        S_OK
    }

    const TABLE: IFileOperationProgressSink_Vtbl = IFileOperationProgressSink_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: Self::query,
            AddRef: Self::add_ref,
            Release: Self::release,
        },
        StartOperations: Self::ok,
        FinishOperations: Self::finish,
        PreRenameItem: Self::pre_name,
        PostRenameItem: Self::post_name,
        PreMoveItem: Self::pre_move,
        PostMoveItem: Self::post_move,
        PreCopyItem: Self::pre_move,
        PostCopyItem: Self::post_move,
        PreDeleteItem: Self::pre_delete,
        PostDeleteItem: Self::post_delete,
        PreNewItem: Self::pre_name,
        PostNewItem: Self::post_new,
        UpdateProgress: Self::progress,
        ResetTimer: Self::ok,
        PauseTimer: Self::ok,
        ResumeTimer: Self::ok,
    };
}
