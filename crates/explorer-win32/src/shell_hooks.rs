//! Shell window hooks (`SetShellWindow`, `SetTaskmanWindow`, `RegisterShellHookWindow`),
//! taskbar window tracking (with UWP cloaking & Virtual Desktop filtering), and work area updates.

use std::ffi::c_void;

use explorer_core::ScreenRect;
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowTextW,
    IsIconic, IsWindowVisible, PostMessageW, RegisterShellHookWindow, RegisterWindowMessageW,
    SendNotifyMessageW, SetForegroundWindow, ShowWindow, SystemParametersInfoW, GWL_EXSTYLE,
    GW_OWNER, HWND_BROADCAST, SPIF_SENDCHANGE, SPI_SETWORKAREA, SW_MINIMIZE, SW_RESTORE,
    WM_SYSCOMMAND, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

use crate::window::{from_wide, to_wide};
use crate::Win32Result;

/// Summary of an eligible top-level window shown on the taskbar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskbarWindowInfo {
    /// Window handle.
    pub hwnd: HWND,
    /// Window title shown on the taskbar button.
    pub title: String,
    /// `true` if minimized (`IsIconic`).
    pub is_minimized: bool,
    /// `true` if currently the foreground window.
    pub is_active: bool,
    /// `true` when window requested flashing attention (`HSHELL_FLASH`).
    pub is_flashing: bool,
}

struct EnumCtx {
    foreground: HWND,
    vdm: Option<IVirtualDesktopManager>,
    out: Vec<TaskbarWindowInfo>,
}

unsafe extern "system" fn enum_taskbar_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: `lparam` points to `EnumCtx` pinned on `enumerate_taskbar_windows`'s stack.
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };

    // SAFETY: Standard read-only Win32 window visibility/style queries.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let is_tool = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
        let is_app = (ex_style & WS_EX_APPWINDOW.0) != 0;
        if is_tool && !is_app {
            return BOOL(1);
        }
        if !is_app {
            if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                if !owner.0.is_null() {
                    return BOOL(1);
                }
            }
        }
        if is_window_cloaked(hwnd) {
            return BOOL(1);
        }
        if let Some(ref vdm) = ctx.vdm {
            if let Ok(on_current) = vdm.IsWindowOnCurrentVirtualDesktop(hwnd) {
                if !on_current.as_bool() {
                    return BOOL(1);
                }
            }
        }

        let mut class_buf = [0u16; 128];
        let clen = GetClassNameW(hwnd, &mut class_buf) as usize;
        let class_name = from_wide(&class_buf[..clen.min(class_buf.len())]);
        if matches!(
            class_name.as_str(),
            "Shell_TrayWnd"
                | "Progman"
                | "WorkerW"
                | "Windows.UI.Core.CoreWindow"
                | "RexplorerDesktop"
                | "RexplorerTaskbar"
                | "OxiPlorerPreview_TrayWnd"
                | "OxiPlorerPreview_Desktop"
                | "OxiPlorerStartMenu"
        ) {
            return BOOL(1);
        }

        let mut title_buf = [0u16; 256];
        let tlen = GetWindowTextW(hwnd, &mut title_buf) as usize;
        let title = from_wide(&title_buf[..tlen.min(title_buf.len())]);
        if title.trim().is_empty() {
            return BOOL(1);
        }

        ctx.out.push(TaskbarWindowInfo {
            hwnd,
            title,
            is_minimized: IsIconic(hwnd).as_bool(),
            is_active: hwnd == ctx.foreground,
            is_flashing: false,
        });
    }

    BOOL(1)
}

/// Enumerates visible top-level windows eligible for taskbar buttons, excluding cloaked UWP
/// frames and windows on other Windows Virtual Desktops.
#[must_use]
pub fn enumerate_taskbar_windows() -> Vec<TaskbarWindowInfo> {
    // SAFETY: `GetForegroundWindow` is read-only; `IVirtualDesktopManager` is optional COM query.
    let foreground = unsafe { GetForegroundWindow() };
    let vdm = unsafe {
        CoCreateInstance::<_, IVirtualDesktopManager>(&VirtualDesktopManager, None, CLSCTX_ALL)
    }
    .ok();

    let mut ctx = EnumCtx {
        foreground,
        vdm,
        out: Vec::new(),
    };
    // SAFETY: `ctx` stays alive for synchronous `EnumWindows` enumeration.
    let _ = unsafe {
        EnumWindows(
            Some(enum_taskbar_proc),
            LPARAM(std::ptr::from_mut(&mut ctx) as isize),
        )
    };
    ctx.out
}

/// Updates the primary monitor work area via `SPI_SETWORKAREA` and broadcasts `WM_SETTINGCHANGE`.
pub fn set_work_area(rect: ScreenRect) -> Win32Result<()> {
    let mut rc = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    // SAFETY: `rc` is a valid `RECT` passed to `SPI_SETWORKAREA`.
    unsafe {
        SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some(std::ptr::from_mut(&mut rc).cast::<c_void>()),
            SPIF_SENDCHANGE,
        )
    }?;
    Ok(())
}

/// Returns the bounding rectangle of the primary monitor.
#[must_use]
pub fn primary_monitor_rect() -> ScreenRect {
    // SAFETY: Queries primary monitor rectangle via `MonitorFromPoint(0, 0)`.
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..MONITORINFO::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return ScreenRect {
                left: info.rcMonitor.left,
                top: info.rcMonitor.top,
                right: info.rcMonitor.right,
                bottom: info.rcMonitor.bottom,
            };
        }
    }
    ScreenRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    }
}

/// Broadcasts `"TaskbarCreated"` so running tray applications re-register their notification icons.
pub fn broadcast_taskbar_created() {
    let name = to_wide("TaskbarCreated");
    // SAFETY: Registers global `"TaskbarCreated"` message and broadcasts asynchronously.
    unsafe {
        let msg = RegisterWindowMessageW(PCWSTR(name.as_ptr()));
        if msg != 0 {
            let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Registers `desktop_hwnd` as the Windows desktop shell window (`SetShellWindow`).
pub fn register_shell_window(desktop_hwnd: HWND) {
    call_user32_hwnd_fn(b"SetShellWindow\0", desktop_hwnd);
}

/// Registers `taskbar_hwnd` as the Windows task manager/taskbar window (`SetTaskmanWindow`).
pub fn register_taskman_window(taskbar_hwnd: HWND) {
    call_user32_hwnd_fn(b"SetTaskmanWindow\0", taskbar_hwnd);
}

/// Registers `hwnd` to receive `SHELLHOOK` window lifecycle events and returns the message ID.
#[must_use]
pub fn register_shell_hook(hwnd: HWND) -> u32 {
    let name = to_wide("SHELLHOOK");
    // SAFETY: Registers shell hook window and `"SHELLHOOK"` window message.
    unsafe {
        let _ = RegisterShellHookWindow(hwnd);
        RegisterWindowMessageW(PCWSTR(name.as_ptr()))
    }
}

/// Activates `hwnd` (restoring if minimized), or minimizes it if already active in foreground.
pub fn activate_or_toggle_window(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: Standard window activation / minimization toggle.
    unsafe {
        let fg = GetForegroundWindow();
        if fg == hwnd && !IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        } else {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Posts a `WM_SYSCOMMAND` (e.g. `SC_CLOSE`, `SC_MINIMIZE`, `SC_MAXIMIZE`) to `hwnd`,
/// gracefully ignoring UIPI `ERROR_ACCESS_DENIED` on elevated windows.
pub fn send_window_syscommand(hwnd: HWND, cmd: usize) {
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: Asynchronous `PostMessageW`; UIPI denial is non-fatal and intentionally ignored.
    let _ = unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(cmd), LPARAM(0)) };
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: `DWMWA_CLOAKED` writes a 4-byte `u32` bitmask into `cloaked`.
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            std::ptr::from_mut(&mut cloaked).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

fn call_user32_hwnd_fn(proc_name_nul: &[u8], hwnd: HWND) {
    let dll = to_wide("user32.dll");
    // SAFETY: `user32.dll` is always loaded in GUI processes; resolves undocumented Win32 shell
    // registration functions `SetShellWindow`/`SetTaskmanWindow` (`fn(HWND) -> BOOL`).
    unsafe {
        let Ok(hmod) = GetModuleHandleW(PCWSTR(dll.as_ptr())) else {
            return;
        };
        if let Some(addr) = GetProcAddress(hmod, PCSTR(proc_name_nul.as_ptr())) {
            type SetHwndFn = unsafe extern "system" fn(HWND) -> BOOL;
            let func: SetHwndFn = std::mem::transmute(addr);
            let _ = func(hwnd);
        }
    }
}
