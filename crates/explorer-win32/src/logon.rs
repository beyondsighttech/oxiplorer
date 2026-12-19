//! Logon startup bootstrap (`Run`/`RunOnce`/Startup/`StartupApproved`), shell readiness
//! event signaling, and system power actions (Lock, Sign Out, Sleep, Restart, Shutdown).

use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;

use explorer_core::is_startup_approved;
use windows::core::{PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_NO_MORE_ITEMS, HANDLE, HWND, LUID,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
    REG_VALUE_TYPE, RRF_RT_REG_BINARY,
};
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_LOGOFF, EWX_REBOOT, EWX_SHUTDOWN, SHTDN_REASON_MAJOR_OTHER,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessW, GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent,
    CREATE_NO_WINDOW, EVENT_MODIFY_STATE, PROCESS_INFORMATION, STARTUPINFOW,
};

use crate::shell_ops::shell_execute;
use crate::window::{from_wide, to_wide};
use crate::{Win32Error, Win32Result};

/// A Windows logon startup command discovered in `Run`/`RunOnce` or a Startup folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupItem {
    /// Registry value name or shortcut filename.
    pub name: String,
    /// Executable command line or shortcut path.
    pub command: String,
    /// `true` if sourced from a `RunOnce` key (deleted after launch).
    pub is_run_once: bool,
}

/// System power/session action available from Start Menu and `Win+X`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    /// Lock the current workstation (`Win+L`).
    Lock,
    /// Sign out the current user session.
    SignOut,
    /// Enter system sleep/suspend state.
    Sleep,
    /// Restart Windows.
    Restart,
    /// Shut down Windows.
    Shutdown,
}

/// Collects enabled startup items from `subkey` under HKCU (`root_hkcu == true`) or HKLM,
/// filtering out entries disabled in `approved_subkey` (`StartupApproved`).
#[must_use]
pub fn collect_startup_items_from_subkey(
    root_hkcu: bool,
    subkey: &str,
    approved_subkey: &str,
) -> Vec<StartupItem> {
    let root = if root_hkcu {
        HKEY_CURRENT_USER
    } else {
        HKEY_LOCAL_MACHINE
    };
    let wide_subkey = to_wide(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Read-only registry key open; closed before returning.
    if unsafe { RegOpenKeyExW(root, PCWSTR(wide_subkey.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err()
    {
        return Vec::new();
    }

    let is_run_once = subkey.to_ascii_lowercase().ends_with("runonce");
    let mut items = Vec::new();
    let mut index = 0u32;

    loop {
        let mut name_buf = [0u16; 260];
        let mut name_len = name_buf.len() as u32;
        let mut val_type = 0u32;
        let mut data_buf = [0u8; 2048];
        let mut data_len = data_buf.len() as u32;

        // SAFETY: Enumerates one value from valid open `hkey` into stack buffers.
        let status = unsafe {
            RegEnumValueW(
                hkey,
                index,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                Some(&mut val_type),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        index += 1;

        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status.is_err() {
            continue;
        }
        let vt = REG_VALUE_TYPE(val_type);
        if vt != REG_SZ && vt != REG_EXPAND_SZ {
            continue;
        }

        let name = from_wide(&name_buf[..(name_len as usize).min(name_buf.len())]);
        let wide_units = (data_len as usize) / 2;
        let mut wide_cmd = Vec::with_capacity(wide_units);
        for chunk in data_buf[..wide_units * 2].chunks_exact(2) {
            wide_cmd.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let raw_command = from_wide(&wide_cmd);
        let command = if vt == REG_EXPAND_SZ {
            expand_env_strings(&raw_command)
        } else {
            raw_command
        };
        if name.is_empty() || command.trim().is_empty() {
            continue;
        }

        if !approved_subkey.is_empty() {
            if let Some(approved_bytes) = read_binary_value(root, approved_subkey, &name) {
                if !is_startup_approved(&approved_bytes) {
                    continue;
                }
            }
        }

        items.push(StartupItem {
            name,
            command,
            is_run_once,
        });
    }

    // SAFETY: Closes open registry key handle.
    let _ = unsafe { RegCloseKey(hkey) };
    items
}

/// Runs Windows logon startup items once per user session (guarded by `Local\RexplorerStartupCompleted`).
///
/// Returns the number of startup items launched (0 if already completed earlier in this session).
pub fn run_logon_startup_once() -> usize {
    let guard_name = to_wide(r"Local\RexplorerStartupCompleted");
    // SAFETY: Creates/opens named session event to prevent duplicate startup launches on restart.
    let Ok(evt) = (unsafe { CreateEventW(None, true, true, PCWSTR(guard_name.as_ptr())) }) else {
        return 0;
    };
    // SAFETY: `GetLastError` immediately follows `CreateEventW` on the same thread.
    let already_ran = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_ran {
        // SAFETY: Event already existed in this session; close duplicate handle and skip.
        let _ = unsafe { CloseHandle(evt) };
        return 0;
    }
    // Keep `evt` handle open for the process lifetime so a shell restart won't re-run startup items.
    let _ = evt;

    let pairs = [
        (
            true,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
        ),
        (
            false,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
        ),
        (
            false,
            r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run32",
        ),
        (
            true,
            r"Software\Microsoft\Windows\CurrentVersion\RunOnce",
            "",
        ),
    ];

    let mut launched = 0usize;
    for (hkcu, subkey, approved) in pairs {
        for item in collect_startup_items_from_subkey(hkcu, subkey, approved) {
            if launch_command_line(&item.command) {
                launched += 1;
            }
            if item.is_run_once && hkcu {
                delete_hkcu_value(subkey, &item.name);
            }
        }
    }

    // Also launch enabled items from User & Common Startup folders, respecting StartupApproved\StartupFolder.
    let startup_dirs: [(bool, Option<PathBuf>); 2] = [
        (
            true,
            std::env::var_os("APPDATA").map(|p| {
                PathBuf::from(p)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup")
            }),
        ),
        (
            false,
            std::env::var_os("ProgramData").map(|p| {
                PathBuf::from(p)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup")
            }),
        ),
    ];

    const STARTUP_FOLDER_APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
    for (is_hkcu, maybe_dir) in startup_dirs {
        let Some(dir) = maybe_dir else {
            continue;
        };
        let root = if is_hkcu {
            HKEY_CURRENT_USER
        } else {
            HKEY_LOCAL_MACHINE
        };
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.filter_map(Result::ok) {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file_name.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            if let Some(approved_bytes) =
                read_binary_value(root, STARTUP_FOLDER_APPROVED, file_name)
            {
                if !is_startup_approved(&approved_bytes) {
                    continue;
                }
            }
            if shell_execute(HWND::default(), &path, None, None).is_ok() {
                launched += 1;
            }
        }
    }

    launched
}

/// Opens and signals Windows logon shell-readiness events if created by Winlogon.
pub fn signal_shell_ready_events() {
    for name in [
        "ShellReadyEvent",
        r"Global\ShellReadyEvent",
        r"Local\ShellStartupEvent",
    ] {
        let wide = to_wide(name);
        // SAFETY: Best-effort open+signal of existing Winlogon event; closed immediately.
        if let Ok(h) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) } {
            unsafe {
                let _ = SetEvent(h);
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Executes a system power or session action (Lock, Sign Out, Sleep, Restart, Shutdown).
pub fn execute_power_action(action: PowerAction) -> Win32Result<()> {
    match action {
        PowerAction::Lock => {
            // SAFETY: Standard Win32 workstation lock API.
            unsafe { LockWorkStation() }?;
            Ok(())
        }
        PowerAction::SignOut => {
            // SAFETY: Logs off current interactive user session.
            unsafe { ExitWindowsEx(EWX_LOGOFF, SHTDN_REASON_MAJOR_OTHER) }?;
            Ok(())
        }
        PowerAction::Sleep => {
            let dll = to_wide("powrprof.dll");
            // SAFETY: Loads system `powrprof.dll` and invokes `SetSuspendState(0, 0, 0)`.
            unsafe {
                let module = LoadLibraryW(PCWSTR(dll.as_ptr()))?;
                let proc_addr =
                    GetProcAddress(module, PCSTR(c"SetSuspendState".as_ptr().cast::<u8>()))
                        .ok_or_else(|| {
                            Win32Error::InvalidInput("SetSuspendState not found".to_string())
                        })?;
                type SuspendFn = unsafe extern "system" fn(u8, u8, u8) -> u8;
                let func: SuspendFn = std::mem::transmute(proc_addr);
                let _ = func(0, 0, 0);
            }
            Ok(())
        }
        PowerAction::Restart => {
            enable_shutdown_privilege()?;
            // SAFETY: `SE_SHUTDOWN_NAME` privilege enabled above.
            unsafe { ExitWindowsEx(EWX_REBOOT, SHTDN_REASON_MAJOR_OTHER) }?;
            Ok(())
        }
        PowerAction::Shutdown => {
            enable_shutdown_privilege()?;
            // SAFETY: `SE_SHUTDOWN_NAME` privilege enabled above.
            unsafe { ExitWindowsEx(EWX_SHUTDOWN, SHTDN_REASON_MAJOR_OTHER) }?;
            Ok(())
        }
    }
}

fn enable_shutdown_privilege() -> Win32Result<()> {
    let mut token = HANDLE::default();
    // SAFETY: Opens current process token to enable `SE_SHUTDOWN_NAME`, closed below.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )?;
        let mut luid = LUID::default();
        let lookup = LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut luid);
        if let Err(e) = lookup {
            let _ = CloseHandle(token);
            return Err(Win32Error::Windows(e));
        }
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let adj = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        let _ = CloseHandle(token);
        adj?;
    }
    Ok(())
}

fn read_binary_value(root: HKEY, subkey: &str, name: &str) -> Option<Vec<u8>> {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let mut buf = [0u8; 64];
    let mut len = buf.len() as u32;
    // SAFETY: Read-only binary registry query into stack buffer.
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(sk.as_ptr()),
            PCWSTR(nm.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut len),
        )
    };
    if status.is_ok() {
        Some(buf[..(len as usize).min(buf.len())].to_vec())
    } else {
        None
    }
}

fn delete_hkcu_value(subkey: &str, name: &str) {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let mut hkey = HKEY::default();
    // SAFETY: Deletes a consumed HKCU `RunOnce` value and closes key.
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    }
    .is_ok()
    {
        // SAFETY: `hkey` was opened above; deletes value and closes handle.
        unsafe {
            let _ = RegDeleteValueW(hkey, PCWSTR(nm.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
}

fn expand_env_strings(input: &str) -> String {
    let wide = to_wide(input);
    // SAFETY: Queries required buffer size for `ExpandEnvironmentStringsW`.
    let needed = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), None) };
    if needed == 0 {
        return input.to_string();
    }
    let mut out = vec![0u16; needed as usize];
    // SAFETY: Writes expanded UTF-16 string into `out`.
    let written = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), Some(&mut out)) };
    if written == 0 {
        return input.to_string();
    }
    from_wide(&out[..(written as usize).min(out.len())])
}

fn launch_command_line(cmd: &str) -> bool {
    let mut wide = to_wide(cmd);
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..STARTUPINFOW::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: Launches startup command line via `CreateProcessW` and closes process/thread handles.
    let ok = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(wide.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    }
    .is_ok();
    if ok {
        // SAFETY: Closes returned child process and primary thread handles without terminating child.
        unsafe {
            if !pi.hThread.0.is_null() {
                let _ = CloseHandle(pi.hThread);
            }
            if !pi.hProcess.0.is_null() {
                let _ = CloseHandle(pi.hProcess);
            }
        }
    }
    ok
}
