//! Streaming high-speed directory enumeration via Win32 `FindFirstFileExW`.
//!
//! Uses `FindExInfoBasic` (skipping costly 8.3 short-name queries) and
//! `FIND_FIRST_EX_LARGE_FETCH` (larger kernel directory buffer) with `\\?\`
//! extended-length paths so directories deeper than `MAX_PATH` (260 chars)
//! enumerate reliably.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::Sender;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_NO_MORE_FILES,
    HANDLE, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExInfoStandard, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, FIND_FIRST_EX_FLAGS, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};

use crate::model::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

/// Number of entries emitted in the very first batch for instant UI response.
pub const FIRST_BATCH_SIZE: usize = 512;
/// Number of entries emitted in subsequent streaming batches.
pub const SUBSEQUENT_BATCH_SIZE: usize = 8_192;
/// Entry cadence for cooperative generation cancellation checks.
const CANCEL_CHECK_INTERVAL: usize = 256;
const REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;

/// Lock-free monotonic generation counter shared between the UI and background workers
/// to cancel stale directory scans and recursive searches immediately on navigation.
#[derive(Debug, Clone)]
pub struct GenerationCounter(Arc<AtomicU64>);

impl Default for GenerationCounter {
    fn default() -> Self {
        Self::new()
    }
}

impl GenerationCounter {
    /// Creates a new counter starting at generation `0`.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(0)))
    }

    /// Atomically increments the generation and returns the newly active token.
    #[inline]
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    /// Returns the currently active generation token.
    #[must_use]
    #[inline]
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// Single entry emitted by background directory enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumEntry {
    /// UTF-8 basename (excluding `.` and `..`).
    pub name: String,
    /// Logical file size in bytes (`0` for directories).
    pub size: u64,
    /// Last-write timestamp in raw Windows `FILETIME` (100-ns ticks since 1601-01-01 UTC).
    pub modified_ft: u64,
    /// Creation timestamp in raw Windows `FILETIME`.
    pub created_ft: u64,
    /// Raw Win32 `FILE_ATTRIBUTE_*` bitmask.
    pub attributes: u32,
    /// Whether the entry redirects to another path (symlink, junction or mount point).
    pub is_link: bool,
}

/// Streaming event produced by [`spawn_directory_enum`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnumEvent {
    /// A batch of discovered entries belonging to scan `gen`.
    Batch { gen: u64, entries: Vec<EnumEntry> },
    /// Enumeration completed cleanly for scan `gen` with `total` emitted entries.
    Finished { gen: u64, total: usize },
    /// Enumeration encountered an OS error during scan `gen`.
    Error { gen: u64, message: String },
}

/// Control signal returned from per-entry callbacks passed to [`scan_directory_entries`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanControl {
    Continue,
    Stop,
}

/// RAII guard for Win32 directory search handles returned by `FindFirstFileExW`.
struct FindHandle(HANDLE);

impl FindHandle {
    #[inline]
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for FindHandle {
    fn drop(&mut self) {
        let handle = self.0;
        if !handle.is_invalid() && !handle.0.is_null() {
            // SAFETY: `handle` is an exclusively owned valid find handle returned by
            // `FindFirstFileExW`. Closing it once in `Drop` guarantees zero handle leaks
            // across early return, cancellation, or unwinding.
            let _ = unsafe { FindClose(handle) };
        }
    }
}

/// Converts `path` into a NUL-terminated UTF-16 Windows extended-length path (`\\?\...`).
///
/// - Existing verbatim (`\\?\...`) and device (`\\.\...`) paths are preserved without
///   double-prefixing.
/// - UNC paths (`\\server\share\...` or `//server/share/...`) become
///   `\\?\UNC\server\share\...`.
/// - Drive-absolute paths (`C:\...` or `C:/...`) become `\\?\C:\...` with `/` normalized
///   to `\` and `.` / `..` segments lexically resolved (since Win32 skips normalization
///   for `\\?\` paths).
/// - Relative or rooted drive-less paths are resolved against the current directory first.
#[must_use]
pub fn to_extended_path(path: &Path) -> Vec<u16> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    while wide.last() == Some(&0) {
        wide.pop();
    }
    if wide.is_empty() {
        return vec![0];
    }

    if let Some(normalized) = try_normalize_extended_wide(&wide) {
        return normalized;
    }

    // Relative, rooted-without-drive (`\foo`), or drive-relative (`C:foo`) path:
    // resolve to an absolute path before applying `\\?\`.
    let resolved = std::path::absolute(path)
        .ok()
        .or_else(|| std::env::current_dir().ok().map(|cwd| cwd.join(path)));

    if let Some(abs_path) = resolved {
        let mut abs_wide: Vec<u16> = abs_path.as_os_str().encode_wide().collect();
        while abs_wide.last() == Some(&0) {
            abs_wide.pop();
        }
        if let Some(normalized) = try_normalize_extended_wide(&abs_wide) {
            return normalized;
        }
    }

    // Fallback: normalize `/` -> `\` and NUL-terminate.
    for ch in &mut wide {
        if *ch == u16::from(b'/') {
            *ch = u16::from(b'\\');
        }
    }
    wide.push(0);
    wide
}

#[inline]
fn is_slash(c: u16) -> bool {
    c == u16::from(b'\\') || c == u16::from(b'/')
}

#[inline]
fn is_ascii_alpha(c: u16) -> bool {
    (u16::from(b'A')..=u16::from(b'Z')).contains(&c)
        || (u16::from(b'a')..=u16::from(b'z')).contains(&c)
}

/// Attempts to convert an already-verbatim, UNC, or drive-absolute UTF-16 slice into a
/// NUL-terminated extended path without invoking any `MAX_PATH`-limited OS APIs.
fn try_normalize_extended_wide(wide: &[u16]) -> Option<Vec<u16>> {
    const BS: u16 = b'\\' as u16;
    const Q: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    const COLON: u16 = b':' as u16;

    // 1. Already verbatim (`\\?\...`) or device namespace (`\\.\...`): keep as-is.
    if wide.len() >= 4
        && wide[0] == BS
        && wide[1] == BS
        && (wide[2] == Q || wide[2] == DOT)
        && wide[3] == BS
    {
        let mut out = Vec::with_capacity(wide.len() + 1);
        out.extend_from_slice(wide);
        out.push(0);
        return Some(out);
    }

    // 2. UNC path (`\\server\share...` or `//server/share...`).
    if wide.len() >= 3 && is_slash(wide[0]) && is_slash(wide[1]) && !is_slash(wide[2]) {
        let mut raw_segs = wide[2..].split(|&c| is_slash(c)).filter(|s| !s.is_empty());
        let server = raw_segs.next()?;
        let share = raw_segs.next();

        let mut tail: Vec<&[u16]> = Vec::new();
        for seg in raw_segs {
            if seg == [DOT] {
                continue;
            }
            if seg == [DOT, DOT] {
                let _ = tail.pop();
            } else {
                tail.push(seg);
            }
        }

        // Prefix: `\\?\UNC\` (8 UTF-16 units).
        let prefix: [u16; 8] = [
            BS,
            BS,
            Q,
            BS,
            u16::from(b'U'),
            u16::from(b'N'),
            u16::from(b'C'),
            BS,
        ];
        let mut out = Vec::with_capacity(wide.len() + 9);
        out.extend_from_slice(&prefix);
        out.extend_from_slice(server);
        if let Some(sh) = share {
            out.push(BS);
            out.extend_from_slice(sh);
        }
        for seg in tail {
            out.push(BS);
            out.extend_from_slice(seg);
        }
        out.push(0);
        return Some(out);
    }

    // 3. Bare drive letter (`D:` or `d:`) -> treat as drive root `\\?\D:\`.
    if wide.len() == 2 && is_ascii_alpha(wide[0]) && wide[1] == COLON {
        let drive_upper = if wide[0] >= u16::from(b'a') && wide[0] <= u16::from(b'z') {
            wide[0] - 32
        } else {
            wide[0]
        };
        return Some(vec![BS, BS, Q, BS, drive_upper, COLON, BS, 0]);
    }

    // 4. Drive-absolute path (`C:\...` or `C:/...`).
    if wide.len() >= 3 && is_ascii_alpha(wide[0]) && wide[1] == COLON && is_slash(wide[2]) {
        let mut segs: Vec<&[u16]> = Vec::new();
        for seg in wide[3..].split(|&c| is_slash(c)).filter(|s| !s.is_empty()) {
            if seg == [DOT] {
                continue;
            }
            if seg == [DOT, DOT] {
                let _ = segs.pop();
            } else {
                segs.push(seg);
            }
        }

        // Prefix: `\\?\X:\` (7 UTF-16 units).
        let mut out = Vec::with_capacity(wide.len() + 6);
        out.extend_from_slice(&[BS, BS, Q, BS, wide[0], COLON, BS]);
        for (i, seg) in segs.iter().enumerate() {
            if i > 0 {
                out.push(BS);
            }
            out.extend_from_slice(seg);
        }
        out.push(0);
        return Some(out);
    }

    None
}

/// Builds a NUL-terminated `\\?\...\*` search pattern for `FindFirstFileExW`.
fn build_search_pattern(dir: &Path) -> Vec<u16> {
    let mut wide = to_extended_path(dir);
    if wide.last() == Some(&0) {
        wide.pop();
    }
    if wide.last() != Some(&u16::from(b'\\')) {
        wide.push(u16::from(b'\\'));
    }
    wide.push(u16::from(b'*'));
    wide.push(0);
    wide
}

#[inline]
fn is_dot_entry(name: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    (name.len() == 1 && name[0] == DOT) || (name.len() == 2 && name[0] == DOT && name[1] == DOT)
}

#[inline]
fn utf16_to_string(wide: &[u16]) -> String {
    if wide.iter().all(|&c| c < 0x80) {
        let mut bytes = Vec::with_capacity(wide.len());
        for &c in wide {
            bytes.push(c as u8);
        }
        // SAFETY: Every element in `wide` was checked `< 0x80`, so `bytes` contains
        // strictly valid ASCII (a subset of valid UTF-8).
        unsafe { String::from_utf8_unchecked(bytes) }
    } else {
        String::from_utf16_lossy(wide)
    }
}

#[inline]
fn win32_error_to_io(err: &windows::core::Error) -> io::Error {
    match WIN32_ERROR::from_error(err) {
        Some(code) => io::Error::from_raw_os_error(code.0 as i32),
        None => io::Error::other(err.to_string()),
    }
}

#[inline]
fn entry_from_find_data(data: &WIN32_FIND_DATAW) -> Option<EnumEntry> {
    let len = data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(data.cFileName.len());
    let wide_name = &data.cFileName[..len];
    if wide_name.is_empty() || is_dot_entry(wide_name) {
        return None;
    }

    let attributes = data.dwFileAttributes;
    let size = if (attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        0
    } else {
        (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow)
    };
    let modified_ft = (u64::from(data.ftLastWriteTime.dwHighDateTime) << 32)
        | u64::from(data.ftLastWriteTime.dwLowDateTime);
    let created_ft = (u64::from(data.ftCreationTime.dwHighDateTime) << 32)
        | u64::from(data.ftCreationTime.dwLowDateTime);

    Some(EnumEntry {
        name: utf16_to_string(wide_name),
        size,
        modified_ft,
        created_ft,
        attributes,
        is_link: (attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            && (data.dwReserved0 & REPARSE_TAG_NAME_SURROGATE) != 0,
    })
}

/// Enumerates immediate entries of `dir` using `FindFirstFileExW` (`FindExInfoBasic` +
/// `FIND_FIRST_EX_LARGE_FETCH`) with `\\?\` extended-length path handling.
///
/// `.` and `..` pseudo-entries are excluded automatically. Stops early without error when
/// `on_entry` returns [`ScanControl::Stop`].
pub(crate) fn scan_directory_entries<F>(dir: &Path, mut on_entry: F) -> io::Result<()>
where
    F: FnMut(EnumEntry) -> ScanControl,
{
    if dir.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty directory path",
        ));
    }
    let pattern = build_search_pattern(dir);
    let mut find_data = WIN32_FIND_DATAW::default();

    // SAFETY: `pattern` is a valid NUL-terminated UTF-16 string and `find_data` is a valid,
    // aligned `WIN32_FIND_DATAW` buffer. `FindExSearchNameMatch` with `lpSearchFilter = None`
    // requires no auxiliary filter buffer.
    let first_res = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            (&mut find_data as *mut WIN32_FIND_DATAW).cast::<c_void>(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };

    let handle = match first_res {
        Ok(raw) => FindHandle(raw),
        Err(err) => match WIN32_ERROR::from_error(&err) {
            Some(ERROR_FILE_NOT_FOUND | ERROR_NO_MORE_FILES) => return Ok(()),
            Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED) => {
                // Fallback for legacy/virtual filesystems that reject `FindExInfoBasic`
                // or `FIND_FIRST_EX_LARGE_FETCH`.
                // SAFETY: Same invariants as the primary `FindFirstFileExW` call above.
                let fallback = unsafe {
                    FindFirstFileExW(
                        PCWSTR(pattern.as_ptr()),
                        FindExInfoStandard,
                        (&mut find_data as *mut WIN32_FIND_DATAW).cast::<c_void>(),
                        FindExSearchNameMatch,
                        None,
                        FIND_FIRST_EX_FLAGS(0),
                    )
                };
                match fallback {
                    Ok(raw) => FindHandle(raw),
                    Err(e2)
                        if matches!(
                            WIN32_ERROR::from_error(&e2),
                            Some(ERROR_FILE_NOT_FOUND | ERROR_NO_MORE_FILES)
                        ) =>
                    {
                        return Ok(());
                    }
                    Err(e2) => return Err(win32_error_to_io(&e2)),
                }
            }
            _ => return Err(win32_error_to_io(&err)),
        },
    };

    loop {
        if let Some(entry) = entry_from_find_data(&find_data) {
            if on_entry(entry) == ScanControl::Stop {
                return Ok(());
            }
        }

        // SAFETY: `handle.raw()` is a live search handle owned by `handle` and
        // `find_data` is a valid aligned `WIN32_FIND_DATAW` output struct.
        let next_res = unsafe { FindNextFileW(handle.raw(), &mut find_data) };
        match next_res {
            Ok(()) => {}
            Err(err) if WIN32_ERROR::from_error(&err) == Some(ERROR_NO_MORE_FILES) => break,
            Err(err) => return Err(win32_error_to_io(&err)),
        }
    }

    Ok(())
}

/// Spawns a background streaming directory scan of `dir` for generation `gen`.
///
/// Streams an initial batch of up to 512 entries for immediate first-paint responsiveness,
/// followed by batches of 8,192 entries, and finally [`EnumEvent::Finished`]. Checks
/// `counter.current() != gen` every 256 entries (and before each send) so stale scans
/// terminate promptly without emitting further events.
pub fn spawn_directory_enum(
    dir: PathBuf,
    gen: u64,
    counter: GenerationCounter,
    tx: Sender<EnumEvent>,
    on_notify: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let notify = |cb: &Option<Arc<dyn Fn() + Send + Sync>>| {
        if let Some(f) = cb {
            f();
        }
    };

    let worker_counter = counter.clone();
    let worker_tx = tx.clone();
    let worker_notify = on_notify.clone();

    let spawn_res = thread::Builder::new()
        .name("rexplorer-enum".to_string())
        .spawn(move || {
            if worker_counter.current() != gen {
                return;
            }

            let mut batch_limit = FIRST_BATCH_SIZE;
            let mut batch = Vec::with_capacity(FIRST_BATCH_SIZE);
            let mut total = 0usize;
            let mut since_check = 0usize;
            let mut cancelled = false;
            let mut disconnected = false;

            let scan_res = scan_directory_entries(&dir, |entry| {
                since_check += 1;
                if since_check >= CANCEL_CHECK_INTERVAL {
                    since_check = 0;
                    if worker_counter.current() != gen {
                        cancelled = true;
                        return ScanControl::Stop;
                    }
                }

                batch.push(entry);
                total += 1;

                if batch.len() >= batch_limit {
                    if worker_counter.current() != gen {
                        cancelled = true;
                        return ScanControl::Stop;
                    }
                    let next_cap = SUBSEQUENT_BATCH_SIZE;
                    let ready = std::mem::replace(&mut batch, Vec::with_capacity(next_cap));
                    batch_limit = SUBSEQUENT_BATCH_SIZE;

                    if worker_tx
                        .send(EnumEvent::Batch {
                            gen,
                            entries: ready,
                        })
                        .is_err()
                    {
                        disconnected = true;
                        return ScanControl::Stop;
                    }
                    notify(&worker_notify);
                }

                ScanControl::Continue
            });

            if cancelled || disconnected || worker_counter.current() != gen {
                return;
            }

            match scan_res {
                Ok(()) => {
                    if !batch.is_empty() {
                        if worker_tx
                            .send(EnumEvent::Batch {
                                gen,
                                entries: batch,
                            })
                            .is_err()
                        {
                            return;
                        }
                        notify(&worker_notify);
                    }
                    if worker_counter.current() != gen {
                        return;
                    }
                    if worker_tx.send(EnumEvent::Finished { gen, total }).is_ok() {
                        notify(&worker_notify);
                    }
                }
                Err(err) => {
                    if worker_counter.current() != gen {
                        return;
                    }
                    if worker_tx
                        .send(EnumEvent::Error {
                            gen,
                            message: err.to_string(),
                        })
                        .is_ok()
                    {
                        notify(&worker_notify);
                    }
                }
            }
        });

    if let Err(err) = spawn_res {
        if counter.current() == gen {
            let _ = tx.send(EnumEvent::Error {
                gen,
                message: format!("failed to spawn directory enumerator thread: {err}"),
            });
            notify(&on_notify);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    fn wide_to_string(w: &[u16]) -> String {
        assert_eq!(
            w.last(),
            Some(&0),
            "to_extended_path must be NUL-terminated"
        );
        OsString::from_wide(&w[..w.len() - 1])
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn test_generation_counter_monotonic() {
        let counter = GenerationCounter::new();
        assert_eq!(counter.current(), 0);
        let c2 = counter.clone();
        assert_eq!(counter.next(), 1);
        assert_eq!(c2.current(), 1);
        assert_eq!(c2.next(), 2);
        assert_eq!(counter.current(), 2);
    }

    #[test]
    fn test_to_extended_path_variants() {
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new(r"C:\"))),
            r"\\?\C:\"
        );
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new(r"C:\a\b\..\c\.\d\"))),
            r"\\?\C:\a\c\d"
        );
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new("D:/work//sub/file.rs"))),
            r"\\?\D:\work\sub\file.rs"
        );
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new(r"\\?\C:\raw\path"))),
            r"\\?\C:\raw\path"
        );
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new(r"\\.\pipe\rexplorer"))),
            r"\\.\pipe\rexplorer"
        );
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new(r"\\filesrv\share\a\..\b"))),
            r"\\?\UNC\filesrv\share\b"
        );
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new("//filesrv/share/dir/"))),
            r"\\?\UNC\filesrv\share\dir"
        );
        assert_eq!(
            wide_to_string(&to_extended_path(Path::new(r"\\?\UNC\filesrv\share"))),
            r"\\?\UNC\filesrv\share"
        );
        assert_eq!(wide_to_string(&to_extended_path(Path::new(""))), "");
    }
}
