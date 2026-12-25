//! Windows UI Automation live screen-reader announcements (`UiaRaiseNotificationEvent`)
//! and accessible control naming (`IAccPropServices::SetHwndPropStr` + UIA3
//! `ProviderOptions_OverrideProvider` for native Win32 controls such as `Button` and `Edit`).

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{implement, Error, IUnknown, BSTR, PCWSTR, VARIANT};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{
    CLSID_AccPropServices, IAccPropServices, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, NotificationKind_ActionCompleted,
    NotificationProcessing_ImportantMostRecent, NotifyWinEvent, ProviderOptions,
    ProviderOptions_OverrideProvider, ProviderOptions_ServerSideProvider, UIA_NamePropertyId,
    UiaHostProviderFromHwnd, UiaRaiseNotificationEvent, UiaReturnRawElementProvider,
    UiaRootObjectId, PROPID_ACC_NAME, UIA_PATTERN_ID, UIA_PROPERTY_ID,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, CHILDID_SELF, EVENT_OBJECT_NAMECHANGE, OBJID_CLIENT, WM_GETOBJECT, WM_NCDESTROY,
};

use crate::window::{from_wide, to_wide};
use crate::Win32Result;

const UIA_NAME_SUBCLASS_ID: usize = 0x4F58_494E; // "OXIN"

thread_local! {
    static ACCESSIBLE_NAMES: RefCell<HashMap<isize, String>> = RefCell::new(HashMap::new());
}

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
        let activity = BSTR::from("OxiPlorer");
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

/// Sets the MSAA and UIA3 accessible `Name` property on a Win32 control HWND without modifying
/// its visible caption/text content.
///
/// Uses both `IAccPropServices::SetHwndPropStr(PROPID_ACC_NAME)` (for MSAA/UIA2) and a
/// lightweight `ProviderOptions_OverrideProvider` subclass overriding `UIA_NamePropertyId`
/// (necessary because Win32 `Button` and `Edit` UIA3 proxies ignore `PROPID_ACC_NAME`).
pub fn set_accessible_name(hwnd: HWND, name: &str) -> Win32Result<()> {
    if hwnd.0.is_null() {
        return Ok(());
    }
    // SAFETY: COM is initialized on the UI STA thread; `CLSID_AccPropServices` is an in-proc
    // Windows accessibility annotation server.
    if let Ok(svc) = unsafe {
        CoCreateInstance::<_, IAccPropServices>(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER)
    } {
        let wide = to_wide(name);
        // SAFETY: `hwnd` is non-null and `wide` is NUL-terminated UTF-16.
        let _ = unsafe {
            svc.SetHwndPropStr(
                hwnd,
                OBJID_CLIENT.0 as u32,
                CHILDID_SELF,
                PROPID_ACC_NAME,
                PCWSTR(wide.as_ptr()),
            )
        };
    }

    // `SysListView32` installs its own `WM_GETOBJECT` O(1) `IGridProvider` override and already
    // honors `PROPID_ACC_NAME` + window title, so skip adding a second `WM_GETOBJECT` subclass there.
    let mut cls_buf = [0u16; 64];
    // SAFETY: Read-only class name query into stack buffer.
    let cls_len = unsafe { GetClassNameW(hwnd, &mut cls_buf) } as usize;
    let cls_name = from_wide(&cls_buf[..cls_len.min(cls_buf.len())]);
    if cls_name.eq_ignore_ascii_case("SysListView32") {
        return Ok(());
    }

    // Store the accessible name in thread-local state and ensure our UIA override subclass is
    // attached once (cleaned up automatically on `WM_NCDESTROY`).
    let key = hwnd.0 as isize;
    let (needs_install, changed) = ACCESSIBLE_NAMES.with(|map| {
        let mut m = map.borrow_mut();
        match m.get(&key) {
            Some(prev) => {
                let changed = prev != name;
                if changed {
                    m.insert(key, name.to_string());
                }
                (false, changed)
            }
            None => {
                m.insert(key, name.to_string());
                (true, false)
            }
        }
    });
    if needs_install {
        // SAFETY: Attaches our `WM_GETOBJECT` override subclass to live `hwnd`.
        let ok = unsafe {
            SetWindowSubclass(hwnd, Some(uia_name_subclass_proc), UIA_NAME_SUBCLASS_ID, 0)
        }
        .as_bool();
        if !ok {
            ACCESSIBLE_NAMES.with(|map| {
                map.borrow_mut().remove(&key);
            });
        }
    } else if changed {
        // SAFETY: Notifies NVDA/JAWS/Narrator of the live name update without stealing focus.
        unsafe {
            NotifyWinEvent(
                EVENT_OBJECT_NAMECHANGE,
                hwnd,
                OBJID_CLIENT.0,
                CHILDID_SELF as i32,
            );
        }
    }
    Ok(())
}

#[implement(IRawElementProviderSimple)]
struct UiaNameOverrideProvider {
    hwnd: HWND,
    name: String,
}

impl IRawElementProviderSimple_Impl for UiaNameOverrideProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions(
            ProviderOptions_ServerSideProvider.0 | ProviderOptions_OverrideProvider.0,
        ))
    }

    fn GetPatternProvider(&self, _patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        if propertyid == UIA_NamePropertyId {
            Ok(VARIANT::from(BSTR::from(self.name.as_str())))
        } else {
            Ok(VARIANT::default())
        }
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        // SAFETY: Delegates ControlType, patterns, focusability, and children to native Win32 proxy.
        unsafe { UiaHostProviderFromHwnd(self.hwnd) }
    }
}

unsafe extern "system" fn uia_name_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    if msg == WM_GETOBJECT && lparam.0 as i32 == UiaRootObjectId {
        let maybe_name = ACCESSIBLE_NAMES.with(|map| map.borrow().get(&(hwnd.0 as isize)).cloned());
        if let Some(name) = maybe_name {
            let provider: IRawElementProviderSimple = UiaNameOverrideProvider { hwnd, name }.into();
            // SAFETY: Standard UIA `WM_GETOBJECT` response returning our override provider.
            return unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &provider) };
        }
    }
    if msg == WM_NCDESTROY {
        ACCESSIBLE_NAMES.with(|map| {
            map.borrow_mut().remove(&(hwnd.0 as isize));
        });
        // SAFETY: Removes subclass before window teardown completes.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(uia_name_subclass_proc), uid_subclass) };
    }
    // SAFETY: Chains all other messages to the native Win32 control window procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
