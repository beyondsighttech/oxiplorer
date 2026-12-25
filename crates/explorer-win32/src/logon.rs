//! System power and session actions (Lock, Sign Out, Sleep, Restart, Shutdown) for Start Menu.

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_LOGOFF, EWX_REBOOT, EWX_SHUTDOWN, SHTDN_REASON_MAJOR_OTHER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::window::to_wide;
use crate::{Win32Error, Win32Result};

/// System power/session action available from the Start Menu.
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
            enable_shutdown_privilege()?;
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
                if func(0, 0, 0) == 0 {
                    return Err(Win32Error::Windows(windows::core::Error::from_win32()));
                }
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
