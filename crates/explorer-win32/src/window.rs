//! COM/OLE STA guard, UTF-16 helpers, PerMonitorV2 DPI scaling, fonts, and Win32 window helpers.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::Once;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_QUALITY, FF_DONTCARE,
    FW_NORMAL, FW_SEMIBOLD, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES,
    ICC_TAB_CLASSES, ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT, HMENU, WINDOW_EX_STYLE, WNDCLASSEXW, WNDPROC, WS_OVERLAPPEDWINDOW,
};

use crate::{Win32Error, Win32Result};

/// RAII guard initializing COM STA + OLE (for Shell COM, UIA, and Drag & Drop).
pub struct ComStaGuard {
    should_uninit: bool,
}

impl ComStaGuard {
    /// Initializes OLE/COM STA on the current thread.
    pub fn init() -> Win32Result<Self> {
        // SAFETY: `OleInitialize(None)` is thread-local and safe to call on any STA thread.
        let res = unsafe { OleInitialize(None) };
        match res {
            Ok(()) => Ok(Self {
                should_uninit: true,
            }),
            Err(e) if e.code().0 == -2_147_417_850i32 => {
                // RPC_E_CHANGED_MODE: COM already initialized in another mode on this thread.
                Ok(Self {
                    should_uninit: false,
                })
            }
            Err(e) => Err(Win32Error::Windows(e)),
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches the successful `OleInitialize` call on this thread.
            unsafe { OleUninitialize() };
        }
    }
}

/// Ensures ComCtl32 v6 common controls (`SysListView32`, `SysTreeView32`, `SysTabControl32`,
/// status/tool bars) are registered once per process.
pub fn init_common_controls() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES
                | ICC_TREEVIEW_CLASSES
                | ICC_TAB_CLASSES
                | ICC_BAR_CLASSES
                | ICC_STANDARD_CLASSES,
        };
        // SAFETY: `icc` has the exact struct size required by `InitCommonControlsEx`.
        let _ = unsafe { InitCommonControlsEx(&icc) };
    });
}

/// Encodes a Rust `&str` into a NUL-terminated UTF-16 vector.
#[must_use]
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encodes an `&OsStr` into a NUL-terminated UTF-16 vector.
#[must_use]
pub fn os_to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Decodes a NUL-terminated UTF-16 buffer into a Rust `String`.
#[must_use]
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Returns the current executable module `HINSTANCE`.
#[must_use]
pub fn current_hinstance() -> HINSTANCE {
    // SAFETY: `GetModuleHandleW(None)` returns the current module handle without owning it.
    unsafe { GetModuleHandleW(None) }
        .map(HINSTANCE::from)
        .unwrap_or_default()
}

/// Registers a Win32 window class, ignoring "class already exists".
pub fn register_window_class(class_name: &str, wnd_proc: WNDPROC) -> Win32Result<()> {
    let wide = to_wide(class_name);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: wnd_proc,
        hInstance: current_hinstance(),
        lpszClassName: PCWSTR(wide.as_ptr()),
        ..WNDCLASSEXW::default()
    };
    // SAFETY: `wc` is fully initialized with valid `lpszClassName` for the duration of the call.
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let err = windows::core::Error::from_win32();
        // ERROR_CLASS_ALREADY_EXISTS (1410) is benign.
        if err.code().0 as u32 != 0x8007_0582 {
            return Err(Win32Error::Windows(err));
        }
    }
    Ok(())
}

/// Creates a hidden top-level helper window (useful for IPC/UIA/control hosting and tests).
pub fn create_hidden_message_window(class_name: &str) -> Win32Result<HWND> {
    extern "system" fn default_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: Standard Win32 default window procedure forwarding.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    register_window_class(class_name, Some(default_proc))?;
    let wide_class = to_wide(class_name);
    let wide_title = to_wide(class_name);
    // SAFETY: Registered class name and title are valid NUL-terminated UTF-16 strings.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(wide_class.as_ptr()),
            PCWSTR(wide_title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            400,
            300,
            HWND::default(),
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }?;
    Ok(hwnd)
}

/// Destroys a Win32 window handle if non-null.
pub fn destroy_window(hwnd: HWND) {
    if !hwnd.0.is_null() {
        // SAFETY: Caller passes a valid HWND created on the current thread.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

/// Scales a 96-DPI pixel measurement to `dpi`.
#[must_use]
pub const fn scale_dpi(px: i32, dpi: u32) -> i32 {
    let eff = if dpi == 0 { 96 } else { dpi };
    ((px as i64 * eff as i64) + 48) as i32 / 96
}

/// Queries the effective DPI for `hwnd`, defaulting to 96 if unavailable.
#[must_use]
pub fn window_dpi(hwnd: HWND) -> u32 {
    if hwnd.0.is_null() {
        return 96;
    }
    // SAFETY: `GetDpiForWindow` safely accepts any HWND and returns 0 if invalid.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

/// Creates a DPI-scaled Segoe UI Variable / Segoe UI font handle (`DeleteObject` when done).
#[must_use]
pub fn create_ui_font(dpi: u32, pt: i32, bold: bool) -> HFONT {
    let eff = if dpi == 0 { 96 } else { dpi } as i32;
    let height = -((pt * eff + 36) / 72);
    let weight = if bold { FW_SEMIBOLD.0 } else { FW_NORMAL.0 } as i32;
    let face = to_wide("Segoe UI Variable Text");
    // SAFETY: `face` is a valid NUL-terminated UTF-16 string; GDI falls back cleanly on Win10.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            DEFAULT_QUALITY.0 as u32,
            FF_DONTCARE.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

/// Deletes a GDI font handle safely when non-null.
pub fn delete_font(font: HFONT) {
    if !font.0.is_null() {
        // SAFETY: Caller relinquishes ownership of a valid HFONT from `create_ui_font`.
        let _ = unsafe { DeleteObject(font) };
    }
}
