//! Classic accessible `Win+X` Quick Link menu with keyboard mnemonics (`&`).

use std::path::Path;

use explorer_win32::logon::{execute_power_action, PowerAction};
use explorer_win32::shell_ops::shell_execute;
use explorer_win32::window::to_wide;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, TrackPopupMenuEx, MF_POPUP,
    MF_SEPARATOR, MF_STRING, TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

use crate::dialogs::confirm_destructive_action;

const ID_TERMINAL: usize = 1;
const ID_TASKMGR: usize = 2;
const ID_SETTINGS: usize = 3;
const ID_EXPLORER: usize = 4;
const ID_RUN: usize = 5;
const ID_DEVMGMT: usize = 6;
const ID_DISKMGMT: usize = 7;
const ID_EVENTVWR: usize = 8;
const ID_PWR_LOCK: usize = 20;
const ID_PWR_SIGNOUT: usize = 21;
const ID_PWR_SLEEP: usize = 22;
const ID_PWR_RESTART: usize = 23;
const ID_PWR_SHUTDOWN: usize = 24;

/// Displays the accessible classic `Win+X` Quick Link popup menu with accelerator mnemonics.
///
/// When `anchor` is `Some(pt)`, opens at that screen coordinate (used for keyboard `Win+X`
/// invocation so screen-reader and keyboard users do not depend on mouse position).
pub fn show_quick_link_menu(
    owner: HWND,
    anchor: Option<POINT>,
    on_explorer: &dyn Fn(),
    on_run: &dyn Fn(),
) {
    // SAFETY: Creates temporary popup menu and submenu destroyed before returning.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let Ok(power_sub) = (unsafe { CreatePopupMenu() }) else {
        // SAFETY: Cleans up `menu` on failure.
        let _ = unsafe { DestroyMenu(menu) };
        return;
    };

    let items = [
        (ID_TERMINAL, "&Terminal (PowerShell)"),
        (ID_TASKMGR, "Task &Manager"),
        (ID_SETTINGS, "&Settings"),
        (ID_EXPLORER, "File &Explorer"),
        (ID_RUN, "&Run"),
    ];
    for (id, label) in items {
        let w = to_wide(label);
        // SAFETY: Appends string item to owned `menu`.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
    }
    // SAFETY: Appends separator and administrative tools to owned `menu`.
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    for (id, label) in [
        (ID_DEVMGMT, "&Device Manager"),
        (ID_DISKMGMT, "Disk &Management"),
        (ID_EVENTVWR, "Event &Viewer"),
    ] {
        let w = to_wide(label);
        // SAFETY: Appends string item to owned `menu`.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
    }

    for (id, label) in [
        (ID_PWR_LOCK, "&Lock"),
        (ID_PWR_SIGNOUT, "Sign &out"),
        (ID_PWR_SLEEP, "&Sleep"),
        (ID_PWR_RESTART, "&Restart"),
        (ID_PWR_SHUTDOWN, "Shut &down"),
    ] {
        let w = to_wide(label);
        // SAFETY: Appends power action to owned `power_sub`.
        let _ = unsafe { AppendMenuW(power_sub, MF_STRING, id, PCWSTR(w.as_ptr())) };
    }

    let power_label = to_wide("&Shut down or sign out");
    // SAFETY: Attaches `power_sub` submenu to `menu` (`menu` takes ownership of `power_sub`).
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            power_sub.0 as usize,
            PCWSTR(power_label.as_ptr()),
        );
    }

    let mut pt = anchor.unwrap_or_default();
    // SAFETY: Queries cursor position when mouse-invoked and displays accessible popup menu synchronously.
    let cmd = unsafe {
        if anchor.is_none() {
            let _ = GetCursorPos(&mut pt);
        }
        let sel = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            pt.x,
            pt.y,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        sel.0 as usize
    };

    match cmd {
        ID_TERMINAL => {
            if shell_execute(owner, Path::new("wt.exe"), None, None).is_err() {
                let _ = shell_execute(owner, Path::new("powershell.exe"), None, None);
            }
        }
        ID_TASKMGR => {
            let _ = shell_execute(owner, Path::new("taskmgr.exe"), None, None);
        }
        ID_SETTINGS => {
            let _ = shell_execute(owner, Path::new("ms-settings:"), None, None);
        }
        ID_EXPLORER => on_explorer(),
        ID_RUN => on_run(),
        ID_DEVMGMT => {
            let _ = shell_execute(owner, Path::new("devmgmt.msc"), None, None);
        }
        ID_DISKMGMT => {
            let _ = shell_execute(owner, Path::new("diskmgmt.msc"), None, None);
        }
        ID_EVENTVWR => {
            let _ = shell_execute(owner, Path::new("eventvwr.msc"), None, None);
        }
        ID_PWR_LOCK => {
            let _ = execute_power_action(PowerAction::Lock);
        }
        ID_PWR_SIGNOUT => {
            if confirm_destructive_action(owner, "Sign Out", "Sign out of Windows now?") {
                let _ = execute_power_action(PowerAction::SignOut);
            }
        }
        ID_PWR_SLEEP => {
            let _ = execute_power_action(PowerAction::Sleep);
        }
        ID_PWR_RESTART => {
            if confirm_destructive_action(owner, "Restart", "Restart this PC now?") {
                let _ = execute_power_action(PowerAction::Restart);
            }
        }
        ID_PWR_SHUTDOWN
            if confirm_destructive_action(owner, "Shut Down", "Shut down this PC now?") =>
        {
            let _ = execute_power_action(PowerAction::Shutdown);
        }
        _ => {}
    }
}
