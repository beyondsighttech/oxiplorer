//! Native Windows `IFileOperation` backend (with `IFileOperationProgressSink` for Undo),
//! `ShellExecuteExW`, Properties dialog, drive enumeration, and WNet network shares.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use explorer_core::{FileOpBackend, FileOpError, FileOpOutcome, UndoRecord};
use windows::core::{implement, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    WNetAddConnection2W, WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW, CONNECT_INTERACTIVE,
    CONNECT_PROMPT, NETRESOURCEW, RESOURCETYPE_DISK, RESOURCEUSAGE_ALL, RESOURCE_CONNECTED,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, ShellExecuteExW, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO,
    FOF_NOCONFIRMMKDIR, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::window::{from_wide, os_to_wide, to_wide, ComStaGuard};
use crate::{Win32Error, Win32Result};

/// Information about a mounted Windows drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    /// Root path (e.g. `C:\`).
    pub root: PathBuf,
    /// Volume label (may be empty).
    pub label: String,
    /// Filesystem name (e.g. `"NTFS"`).
    pub fs_name: String,
    /// Total capacity in bytes.
    pub total_bytes: u64,
    /// Free bytes available to the current user.
    pub free_bytes: u64,
    /// Win32 `DRIVE_*` constant returned by `GetDriveTypeW`.
    pub drive_type: u32,
}

#[derive(Default)]
struct SinkRecords {
    copied: Vec<PathBuf>,
    moved: Vec<(PathBuf, PathBuf)>,
    renamed: Option<(PathBuf, PathBuf)>,
    recycled: Vec<UndoRecord>,
}

#[implement(IFileOperationProgressSink)]
struct UndoProgressSink {
    records: Arc<Mutex<SinkRecords>>,
}

fn shell_item_path(item: Option<&IShellItem>) -> Option<PathBuf> {
    let si = item?;
    // SAFETY: `GetDisplayName` allocates a CoTaskMem UTF-16 string freed immediately below.
    let pwstr = unsafe { si.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    // SAFETY: `pwstr` is valid NUL-terminated UTF-16 returned by `IShellItem`.
    let text = unsafe { pwstr.to_string() }.ok();
    // SAFETY: Frees CoTaskMem string allocated by `GetDisplayName`.
    unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
    text.map(PathBuf::from)
}

impl IFileOperationProgressSink_Impl for UndoProgressSink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hrresult: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _dwflags: u32,
        psiitem: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        hrrename: HRESULT,
        psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        if hrrename.is_ok() {
            if let (Some(from), Some(to)) =
                (shell_item_path(psiitem), shell_item_path(psinewlycreated))
            {
                if let Ok(mut guard) = self.records.lock() {
                    guard.renamed = Some((from, to));
                }
            }
        }
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        hrmove: HRESULT,
        psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        if hrmove.is_ok() {
            if let (Some(from), Some(to)) =
                (shell_item_path(psiitem), shell_item_path(psinewlycreated))
            {
                if let Ok(mut guard) = self.records.lock() {
                    guard.moved.push((from, to));
                }
            }
        }
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        hrcopy: HRESULT,
        psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        if hrcopy.is_ok() {
            if let Some(created) = shell_item_path(psinewlycreated) {
                if let Ok(mut guard) = self.records.lock() {
                    guard.copied.push(created);
                }
            }
        }
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        psiitem: Option<&IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        if hrdelete.is_ok() {
            if let (Some(original), Some(recycle_path)) =
                (shell_item_path(psiitem), shell_item_path(psinewlycreated))
            {
                if let Ok(mut guard) = self.records.lock() {
                    guard.recycled.push(UndoRecord::Recycled {
                        original,
                        recycle_path,
                    });
                }
            }
        }
        Ok(())
    }
    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        _hrnew: HRESULT,
        _psinewitem: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Native Windows Shell [`FileOpBackend`] backed by COM `IFileOperation` (with UAC, native
/// conflict/progress dialogs, Recycle Bin support, and `UndoStack` recording).
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsShellOpBackend {
    owner_hwnd: isize,
}

impl WindowsShellOpBackend {
    /// Creates a shell file operation backend parented to `owner`.
    #[must_use]
    pub fn new(owner: HWND) -> Self {
        Self {
            owner_hwnd: owner.0 as isize,
        }
    }

    fn owner(&self) -> HWND {
        HWND(self.owner_hwnd as *mut _)
    }

    fn create_file_op(
        &self,
        flags: windows::Win32::UI::Shell::FILEOPERATION_FLAGS,
    ) -> FileOpOutcome<(ComStaGuard, IFileOperation, Arc<Mutex<SinkRecords>>, u32)> {
        let com = ComStaGuard::init().map_err(win_to_op)?;
        // SAFETY: Instantiates standard Windows in-proc `CLSID_FileOperation`.
        let op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }
            .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        let records = Arc::new(Mutex::new(SinkRecords::default()));
        let sink: IFileOperationProgressSink = UndoProgressSink {
            records: Arc::clone(&records),
        }
        .into();
        // SAFETY: Configures owner window, operation flags, and progress sink on `op`.
        unsafe {
            if !self.owner().0.is_null() {
                let _ = op.SetOwnerWindow(self.owner());
            }
            op.SetOperationFlags(flags)
                .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
            let cookie = op
                .Advise(&sink)
                .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
            Ok((com, op, records, cookie))
        }
    }
}

fn win_to_op(e: Win32Error) -> FileOpError {
    FileOpError::Io(std::io::Error::other(e.to_string()))
}

fn create_shell_item(path: &Path) -> FileOpOutcome<IShellItem> {
    let wide = os_to_wide(path.as_os_str());
    // SAFETY: Parses `path` into an `IShellItem`.
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
        .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))
}

impl FileOpBackend for WindowsShellOpBackend {
    fn copy(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<UndoRecord> {
        let (_com, op, records, cookie) =
            self.create_file_op(FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR)?;
        let dest_item = create_shell_item(dest_dir)?;
        for src in sources {
            let item = create_shell_item(src)?;
            // SAFETY: Queues single copy item on `IFileOperation`.
            unsafe { op.CopyItem(&item, &dest_item, PCWSTR::null(), None) }
                .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        }
        // SAFETY: Executes queued operations and unregisters progress sink.
        let perf = unsafe { op.PerformOperations() };
        let _ = unsafe { op.Unadvise(cookie) };
        drop(dest_item);
        drop(op);
        perf.map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        let created = records.lock().map(|r| r.copied.clone()).unwrap_or_default();
        Ok(UndoRecord::CopyCreated(created))
    }

    fn move_items(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<UndoRecord> {
        let (_com, op, records, cookie) =
            self.create_file_op(FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR)?;
        let dest_item = create_shell_item(dest_dir)?;
        for src in sources {
            let item = create_shell_item(src)?;
            // SAFETY: Queues single move item on `IFileOperation`.
            unsafe { op.MoveItem(&item, &dest_item, PCWSTR::null(), None) }
                .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        }
        // SAFETY: Executes queued operations and unregisters progress sink.
        let perf = unsafe { op.PerformOperations() };
        let _ = unsafe { op.Unadvise(cookie) };
        drop(dest_item);
        drop(op);
        perf.map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        let items = records.lock().map(|r| r.moved.clone()).unwrap_or_default();
        Ok(UndoRecord::Move { items })
    }

    fn rename(&self, source: &Path, new_name: &str) -> FileOpOutcome<UndoRecord> {
        if new_name.is_empty() || new_name.contains(['\\', '/']) {
            return Err(FileOpError::InvalidInput(
                "invalid filename for rename".to_string(),
            ));
        }
        let (_com, op, records, cookie) = self.create_file_op(FOF_ALLOWUNDO)?;
        let item = create_shell_item(source)?;
        let wide_name = to_wide(new_name);
        // SAFETY: Queues rename operation with NUL-terminated UTF-16 new name.
        unsafe { op.RenameItem(&item, PCWSTR(wide_name.as_ptr()), None) }
            .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        // SAFETY: Performs rename and unadvises progress sink.
        let perf = unsafe { op.PerformOperations() };
        let _ = unsafe { op.Unadvise(cookie) };
        drop(item);
        drop(op);
        perf.map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        let pair = records.lock().ok().and_then(|r| r.renamed.clone());
        let (from, to) = pair.unwrap_or_else(|| {
            let to_fallback = source
                .parent()
                .map_or_else(|| PathBuf::from(new_name), |p| p.join(new_name));
            (source.to_path_buf(), to_fallback)
        });
        Ok(UndoRecord::Rename { from, to })
    }

    fn delete_to_recycle(&self, sources: &[PathBuf]) -> FileOpOutcome<Vec<UndoRecord>> {
        let (_com, op, records, cookie) =
            self.create_file_op(FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE)?;
        for src in sources {
            let item = create_shell_item(src)?;
            // SAFETY: Queues recycle deletion item on `IFileOperation`.
            unsafe { op.DeleteItem(&item, None) }
                .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        }
        // SAFETY: Performs deletion and unadvises progress sink.
        let perf = unsafe { op.PerformOperations() };
        let _ = unsafe { op.Unadvise(cookie) };
        drop(op);
        perf.map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        let recycled = records
            .lock()
            .map(|r| r.recycled.clone())
            .unwrap_or_default();
        Ok(recycled)
    }

    fn delete_permanent(&self, sources: &[PathBuf]) -> FileOpOutcome<()> {
        let (_com, op, _records, cookie) =
            self.create_file_op(windows::Win32::UI::Shell::FILEOPERATION_FLAGS(0))?;
        for src in sources {
            let item = create_shell_item(src)?;
            // SAFETY: Queues permanent deletion item on `IFileOperation`.
            unsafe { op.DeleteItem(&item, None) }
                .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        }
        // SAFETY: Performs permanent deletion and unadvises progress sink.
        let perf = unsafe { op.PerformOperations() };
        let _ = unsafe { op.Unadvise(cookie) };
        drop(op);
        perf.map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))
    }

    fn create_dir(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::create_dir(path)?;
        Ok(UndoRecord::CreateDir(path.to_path_buf()))
    }

    fn create_file(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)?;
        Ok(UndoRecord::CreateFile(path.to_path_buf()))
    }

    fn restore_recycled(&self, recycle_path: &Path, original: &Path) -> FileOpOutcome<()> {
        let dest_dir = original
            .parent()
            .ok_or_else(|| FileOpError::InvalidInput("original path has no parent".to_string()))?;
        let new_name = original
            .file_name()
            .ok_or_else(|| FileOpError::InvalidInput("original path has no name".to_string()))?;
        let (_com, op, _records, cookie) = self.create_file_op(FOF_NOCONFIRMMKDIR)?;
        let src_item = create_shell_item(recycle_path)?;
        let dst_item = create_shell_item(dest_dir)?;
        let wide_name = os_to_wide(new_name);
        // SAFETY: Restores recycled item back to `dest_dir` under `new_name`.
        unsafe { op.MoveItem(&src_item, &dst_item, PCWSTR(wide_name.as_ptr()), None) }
            .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        let perf = unsafe { op.PerformOperations() };
        let _ = unsafe { op.Unadvise(cookie) };
        drop(dst_item);
        drop(src_item);
        drop(op);
        perf.map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))
    }
}

/// Opens the native Windows Properties dialog (`Alt+Enter`) for `path`.
pub fn show_properties_dialog(owner: HWND, path: &Path) -> Win32Result<()> {
    let verb = to_wide("properties");
    let file = os_to_wide(path.as_os_str());
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd: owner,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..SHELLEXECUTEINFOW::default()
    };
    // SAFETY: `sei` and UTF-16 buffers stay alive for synchronous `ShellExecuteExW`.
    unsafe { ShellExecuteExW(&mut sei) }?;
    Ok(())
}

/// Launches `target` via Windows `ShellExecuteExW` with optional `verb` and `args`.
pub fn shell_execute(
    owner: HWND,
    target: &Path,
    verb: Option<&str>,
    args: Option<&str>,
) -> Win32Result<()> {
    let verb_w = verb.map(to_wide);
    let file_w = os_to_wide(target.as_os_str());
    let args_w = args.map(to_wide);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        hwnd: owner,
        lpVerb: verb_w
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: args_w
            .as_ref()
            .map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..SHELLEXECUTEINFOW::default()
    };
    // SAFETY: `sei` and all UTF-16 strings remain valid for `ShellExecuteExW`.
    unsafe { ShellExecuteExW(&mut sei) }?;
    Ok(())
}

/// Enumerates all logical drives (`A:\`..`Z:\`) with volume labels, filesystems, and free space.
#[must_use]
pub fn enumerate_drives() -> Vec<DriveInfo> {
    // SAFETY: Read-only bitmask query.
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_str = format!(r"{letter}:\");
        let root_w = to_wide(&root_str);

        // SAFETY: `root_w` is NUL-terminated UTF-16.
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };

        let mut vol_name = [0u16; 261];
        let mut fs_name = [0u16; 261];
        // SAFETY: Queries volume label and filesystem into stack UTF-16 buffers.
        let _ = unsafe {
            GetVolumeInformationW(
                PCWSTR(root_w.as_ptr()),
                Some(&mut vol_name),
                None,
                None,
                None,
                Some(&mut fs_name),
            )
        };

        let mut free_avail = 0u64;
        let mut total_bytes = 0u64;
        let mut total_free = 0u64;
        // SAFETY: Queries free/total bytes for mounted volume.
        let _ = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(root_w.as_ptr()),
                Some(&mut free_avail),
                Some(&mut total_bytes),
                Some(&mut total_free),
            )
        };

        drives.push(DriveInfo {
            root: PathBuf::from(root_str),
            label: from_wide(&vol_name),
            fs_name: from_wide(&fs_name),
            total_bytes,
            free_bytes: free_avail,
            drive_type,
        });
    }
    drives
}

/// Enumerates currently connected mapped network drives as `(local_name, remote_unc)` pairs.
#[must_use]
pub fn enumerate_mapped_network_drives() -> Vec<(String, String)> {
    let mut handle = HANDLE::default();
    // SAFETY: Opens WNet connected disk resource enumerator, closed below.
    let open_res = unsafe {
        WNetOpenEnumW(
            RESOURCE_CONNECTED,
            RESOURCETYPE_DISK,
            RESOURCEUSAGE_ALL,
            None,
            &mut handle,
        )
    };
    if open_res != NO_ERROR {
        return Vec::new();
    }

    let mut results = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let mut count = u32::MAX;
        let mut buf_size = buf.len() as u32;
        // SAFETY: `buf` is a live writable buffer large enough for `NETRESOURCEW` records.
        let res = unsafe {
            WNetEnumResourceW(handle, &mut count, buf.as_mut_ptr().cast(), &mut buf_size)
        };
        if res != NO_ERROR || count == 0 {
            break;
        }
        let entries = buf.as_ptr().cast::<NETRESOURCEW>();
        for i in 0..count as usize {
            // SAFETY: WNet populated `count` valid `NETRESOURCEW` entries at the start of `buf`.
            let entry = unsafe { &*entries.add(i) };
            let local = if entry.lpLocalName.is_null() {
                String::new()
            } else {
                // SAFETY: NUL-terminated UTF-16 string inside `buf`.
                unsafe { entry.lpLocalName.to_string() }.unwrap_or_default()
            };
            let remote = if entry.lpRemoteName.is_null() {
                String::new()
            } else {
                // SAFETY: NUL-terminated UTF-16 string inside `buf`.
                unsafe { entry.lpRemoteName.to_string() }.unwrap_or_default()
            };
            if !remote.is_empty() {
                results.push((local, remote));
            }
        }
    }

    // SAFETY: Closes handle opened by `WNetOpenEnumW`.
    let _ = unsafe { WNetCloseEnum(handle) };
    results
}

/// Connects interactively to a UNC network share (`\\server\share`), prompting Windows credentials if needed.
pub fn connect_network_share_interactive(_owner: HWND, unc: &str) -> Win32Result<()> {
    let mut remote = to_wide(unc);
    let nr = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpRemoteName: PWSTR(remote.as_mut_ptr()),
        ..NETRESOURCEW::default()
    };
    // SAFETY: `nr` and `remote` stay alive for synchronous `WNetAddConnection2W`.
    let status = unsafe {
        WNetAddConnection2W(
            &nr,
            PCWSTR::null(),
            PCWSTR::null(),
            CONNECT_INTERACTIVE | CONNECT_PROMPT,
        )
    };
    if status == NO_ERROR {
        Ok(())
    } else {
        Err(Win32Error::Windows(windows::core::Error::from(
            status.to_hresult(),
        )))
    }
}
