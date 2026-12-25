//! Single-instance local Windows Named Pipe IPC (`\\.\pipe\rexplorer-<user>`).

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    GetLengthSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

use crate::window::to_wide;
use crate::{Win32Error, Win32Result};

const MAX_IPC_PAYLOAD: usize = 256 * 1024;

/// Message exchanged over the local single-instance named pipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcMessage {
    /// Request to open a path (as a new tab unless `new_window` is `true`).
    OpenPath {
        /// Target folder path (`None` opens default home).
        path: Option<PathBuf>,
        /// Optional item inside `path` to focus and select.
        select: Option<PathBuf>,
        /// Force opening a new Explorer window.
        new_window: bool,
    },
}

/// Computes the per-user named pipe path (`\\.\pipe\oxiplorer-<user>-<session>[-preview]`).
#[must_use]
pub fn pipe_name_for_current_user(preview: bool) -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string());
    let sanitized: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let mut session = 0;
    let _ = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    let suffix = if preview { "-preview" } else { "" };
    format!(r"\\.\pipe\oxiplorer-{sanitized}-{session}{suffix}")
}

/// Attempts to send `msg` to an already-running `rexplorer` instance.
///
/// Returns `true` if delivered, `false` if no server is listening.
#[must_use]
pub fn try_send_to_existing(pipe_name: &str, msg: &IpcMessage) -> bool {
    let Ok(payload) = serde_json::to_vec(msg) else {
        return false;
    };
    if payload.len() > MAX_IPC_PAYLOAD {
        return false;
    }

    let wide = to_wide(pipe_name);
    // SAFETY: `wide` is NUL-terminated UTF-16. `WaitNamedPipeW` checks briefly for a listener.
    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 150) };

    // SAFETY: Opens existing named pipe client end with read/write access; closed below.
    let Ok(handle) = (unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            HANDLE::default(),
        )
    }) else {
        return false;
    };
    if !prepare_server(handle) {
        let _ = unsafe { CloseHandle(handle) };
        return false;
    }

    let len_bytes = (payload.len() as u32).to_le_bytes();
    let ok = write_all_handle(handle, &len_bytes) && write_all_handle(handle, &payload);
    if ok {
        // SAFETY: `handle` is valid; flushing ensures buffered bytes are committed before close.
        let _ = unsafe { FlushFileBuffers(handle) };
    }
    // SAFETY: `handle` is owned by this function and closed exactly once.
    let _ = unsafe { CloseHandle(handle) };
    ok
}

fn prepare_server(pipe: HANDLE) -> bool {
    let mut process_id = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut process_id) }.is_err() {
        return false;
    }
    let own_user = unsafe { GetCurrentProcess() };
    let Ok(process) =
        (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) })
    else {
        return false;
    };
    let trusted = match (read_user_sid(own_user), read_user_sid(process)) {
        (Some(own), Some(server)) => own == server,
        _ => false,
    };
    unsafe {
        let _ = CloseHandle(process);
        if trusted {
            let _ = AllowSetForegroundWindow(process_id);
        }
    }
    trusted
}

fn read_user_sid(process: HANDLE) -> Option<Vec<u8>> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let mut buffer = [0u64; 32];
    let mut written = 0;
    let sid = unsafe {
        let read = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32,
            &mut written,
        );
        let _ = CloseHandle(token);
        read.ok()?;
        let sid = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        std::slice::from_raw_parts(sid.0.cast::<u8>(), GetLengthSid(sid) as usize).to_vec()
    };
    Some(sid)
}

/// Running background IPC server handle; signals stop event and joins cleanly on drop.
pub struct IpcServerHandle {
    stop_event: HANDLE,
    worker: Option<JoinHandle<()>>,
}

// SAFETY: `stop_event` is a kernel event HANDLE safe to signal from any thread.
unsafe impl Send for IpcServerHandle {}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        if !self.stop_event.0.is_null() {
            // SAFETY: `stop_event` is a valid manual-reset kernel event owned until worker joins.
            let _ = unsafe { SetEvent(self.stop_event) };
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if !self.stop_event.0.is_null() {
            // SAFETY: Worker has exited and no longer references `stop_event`.
            let _ = unsafe { CloseHandle(self.stop_event) };
            self.stop_event = HANDLE::default();
        }
    }
}

/// Starts a background named-pipe server invoking `on_message` for each valid [`IpcMessage`].
pub fn start_ipc_server(
    pipe_name: String,
    on_message: Arc<dyn Fn(IpcMessage) + Send + Sync>,
) -> Win32Result<IpcServerHandle> {
    // SAFETY: Creates an unnamed manual-reset kernel event (initially unsignaled).
    let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
    // SAFETY: Creates an unnamed manual-reset kernel event for overlapped pipe I/O.
    let io_event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: Clean up `stop_event` on error.
            let _ = unsafe { CloseHandle(stop_event) };
            return Err(Win32Error::Windows(e));
        }
    };

    // Create first pipe instance synchronously so immediate clients can connect immediately.
    let first_pipe = match create_overlapped_pipe(&pipe_name, FILE_FLAG_FIRST_PIPE_INSTANCE) {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: Clean up events on error.
            unsafe {
                let _ = CloseHandle(io_event);
                let _ = CloseHandle(stop_event);
            }
            return Err(e);
        }
    };

    let stop_raw = stop_event.0 as usize;
    let io_raw = io_event.0 as usize;
    let first_raw = first_pipe.0 as usize;
    let pipe_bg = pipe_name;

    let worker = thread::Builder::new()
        .name("rexplorer-ipc".to_string())
        .spawn(move || {
            let stop_h = HANDLE(stop_raw as *mut _);
            let io_h = HANDLE(io_raw as *mut _);
            let mut current = HANDLE(first_raw as *mut _);

            loop {
                if current.0.is_null() || current == INVALID_HANDLE_VALUE {
                    match create_overlapped_pipe(&pipe_bg, FILE_FLAGS_AND_ATTRIBUTES(0)) {
                        Ok(h) => current = h,
                        Err(_) => break,
                    }
                }

                // SAFETY: `io_h` is valid and owned by this worker thread.
                let _ = unsafe { ResetEvent(io_h) };
                let mut ov = OVERLAPPED {
                    hEvent: io_h,
                    ..OVERLAPPED::default()
                };

                // SAFETY: `current` was created with `FILE_FLAG_OVERLAPPED` and `ov` stays pinned
                // on this stack frame until completed or cancelled below.
                let connect_res = unsafe { ConnectNamedPipe(current, Some(&mut ov)) };
                let connected = match connect_res {
                    Ok(()) => true,
                    Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
                    Err(e) if e.code() == ERROR_NO_DATA.to_hresult() => true,
                    Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                        let handles = [io_h, stop_h];
                        // SAFETY: Both event handles remain valid for the duration of the wait.
                        let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                        if wait == WAIT_OBJECT_0 {
                            let mut transferred = 0u32;
                            // SAFETY: Overlapped connect has signaled `io_h`; fetch completion status.
                            match unsafe {
                                GetOverlappedResult(current, &ov, &mut transferred, false)
                            } {
                                Ok(()) => true,
                                Err(err) => err.code() == ERROR_NO_DATA.to_hresult(),
                            }
                        } else {
                            // Stop requested: cancel pending connect and wait for kernel release.
                            let mut transferred = 0u32;
                            // SAFETY: Must cancel and synchronize before `ov` leaves stack frame.
                            unsafe {
                                let _ = CancelIoEx(current, Some(&ov));
                                let _ = GetOverlappedResult(current, &ov, &mut transferred, true);
                                let _ = CloseHandle(current);
                            }
                            break;
                        }
                    }
                    Err(_) => false,
                };

                if connected {
                    if let Some(msg) = read_framed_overlapped(current, io_h, stop_h) {
                        on_message(msg);
                    }
                }

                // The next instance must exist before this one closes, or another program could
                // take over the name in between.
                let next = create_overlapped_pipe(&pipe_bg, FILE_FLAGS_AND_ATTRIBUTES(0))
                    .unwrap_or_default();
                // SAFETY: Disconnect and close this pipe instance before looping.
                unsafe {
                    let _ = DisconnectNamedPipe(current);
                    let _ = CloseHandle(current);
                }
                current = next;

                // Check stop event without blocking before creating another pipe instance.
                // SAFETY: `stop_h` is valid until worker exits and `Drop` joins.
                if unsafe { WaitForMultipleObjects(&[stop_h], false, 0) } == WAIT_OBJECT_0 {
                    if !current.is_invalid() {
                        let _ = unsafe { CloseHandle(current) };
                    }
                    break;
                }
            }

            // SAFETY: Worker owns `io_h` exclusively and closes it before exiting.
            let _ = unsafe { CloseHandle(io_h) };
        })
        .map_err(|e| {
            // SAFETY: Spawn failed; release handles cleanly.
            unsafe {
                let _ = CloseHandle(first_pipe);
                let _ = CloseHandle(io_event);
                let _ = CloseHandle(stop_event);
            }
            Win32Error::Core(explorer_core::CoreError::Io(e))
        })?;

    Ok(IpcServerHandle {
        stop_event,
        worker: Some(worker),
    })
}

fn create_overlapped_pipe(
    pipe_name: &str,
    extra_flags: FILE_FLAGS_AND_ATTRIBUTES,
) -> Win32Result<HANDLE> {
    let wide = to_wide(pipe_name);
    // SAFETY: `wide` is NUL-terminated UTF-16; creates an overlapped duplex byte-stream pipe.
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | extra_flags,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            None,
        )
    };
    if h == INVALID_HANDLE_VALUE || h.0.is_null() {
        return Err(Win32Error::Windows(windows::core::Error::from_win32()));
    }
    Ok(h)
}

fn write_all_handle(handle: HANDLE, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let mut written = 0u32;
        // SAFETY: `handle` is valid and `data` is a live readable slice.
        if unsafe { WriteFile(handle, Some(data), Some(&mut written), None) }.is_err() {
            return false;
        }
        if written == 0 {
            return false;
        }
        data = &data[written as usize..];
    }
    true
}

fn read_exact_overlapped(handle: HANDLE, io_h: HANDLE, stop_h: HANDLE, mut dst: &mut [u8]) -> bool {
    while !dst.is_empty() {
        // SAFETY: `io_h` is valid.
        let _ = unsafe { ResetEvent(io_h) };
        let mut ov = OVERLAPPED {
            hEvent: io_h,
            ..OVERLAPPED::default()
        };
        let mut read = 0u32;
        // SAFETY: `handle` is overlapped; `dst` and `ov` stay valid until `GetOverlappedResult`.
        let res = unsafe { ReadFile(handle, Some(dst), Some(&mut read), Some(&mut ov)) };
        match res {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                let handles = [io_h, stop_h];
                // SAFETY: Both event handles are valid for the wait.
                let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                if wait == WAIT_OBJECT_0 {
                    // SAFETY: `io_h` signaled; retrieve byte count.
                    if unsafe { GetOverlappedResult(handle, &ov, &mut read, false) }.is_err() {
                        return false;
                    }
                } else {
                    // SAFETY: Stop requested; cancel and wait for kernel release of `dst`/`ov`.
                    unsafe {
                        let _ = CancelIoEx(handle, Some(&ov));
                        let _ = GetOverlappedResult(handle, &ov, &mut read, true);
                    }
                    return false;
                }
            }
            Err(_) => return false,
        }
        if read == 0 {
            return false;
        }
        dst = &mut dst[read as usize..];
    }
    true
}

fn read_framed_overlapped(handle: HANDLE, io_h: HANDLE, stop_h: HANDLE) -> Option<IpcMessage> {
    let mut len_buf = [0u8; 4];
    if !read_exact_overlapped(handle, io_h, stop_h, &mut len_buf) {
        return None;
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_IPC_PAYLOAD {
        return None;
    }
    let mut body = vec![0u8; len];
    if !read_exact_overlapped(handle, io_h, stop_h, &mut body) {
        return None;
    }
    serde_json::from_slice(&body).ok()
}
