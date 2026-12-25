//! Native Windows `IFileOperation` backend (with `IFileOperationProgressSink` for Undo),
//! `ShellExecuteExW`, Properties dialog, drive enumeration, and WNet network shares.

use std::cell::Cell;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use explorer_core::{FileOpBackend, FileOpError, FileOpOutcome, Transfer, UndoRecord};
use windows::core::{implement, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, HWND, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    WNetAddConnection2W, WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW, CONNECT_INTERACTIVE,
    CONNECT_PROMPT, NETRESOURCEW, RESOURCETYPE_DISK, RESOURCEUSAGE_ALL, RESOURCE_CONNECTED,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Diagnostics::Debug::Beep;
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, ShellExecuteExW, COPYENGINE_E_USER_CANCELLED,
    COPYENGINE_S_PENDING, COPYENGINE_S_USER_IGNORED, FILEOPERATION_FLAGS,
    FOFX_PRESERVEFILEEXTENSIONS, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT, FOF_WANTNUKEWARNING,
    SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, SIGDN_FILESYSPATH,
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
    completed: HashSet<String>,
    skipped: bool,
    existing: HashSet<String>,
    copied: Vec<PathBuf>,
    moved: Vec<(PathBuf, PathBuf)>,
    renamed: Option<(PathBuf, PathBuf)>,
    recycled: Vec<(PathBuf, PathBuf)>,
}

impl SinkRecords {
    fn note_target(
        &mut self,
        item: Option<&IShellItem>,
        folder: Option<&IShellItem>,
        new_name: &PCWSTR,
    ) {
        let Some(folder) = shell_item_path(folder) else {
            return;
        };
        let name = if new_name.is_null() {
            None
        } else {
            unsafe { new_name.to_string() }
                .ok()
                .filter(|n| !n.is_empty())
        };
        let name = name
            .map(PathBuf::from)
            .or_else(|| shell_item_path(item).and_then(|path| path.file_name().map(PathBuf::from)));
        if let Some(target) = name.map(|name| folder.join(name)) {
            if fs::symlink_metadata(&target).is_ok() {
                self.existing.insert(path_key(&target));
            }
        }
    }

    fn note_result(&mut self, item: Option<&IShellItem>, result: HRESULT) -> Option<PathBuf> {
        if result == COPYENGINE_S_USER_IGNORED {
            self.skipped = true;
            return None;
        }
        // A conflict is first reported as pending, and its real result follows later.
        if result.is_err() || result == COPYENGINE_S_PENDING {
            return None;
        }
        let source = shell_item_path(item)?;
        self.completed.insert(path_key(&source));
        Some(source)
    }

    fn created(&self) -> Vec<PathBuf> {
        let fresh = |path: &Path| !self.existing.contains(&path_key(path));
        let targets: HashSet<String> = self
            .copied
            .iter()
            .filter(|path| fresh(path))
            .map(|path| path_key(path))
            .collect();
        self.copied
            .iter()
            .filter(|path| fresh(path) && !has_ancestor_in(path, &targets))
            .cloned()
            .collect()
    }

    fn relocated(&self) -> Vec<(PathBuf, PathBuf)> {
        let merged = |path: &Path| path.is_dir() && self.existing.contains(&path_key(path));
        let targets: HashSet<String> = self
            .moved
            .iter()
            .filter(|(_, to)| !merged(to))
            .map(|(_, to)| path_key(to))
            .collect();
        self.moved
            .iter()
            .filter(|(_, to)| !merged(to) && !has_ancestor_in(to, &targets))
            .cloned()
            .collect()
    }

    fn sent_to_bin(&self) -> Vec<(PathBuf, PathBuf)> {
        let originals: HashSet<String> = self
            .recycled
            .iter()
            .map(|(from, _)| path_key(from))
            .collect();
        self.recycled
            .iter()
            .filter(|(from, _)| !has_ancestor_in(from, &originals))
            .cloned()
            .collect()
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn has_ancestor_in(path: &Path, set: &HashSet<String>) -> bool {
    path.ancestors()
        .skip(1)
        .any(|ancestor| set.contains(&path_key(ancestor)))
}

const BEEP_INTERVAL: Duration = Duration::from_secs(1);
const BEEP_LENGTH_MS: u32 = 40;
const LOWEST_BEEP_HZ: u64 = 440;

#[implement(IFileOperationProgressSink)]
struct UndoProgressSink {
    records: Arc<Mutex<SinkRecords>>,
    cancel: Arc<AtomicBool>,
    next_beep: Cell<Option<Instant>>,
}

impl UndoProgressSink {
    fn check_cancelled(&self) -> windows::core::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(COPYENGINE_E_USER_CANCELLED.into());
        }
        Ok(())
    }

    /// Plays a short tone that rises from 440 to 1320 Hz as the work advances.
    fn beep_progress(&self, total: u32, done: u32) {
        let now = Instant::now();
        if self.next_beep.get().is_some_and(|due| now >= due) {
            self.next_beep.set(Some(now + BEEP_INTERVAL));
            let rise = 2 * LOWEST_BEEP_HZ * u64::from(done.min(total)) / u64::from(total.max(1));
            let _ = unsafe { Beep((LOWEST_BEEP_HZ + rise) as u32, BEEP_LENGTH_MS) };
        }
    }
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
        psiitem: Option<&IShellItem>,
        psidestinationfolder: Option<&IShellItem>,
        psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        if let Ok(mut guard) = self.records.lock() {
            guard.note_target(psiitem, psidestinationfolder, psznewname);
        }
        self.check_cancelled()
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
        if let Ok(mut guard) = self.records.lock() {
            let from = guard.note_result(psiitem, hrmove);
            if let (Some(from), Some(to)) = (from, shell_item_path(psinewlycreated)) {
                guard.moved.push((from, to));
            }
        }
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Option<&IShellItem>,
        psidestinationfolder: Option<&IShellItem>,
        psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        if let Ok(mut guard) = self.records.lock() {
            guard.note_target(psiitem, psidestinationfolder, psznewname);
        }
        self.check_cancelled()
    }
    fn PostCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        hrcopy: HRESULT,
        psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        if let Ok(mut guard) = self.records.lock() {
            let source = guard.note_result(psiitem, hrcopy);
            if let (Some(_), Some(created)) = (source, shell_item_path(psinewlycreated)) {
                guard.copied.push(created);
            }
        }
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        self.check_cancelled()
    }
    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        psiitem: Option<&IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        if let Ok(mut guard) = self.records.lock() {
            let original = guard.note_result(psiitem, hrdelete);
            if let (Some(original), Some(recycled)) = (original, shell_item_path(psinewlycreated)) {
                guard.recycled.push((original, recycled));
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
    fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> windows::core::Result<()> {
        self.beep_progress(iworktotal, iworksofar);
        self.check_cancelled()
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
/// conflict dialogs, Recycle Bin support, and `UndoStack` recording).
///
/// Progress is a tone instead of a window, because screen readers read that window all the time.
#[derive(Debug, Clone, Default)]
pub struct WindowsShellOpBackend {
    owner_hwnd: isize,
    silent: bool,
    cancel: Arc<AtomicBool>,
}

impl WindowsShellOpBackend {
    /// Creates a shell file operation backend parented to `owner`.
    #[must_use]
    pub fn new(owner: HWND) -> Self {
        Self {
            owner_hwnd: owner.0 as isize,
            silent: false,
            cancel: Arc::default(),
        }
    }

    /// Creates a backend that never shows confirmation or error windows and makes no sound.
    #[must_use]
    pub fn silent() -> Self {
        Self {
            owner_hwnd: 0,
            silent: true,
            cancel: Arc::default(),
        }
    }

    /// Returns the flag that stops the running operation once it is set.
    #[must_use]
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    fn owner(&self) -> HWND {
        HWND(self.owner_hwnd as *mut _)
    }

    fn create_file_op(
        &self,
        flags: FILEOPERATION_FLAGS,
        first_beep: Option<Instant>,
    ) -> FileOpOutcome<(ComStaGuard, IFileOperation, Arc<Mutex<SinkRecords>>, u32)> {
        let flags = if self.silent {
            flags | FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI
        } else {
            flags | FOF_SILENT
        };
        let com = ComStaGuard::init().map_err(win_to_op)?;
        // SAFETY: Instantiates standard Windows in-proc `CLSID_FileOperation`.
        let op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }
            .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        let records = Arc::new(Mutex::new(SinkRecords::default()));
        let sink: IFileOperationProgressSink = UndoProgressSink {
            records: Arc::clone(&records),
            cancel: Arc::clone(&self.cancel),
            next_beep: Cell::new(first_beep.filter(|_| !self.silent)),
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

    fn run(
        &self,
        flags: FILEOPERATION_FLAGS,
        first_beep: Instant,
        sources: &[PathBuf],
        queue: impl Fn(&IFileOperation, &IShellItem, usize) -> FileOpOutcome<()>,
    ) -> FileOpOutcome<Completed> {
        let (_com, op, records, cookie) = self.create_file_op(flags, Some(first_beep))?;
        for (index, source) in sources.iter().enumerate() {
            let item = create_shell_item(source)?;
            queue(&op, &item, index)?;
        }
        let performed = unsafe { op.PerformOperations() };
        let aborted = unsafe { op.GetAnyOperationsAborted() }.is_ok_and(|b| b.as_bool());
        let _ = unsafe { op.Unadvise(cookie) };
        drop(op);
        let records = records
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        let finished = sources
            .iter()
            .filter(|source| records.completed.contains(&path_key(source)))
            .count();
        let stopped_by_user = self.cancel.load(Ordering::Relaxed) && finished < sources.len();
        let cancelled = stopped_by_user
            || match &performed {
                Err(err) => {
                    err.code() == COPYENGINE_E_USER_CANCELLED
                        || err.code() == ERROR_CANCELLED.to_hresult()
                }
                Ok(()) => aborted,
            };
        let stopped = performed.is_err();
        // Items finished before an error must stay undoable, so they are reported as partly done.
        if !cancelled && records.completed.is_empty() {
            performed.map_err(shell_failure)?;
        }
        let count = if cancelled || stopped || records.skipped {
            finished
        } else {
            sources.len()
        };
        let untouched =
            records.copied.is_empty() && records.moved.is_empty() && records.recycled.is_empty();
        if cancelled && count == 0 && untouched {
            return Err(FileOpError::Cancelled);
        }
        Ok(Completed {
            records,
            count,
            cancelled,
        })
    }
}

struct Completed {
    records: SinkRecords,
    count: usize,
    cancelled: bool,
}

impl Completed {
    fn into_transfer(self, record: Option<UndoRecord>) -> Transfer {
        Transfer {
            record: record.filter(|record| !record.is_empty()),
            completed: self.count,
            cancelled: self.cancelled,
        }
    }
}

fn shell_failure(err: windows::core::Error) -> FileOpError {
    FileOpError::Io(std::io::Error::other(err.to_string()))
}

fn split_target(target: &Path) -> FileOpOutcome<(&Path, Vec<u16>)> {
    match (target.parent(), target.file_name()) {
        (Some(parent), Some(name)) => Ok((parent, os_to_wide(name))),
        _ => Err(FileOpError::InvalidInput(format!(
            "invalid target path: {}",
            target.display()
        ))),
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
    fn copy(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<Transfer> {
        let dest_key = path_key(dest_dir);
        let duplicates = sources
            .iter()
            .all(|source| source.parent().is_some_and(|p| path_key(p) == dest_key));
        let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR;
        if duplicates {
            flags |= FOF_RENAMEONCOLLISION | FOFX_PRESERVEFILEEXTENSIONS;
        }
        let _com = ComStaGuard::init().map_err(win_to_op)?;
        let dest = create_shell_item(dest_dir)?;
        let done = self.run(flags, Instant::now(), sources, |op, item, _| {
            unsafe { op.CopyItem(item, &dest, PCWSTR::null(), None) }.map_err(shell_failure)
        })?;
        let created = done.records.created();
        Ok(done.into_transfer(Some(UndoRecord::Created(created))))
    }

    fn move_items(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<Transfer> {
        let _com = ComStaGuard::init().map_err(win_to_op)?;
        let dest = create_shell_item(dest_dir)?;
        let done = self.run(
            FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR,
            Instant::now(),
            sources,
            |op, item, _| {
                unsafe { op.MoveItem(item, &dest, PCWSTR::null(), None) }.map_err(shell_failure)
            },
        )?;
        let items = done.records.relocated();
        Ok(done.into_transfer(Some(UndoRecord::Move { items })))
    }

    fn relocate(&self, items: &[(PathBuf, PathBuf)]) -> FileOpOutcome<Transfer> {
        let _com = ComStaGuard::init().map_err(win_to_op)?;
        let sources: Vec<PathBuf> = items.iter().map(|(from, _)| from.clone()).collect();
        let done = self.run(
            FOF_NOCONFIRMMKDIR,
            Instant::now(),
            &sources,
            |op, item, index| {
                let (parent, name) = split_target(&items[index].1)?;
                fs::create_dir_all(parent)?;
                let folder = create_shell_item(parent)?;
                unsafe { op.MoveItem(item, &folder, PCWSTR(name.as_ptr()), None) }
                    .map_err(shell_failure)
            },
        )?;
        let items = done.records.relocated();
        Ok(done.into_transfer(Some(UndoRecord::Move { items })))
    }

    fn rename(&self, source: &Path, new_name: &str) -> FileOpOutcome<UndoRecord> {
        if new_name.is_empty() || new_name.contains(['\\', '/']) {
            return Err(FileOpError::InvalidInput(
                "invalid filename for rename".to_string(),
            ));
        }
        let (_com, op, records, cookie) = self.create_file_op(FOF_ALLOWUNDO, None)?;
        let item = create_shell_item(source)?;
        let wide_name = to_wide(new_name);
        // SAFETY: Queues rename operation with NUL-terminated UTF-16 new name.
        unsafe { op.RenameItem(&item, PCWSTR(wide_name.as_ptr()), None) }
            .map_err(|e| FileOpError::Io(std::io::Error::other(e.to_string())))?;
        // SAFETY: Performs rename and unadvises progress sink.
        let perf = unsafe { op.PerformOperations() };
        let _ = unsafe { op.Unadvise(cookie) };
        let aborted = unsafe { op.GetAnyOperationsAborted() }.is_ok_and(|b| b.as_bool());
        drop(item);
        drop(op);
        perf.map_err(shell_failure)?;
        if aborted {
            return Err(FileOpError::Cancelled);
        }
        let pair = records.lock().ok().and_then(|r| r.renamed.clone());
        let (from, to) = pair.unwrap_or_else(|| {
            let to_fallback = source
                .parent()
                .map_or_else(|| PathBuf::from(new_name), |p| p.join(new_name));
            (source.to_path_buf(), to_fallback)
        });
        Ok(UndoRecord::Rename { from, to })
    }

    fn delete_to_recycle(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer> {
        let flags = FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING;
        let done = self.run(
            flags,
            Instant::now() + BEEP_INTERVAL,
            sources,
            |op, item, _| unsafe { op.DeleteItem(item, None) }.map_err(shell_failure),
        )?;
        let items = done.records.sent_to_bin();
        Ok(done.into_transfer(Some(UndoRecord::Recycled { items })))
    }

    fn delete_permanent(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer> {
        let done = self.run(
            FILEOPERATION_FLAGS(0),
            Instant::now() + BEEP_INTERVAL,
            sources,
            |op, item, _| unsafe { op.DeleteItem(item, None) }.map_err(shell_failure),
        )?;
        Ok(done.into_transfer(None))
    }

    fn create_dir(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::create_dir(path)?;
        Ok(UndoRecord::Created(vec![path.to_path_buf()]))
    }

    fn create_file(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)?;
        Ok(UndoRecord::Created(vec![path.to_path_buf()]))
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
    let folder_w = target
        .is_absolute()
        .then(|| target.parent())
        .flatten()
        .map(|folder| os_to_wide(folder.as_os_str()));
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
        lpDirectory: folder_w
            .as_ref()
            .map_or(PCWSTR::null(), |f| PCWSTR(f.as_ptr())),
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
