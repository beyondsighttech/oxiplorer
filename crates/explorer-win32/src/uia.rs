//! Windows UI Automation live screen-reader announcements (`UiaRaiseNotificationEvent`)
//! and accessible control naming (`IAccPropServices::SetHwndPropStr`).

use windows::core::{BSTR, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{
    CLSID_AccPropServices, IAccPropServices, NotificationKind_ActionCompleted,
    NotificationProcessing_ImportantMostRecent, UiaHostProviderFromHwnd, UiaRaiseNotificationEvent,
    PROPID_ACC_NAME,
};
use windows::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};

use crate::window::to_wide;
use crate::Win32Result;

/// Emits non-intrusive screen-reader announcements via UIA without stealing keyboard focus.
pub struct UiaAnnouncer;

impl UiaAnnouncer {
    /// Announces `message` on `hwnd` to NVDA, JAWS, and Narrator via `UiaRaiseNotificationEvent`.
    pub fn announce(hwnd: HWND, message: &str) {
        if hwnd.0.is_null() || message.is_empty() {
            return;
        }
        // SAFETY: `hwnd` is a valid non-null window handle; `UiaHostProviderFromHwnd` returns
        // an owned COM interface released cleanly on drop.
        let Ok(provider) = (unsafe { UiaHostProviderFromHwnd(hwnd) }) else {
            return;
        };
        let display = BSTR::from(message);
        let activity = BSTR::from("rexplorer");
        // SAFETY: `provider`, `display`, and `activity` are valid COM/BSTR values.
        let _ = unsafe {
            UiaRaiseNotificationEvent(
                &provider,
                NotificationKind_ActionCompleted,
                NotificationProcessing_ImportantMostRecent,
                &display,
                &activity,
            )
        };
    }
}

/// Sets the MSAA/UIA accessible `Name` property (`PROPID_ACC_NAME`) on a Win32 control HWND
/// without modifying its visible text content (essential for `Edit`, `SysListView32`,
/// `SysTreeView32`, `SysTabControl32`, and `msctls_statusbar32`).
pub fn set_accessible_name(hwnd: HWND, name: &str) -> Win32Result<()> {
    if hwnd.0.is_null() {
        return Ok(());
    }
    // SAFETY: COM is initialized on the UI STA thread; `CLSID_AccPropServices` is an in-proc
    // Windows accessibility annotation server.
    let svc: IAccPropServices =
        unsafe { CoCreateInstance(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER) }?;
    let wide = to_wide(name);
    // SAFETY: `hwnd` is non-null and `wide` is NUL-terminated UTF-16.
    unsafe {
        svc.SetHwndPropStr(
            hwnd,
            OBJID_CLIENT.0 as u32,
            CHILDID_SELF,
            PROPID_ACC_NAME,
            PCWSTR(wide.as_ptr()),
        )
    }?;
    Ok(())
}
