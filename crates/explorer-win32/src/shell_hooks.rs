//! Monitor work-area and stock Windows taskbar rectangle queries for Start Menu positioning.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};

/// Integer screen rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    /// Left X coordinate.
    pub left: i32,
    /// Top Y coordinate.
    pub top: i32,
    /// Right X coordinate (exclusive).
    pub right: i32,
    /// Bottom Y coordinate (exclusive).
    pub bottom: i32,
}

/// Returns the bounding rectangle of the primary monitor.
#[must_use]
pub fn primary_monitor_rect() -> MonitorRect {
    // SAFETY: Queries primary monitor rectangle via `MonitorFromPoint(0, 0)`.
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..MONITORINFO::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return MonitorRect {
                left: info.rcMonitor.left,
                top: info.rcMonitor.top,
                right: info.rcMonitor.right,
                bottom: info.rcMonitor.bottom,
            };
        }
    }
    MonitorRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    }
}

/// Returns the usable work area of the primary monitor (excluding stock taskbar / docked AppBars).
#[must_use]
pub fn primary_work_area() -> MonitorRect {
    // SAFETY: Queries primary monitor usable work area via `MonitorFromPoint(0, 0)`.
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..MONITORINFO::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return MonitorRect {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            };
        }
    }
    primary_monitor_rect()
}

/// Returns the screen rectangle of the stock Windows taskbar (`Shell_TrayWnd`), if present.
#[must_use]
pub fn stock_taskbar_rect() -> Option<MonitorRect> {
    // SAFETY: Read-only lookup and bounding-rect query on stock Windows taskbar.
    unsafe {
        let hwnd = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()?;
        let mut rc = RECT::default();
        GetWindowRect(hwnd, &mut rc).ok()?;
        Some(MonitorRect {
            left: rc.left,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
        })
    }
}
