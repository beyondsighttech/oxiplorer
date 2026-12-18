//! Asynchronous live directory watcher backed by Win32 overlapped `ReadDirectoryChangesW`.
//!
//! Uses a dedicated background thread blocked on `WaitForMultipleObjects` over an overlapped
//! I/O completion event and a manual-reset stop event. Debounces bursts of filesystem changes
//! and emits [`WatchEvent::RescanRequired`] whenever the kernel change buffer overflows.

use std::collections::HashSet;
use std::ffi::{c_void, OsString};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Sender};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_NOTIFY_ENUM_DIR, ERROR_OPERATION_ABORTED, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::fs_enum::to_extended_path;
use crate::{CoreError, CoreResult};

/// Default burst-coalescing debounce window in milliseconds.
pub const DEFAULT_DEBOUNCE_MS: u64 = 150;

/// 64 KiB DWORD-aligned notification buffer (`16_384 * 4 = 65_536` bytes).
const WATCH_BUFFER_DWORDS: usize = 16_384;

/// Live filesystem change event delivered by [`DirectoryWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// One or more paths within the watched directory were created, renamed, modified,
    /// or deleted during the debounce window.
    Changed(Vec<PathBuf>),
    /// The kernel notification buffer overflowed (`ERROR_NOTIFY_ENUM_DIR` or zero-byte
    /// completion) or the watched handle became invalid; the caller should rescan.
    RescanRequired,
}

/// RAII wrapper for an owned Win32 kernel `HANDLE` (`CreateFileW`, `CreateEventW`).
struct OwnedHandle(HANDLE);

// SAFETY: Win32 kernel object handles (directory handles and manual-reset events) are
// process-wide thread-safe handles. Ownership transfer or shared signaling via `Arc` is
// safe as long as `CloseHandle` only runs once all users have ceased accessing the handle.
unsafe impl Send for OwnedHandle {}
// SAFETY: Signaling (`SetEvent`) and waiting (`WaitForMultipleObjects`) on an event handle
// from different threads is explicitly documented as thread-safe by Win32.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    #[inline]
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let handle = self.0;
        if !handle.is_invalid() && !handle.0.is_null() {
            // SAFETY: `handle` is a valid owned Win32 kernel handle and no other owner
            // remains when `Drop` executes, so closing it once cannot double-close.
            let _ = unsafe { CloseHandle(handle) };
        }
    }
}

/// RAII owner for an overlapped `ReadDirectoryChangesW` request and its pinned heap buffers.
///
/// Guarantees that if an overlapped I/O request is in flight when this struct drops (on
/// normal stop, error, or panic unwind), `CancelIoEx` and blocking `GetOverlappedResult`
/// complete *before* `overlapped`, `buffer`, `io_event`, or `dir_handle` are freed.
struct PendingDirectoryIo {
    dir_handle: OwnedHandle,
    io_event: OwnedHandle,
    /// Raw heap allocation owned via `Box::into_raw` so Rust never forms `&OVERLAPPED` or
    /// `Box` `noalias` assertions while the Windows kernel mutates it asynchronously.
    overlapped: std::ptr::NonNull<OVERLAPPED>,
    /// Raw heap allocation owned via `Box::into_raw` for the same kernel aliasing reason.
    buffer: std::ptr::NonNull<[u32; WATCH_BUFFER_DWORDS]>,
    io_pending: bool,
}

impl PendingDirectoryIo {
    fn new(dir_handle: OwnedHandle, io_event: OwnedHandle) -> Self {
        let overlapped_ptr = Box::into_raw(Box::new(OVERLAPPED::default()));
        let buffer_ptr = Box::into_raw(Box::new([0u32; WATCH_BUFFER_DWORDS]));
        // SAFETY: `Box::into_raw` always returns a non-null, properly aligned pointer.
        let overlapped = unsafe { std::ptr::NonNull::new_unchecked(overlapped_ptr) };
        // SAFETY: `Box::into_raw` always returns a non-null, properly aligned pointer.
        let buffer = unsafe { std::ptr::NonNull::new_unchecked(buffer_ptr) };
        Self {
            dir_handle,
            io_event,
            overlapped,
            buffer,
            io_pending: false,
        }
    }

    #[inline]
    fn io_event_raw(&self) -> HANDLE {
        self.io_event.raw()
    }

    /// Issues an asynchronous `ReadDirectoryChangesW` call into `self.buffer`.
    fn arm(&mut self) -> Result<(), windows::core::Error> {
        debug_assert!(
            !self.io_pending,
            "cannot re-arm ReadDirectoryChangesW while an overlapped request is still pending"
        );

        // SAFETY: `self.io_event` is a valid manual-reset event owned exclusively by this
        // worker thread.
        unsafe { ResetEvent(self.io_event.raw()) }?;

        // SAFETY: `self.io_pending` is false, so the kernel holds no reference to
        // `self.overlapped`, and `self.overlapped` points to a valid heap-allocated `OVERLAPPED`.
        unsafe {
            self.overlapped.as_ptr().write(OVERLAPPED {
                hEvent: self.io_event.raw(),
                ..OVERLAPPED::default()
            });
        }

        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_CREATION;

        let buf_bytes = (WATCH_BUFFER_DWORDS * std::mem::size_of::<u32>()) as u32;

        // SAFETY:
        // - `self.dir_handle` is a valid directory handle opened with
        //   `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED`.
        // - `self.buffer` is a raw heap-allocated, 4-byte (DWORD) aligned 64 KiB buffer whose
        //   address stays stable and is never aliased by a Rust reference while `io_pending`.
        // - `self.overlapped` is a raw heap-allocated `OVERLAPPED` with `hEvent = io_event`.
        // - `Drop` guarantees `CancelIoEx` + blocking `GetOverlappedResult(..., true)` complete
        //   before either raw allocation is reclaimed via `Box::from_raw`.
        let res = unsafe {
            ReadDirectoryChangesW(
                self.dir_handle.raw(),
                self.buffer.as_ptr().cast::<c_void>(),
                buf_bytes,
                false,
                filter,
                None,
                Some(self.overlapped.as_ptr()),
                None,
            )
        };

        match res {
            Ok(()) => {
                self.io_pending = true;
                Ok(())
            }
            Err(err) if WIN32_ERROR::from_error(&err) == Some(ERROR_IO_PENDING) => {
                self.io_pending = true;
                Ok(())
            }
            Err(err) => {
                self.io_pending = false;
                Err(err)
            }
        }
    }

    /// Collects the completed overlapped result after `io_event` has been signaled.
    fn collect_completed(&mut self) -> Result<u32, windows::core::Error> {
        let mut bytes_transferred = 0u32;
        // SAFETY: `self.io_event` was signaled by `WaitForMultipleObjects`. Passing the raw
        // `self.overlapped.as_ptr()` avoids forming `&OVERLAPPED` while the kernel may still
        // hold the IRP, and `bWait = true` guarantees the IRP has fully completed before
        // `self.io_pending` is cleared.
        let res = unsafe {
            GetOverlappedResult(
                self.dir_handle.raw(),
                self.overlapped.as_ptr(),
                &mut bytes_transferred,
                true,
            )
        };
        self.io_pending = false;
        res.map(|()| bytes_transferred)
    }

    /// Borrows the valid prefix of the completed notification buffer as bytes.
    fn completed_bytes(&self, bytes_transferred: usize) -> &[u8] {
        debug_assert!(
            !self.io_pending,
            "cannot read overlapped buffer while kernel I/O is pending"
        );
        let max_bytes = WATCH_BUFFER_DWORDS * std::mem::size_of::<u32>();
        let len = bytes_transferred.min(max_bytes);
        // SAFETY: `self.io_pending` is false (the kernel has completed and released the
        // buffer), every element of `self.buffer` is initialized `u32`, and `len <= max_bytes`.
        unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), len) }
    }
}

impl Drop for PendingDirectoryIo {
    fn drop(&mut self) {
        if self.io_pending {
            // SAFETY: `self.dir_handle` is still open and `self.overlapped.as_ptr()` points to
            // the exact `OVERLAPPED` structure registered with the in-flight
            // `ReadDirectoryChangesW` without forming any Rust reference to kernel-owned memory.
            // `CancelIoEx` followed by blocking `GetOverlappedResult(..., true)` ensures the
            // kernel finishes accessing both allocations before `Box::from_raw` frees them.
            unsafe {
                let _ = CancelIoEx(self.dir_handle.raw(), Some(self.overlapped.as_ptr()));
                let mut bytes_transferred = 0u32;
                let _ = GetOverlappedResult(
                    self.dir_handle.raw(),
                    self.overlapped.as_ptr(),
                    &mut bytes_transferred,
                    true,
                );
            }
            self.io_pending = false;
        }
        // SAFETY: `self.io_pending` is now false (all kernel I/O drained), and both pointers
        // were originally created via `Box::into_raw` in `PendingDirectoryIo::new`.
        unsafe {
            drop(Box::from_raw(self.overlapped.as_ptr()));
            drop(Box::from_raw(self.buffer.as_ptr()));
        }
    }
}

/// Pure-Rust burst debouncer coalescing rapid change notifications into deduplicated batches.
struct DebounceBuffer {
    debounce: Duration,
    max_wait: Duration,
    paths: Vec<PathBuf>,
    seen: HashSet<PathBuf>,
    rescan_required: bool,
    burst_start: Option<Instant>,
    flush_at: Option<Instant>,
}

impl DebounceBuffer {
    fn new(debounce_ms: u64) -> Self {
        let debounce = Duration::from_millis(debounce_ms);
        let max_wait = if debounce_ms == 0 {
            Duration::ZERO
        } else {
            Duration::from_millis(debounce_ms.saturating_mul(4).max(250))
        };
        Self {
            debounce,
            max_wait,
            paths: Vec::new(),
            seen: HashSet::new(),
            rescan_required: false,
            burst_start: None,
            flush_at: None,
        }
    }

    fn record_paths(&mut self, incoming: impl IntoIterator<Item = PathBuf>, now: Instant) {
        let mut added = false;
        if !self.rescan_required {
            for path in incoming {
                if self.seen.insert(path.clone()) {
                    self.paths.push(path);
                }
                added = true;
            }
        } else {
            added = true;
        }

        if added {
            self.schedule_flush(now);
        }
    }

    fn record_overflow(&mut self, now: Instant) {
        self.rescan_required = true;
        self.paths.clear();
        self.seen.clear();
        self.schedule_flush(now);
    }

    fn schedule_flush(&mut self, now: Instant) {
        let start = *self.burst_start.get_or_insert(now);
        let trailing = now + self.debounce;
        let cap = start + self.max_wait;
        self.flush_at = Some(trailing.min(cap));
    }

    fn next_wait_ms(&self, now: Instant) -> u32 {
        let Some(deadline) = self.flush_at else {
            return INFINITE;
        };
        if now >= deadline {
            return 0;
        }
        let remaining = deadline.saturating_duration_since(now);
        let millis = remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        millis.max(1)
    }

    fn take_event(&mut self) -> Option<WatchEvent> {
        self.burst_start = None;
        self.flush_at = None;
        if self.rescan_required {
            self.rescan_required = false;
            self.paths.clear();
            self.seen.clear();
            Some(WatchEvent::RescanRequired)
        } else if !self.paths.is_empty() {
            self.seen.clear();
            Some(WatchEvent::Changed(std::mem::take(&mut self.paths)))
        } else {
            None
        }
    }
}

/// Parses a `FILE_NOTIFY_INFORMATION` byte buffer without unsafe pointer casts.
pub(crate) fn parse_notify_buffer(bytes: &[u8], base_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut offset = 0usize;

    while offset.saturating_add(12) <= bytes.len() {
        let next_offset = u32::from_ne_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let name_len_bytes = u32::from_ne_bytes([
            bytes[offset + 8],
            bytes[offset + 9],
            bytes[offset + 10],
            bytes[offset + 11],
        ]) as usize;

        let name_start = offset + 12;
        let Some(name_end) = name_start.checked_add(name_len_bytes) else {
            break;
        };
        if name_end > bytes.len() {
            break;
        }

        let wide_len = name_len_bytes / 2;
        if wide_len > 0 {
            let mut wide = Vec::with_capacity(wide_len);
            for chunk in bytes[name_start..name_start + wide_len * 2].chunks_exact(2) {
                wide.push(u16::from_ne_bytes([chunk[0], chunk[1]]));
            }
            let rel = OsString::from_wide(&wide);
            out.push(base_dir.join(rel));
        }

        if next_offset == 0 {
            break;
        }
        let Some(next) = offset.checked_add(next_offset) else {
            break;
        };
        offset = next;
    }

    out
}

fn win32_err_to_core(err: &windows::core::Error) -> CoreError {
    let io_err = match WIN32_ERROR::from_error(err) {
        Some(code) => io::Error::from_raw_os_error(code.0 as i32),
        None => io::Error::other(err.to_string()),
    };
    CoreError::Io(io_err)
}

fn create_manual_reset_event() -> CoreResult<OwnedHandle> {
    // SAFETY: Creating an unnamed manual-reset event initialized to non-signaled with
    // default security attributes requires no borrowed pointers.
    let handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map_err(|e| win32_err_to_core(&e))?;
    Ok(OwnedHandle(handle))
}

fn open_watch_directory(dir: &Path) -> CoreResult<OwnedHandle> {
    let wide_dir = to_extended_path(dir);
    // SAFETY: `wide_dir` is a valid NUL-terminated UTF-16 extended path. `CreateFileW`
    // opens an existing directory handle with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED`
    // suitable for asynchronous `ReadDirectoryChangesW`.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_dir.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .map_err(|e| win32_err_to_core(&e))?;
    Ok(OwnedHandle(handle))
}

/// Active directory watcher handle. Stops and joins its background thread cleanly on
/// [`DirectoryWatcher::stop`] or [`Drop`].
pub struct DirectoryWatcher {
    stop_event: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for DirectoryWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryWatcher")
            .field("active", &self.worker.is_some())
            .finish()
    }
}

impl DirectoryWatcher {
    /// Starts watching `dir` for immediate file/folder changes with a `debounce_ms`
    /// coalescing window.
    ///
    /// Returns only after the directory handle is opened and the initial overlapped
    /// `ReadDirectoryChangesW` request is armed in the kernel, eliminating startup races.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Io`] if `dir` cannot be opened, kernel event creation fails,
    /// the initial `ReadDirectoryChangesW` fails, or the worker thread cannot be spawned.
    pub fn start(
        dir: PathBuf,
        debounce_ms: u64,
        tx: Sender<WatchEvent>,
        on_notify: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> CoreResult<Self> {
        let stop_event = Arc::new(create_manual_reset_event()?);
        let worker_stop = Arc::clone(&stop_event);
        let (ready_tx, ready_rx) = bounded::<CoreResult<()>>(1);

        let worker = thread::Builder::new()
            .name("rexplorer-watch".to_string())
            .spawn(move || {
                run_watcher_loop(dir, debounce_ms, tx, on_notify, worker_stop, ready_tx);
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_event,
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err(CoreError::Io(io::Error::other(
                    "watcher worker terminated before completing startup",
                )))
            }
        }
    }

    /// Signals the watcher thread to cancel pending I/O and waits for it to exit cleanly.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        // SAFETY: `self.stop_event` holds a valid manual-reset event handle; `SetEvent`
        // is thread-safe and idempotent.
        let _ = unsafe { SetEvent(self.stop_event.raw()) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn run_watcher_loop(
    dir: PathBuf,
    debounce_ms: u64,
    tx: Sender<WatchEvent>,
    on_notify: Option<Arc<dyn Fn() + Send + Sync>>,
    stop_event: Arc<OwnedHandle>,
    ready_tx: Sender<CoreResult<()>>,
) {
    let dir_handle = match open_watch_directory(&dir) {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };
    let io_event = match create_manual_reset_event() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let mut pending_io = PendingDirectoryIo::new(dir_handle, io_event);
    if let Err(err) = pending_io.arm() {
        let _ = ready_tx.send(Err(win32_err_to_core(&err)));
        return;
    }

    // Initial ReadDirectoryChangesW IRP is now armed in the kernel; unblock `start()`.
    if ready_tx.send(Ok(())).is_err() {
        return;
    }

    let notify = |cb: &Option<Arc<dyn Fn() + Send + Sync>>| {
        if let Some(f) = cb {
            f();
        }
    };

    let mut debounce = DebounceBuffer::new(debounce_ms);
    let wait_handles = [stop_event.raw(), pending_io.io_event_raw()];

    loop {
        let wait_ms = debounce.next_wait_ms(Instant::now());
        if wait_ms == 0 {
            if let Some(ev) = debounce.take_event() {
                if tx.send(ev).is_err() {
                    break;
                }
                notify(&on_notify);
            }
            continue;
        }

        // SAFETY: Both `wait_handles[0]` (`stop_event`) and `wait_handles[1]` (`io_event`)
        // are valid Win32 event handles that remain alive for the entire duration of this loop.
        let wait_result = unsafe { WaitForMultipleObjects(&wait_handles, false, wait_ms) };

        if wait_result == WAIT_OBJECT_0 {
            // Stop signaled: exiting loop triggers `PendingDirectoryIo::drop` which cancels
            // and awaits the in-flight IRP before dropping the overlapped buffer.
            break;
        }

        if wait_result.0 == WAIT_OBJECT_0.0 + 1 {
            let now = Instant::now();
            match pending_io.collect_completed() {
                Ok(0) => {
                    // Zero-byte completion indicates kernel buffer overflow on Windows.
                    debounce.record_overflow(now);
                }
                Ok(bytes_transferred) => {
                    let parsed = parse_notify_buffer(
                        pending_io.completed_bytes(bytes_transferred as usize),
                        &dir,
                    );
                    if parsed.is_empty() {
                        debounce.record_overflow(now);
                    } else {
                        debounce.record_paths(parsed, now);
                    }
                }
                Err(err) => match WIN32_ERROR::from_error(&err) {
                    Some(ERROR_NOTIFY_ENUM_DIR) => {
                        debounce.record_overflow(now);
                    }
                    Some(ERROR_OPERATION_ABORTED) => {
                        break;
                    }
                    _ => {
                        let _ = tx.send(WatchEvent::RescanRequired);
                        notify(&on_notify);
                        break;
                    }
                },
            }

            // Re-arm immediately so subsequent events are captured during debounce wait.
            if let Err(err) = pending_io.arm() {
                if WIN32_ERROR::from_error(&err) == Some(ERROR_NOTIFY_ENUM_DIR) {
                    debounce.record_overflow(Instant::now());
                    if pending_io.arm().is_err() {
                        let _ = tx.send(WatchEvent::RescanRequired);
                        notify(&on_notify);
                        break;
                    }
                } else {
                    let _ = tx.send(WatchEvent::RescanRequired);
                    notify(&on_notify);
                    break;
                }
            }
            continue;
        }

        if wait_result == WAIT_TIMEOUT {
            if let Some(ev) = debounce.take_event() {
                if tx.send(ev).is_err() {
                    break;
                }
                notify(&on_notify);
            }
            continue;
        }

        // `WAIT_FAILED` or unexpected abandoned wait code: exit cleanly.
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_notify_record(buf: &mut Vec<u8>, action: u32, name: &str, has_next: bool) {
        let start = buf.len();
        let wide: Vec<u16> = name.encode_utf16().collect();
        let name_bytes = (wide.len() * 2) as u32;

        // Placeholder NextEntryOffset (patched below if `has_next`).
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&action.to_ne_bytes());
        buf.extend_from_slice(&name_bytes.to_ne_bytes());
        for ch in wide {
            buf.extend_from_slice(&ch.to_ne_bytes());
        }
        // Align next record to 4-byte boundary.
        while (buf.len() - start) % 4 != 0 {
            buf.push(0);
        }
        if has_next {
            let next_off = (buf.len() - start) as u32;
            buf[start..start + 4].copy_from_slice(&next_off.to_ne_bytes());
        }
    }

    #[test]
    fn test_parse_notify_buffer_multi_and_unicode() {
        let mut raw = Vec::new();
        push_notify_record(&mut raw, 1, "first.txt", true);
        push_notify_record(&mut raw, 3, "दस्तावेज़_🚀.log", false);

        let base = Path::new(r"C:\watched");
        let parsed = parse_notify_buffer(&raw, base);
        assert_eq!(
            parsed,
            vec![
                PathBuf::from(r"C:\watched\first.txt"),
                PathBuf::from(r"C:\watched\दस्तावेज़_🚀.log"),
            ]
        );

        // Truncated buffer must not panic or read out of bounds.
        assert!(parse_notify_buffer(&raw[..6], base).is_empty());
        assert_eq!(parse_notify_buffer(&raw[..raw.len() - 4], base).len(), 1);
    }

    #[test]
    fn test_debounce_coalescing_dedup_and_overflow() {
        let mut deb = DebounceBuffer::new(150);
        let t0 = Instant::now();
        assert_eq!(deb.next_wait_ms(t0), INFINITE);

        deb.record_paths(
            [PathBuf::from(r"C:\a\x.txt"), PathBuf::from(r"C:\a\y.txt")],
            t0,
        );
        deb.record_paths(
            [PathBuf::from(r"C:\a\x.txt")],
            t0 + Duration::from_millis(50),
        );
        assert!(deb.next_wait_ms(t0 + Duration::from_millis(50)) > 0);
        assert_eq!(deb.next_wait_ms(t0 + Duration::from_millis(200)), 0);

        assert_eq!(
            deb.take_event(),
            Some(WatchEvent::Changed(vec![
                PathBuf::from(r"C:\a\x.txt"),
                PathBuf::from(r"C:\a\y.txt"),
            ]))
        );
        assert_eq!(deb.next_wait_ms(t0 + Duration::from_millis(200)), INFINITE);

        // Overflow supersedes buffered paths with `RescanRequired`.
        deb.record_paths([PathBuf::from(r"C:\a\z.txt")], t0);
        deb.record_overflow(t0 + Duration::from_millis(10));
        assert_eq!(deb.take_event(), Some(WatchEvent::RescanRequired));
    }
}
