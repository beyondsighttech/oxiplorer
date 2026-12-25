//! Windows 11 Light/Dark theme detection, High Contrast respect, and DWM Mica styling.

use std::ffi::c_void;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_SYSTEMBACKDROP_TYPE,
};
use windows::Win32::Graphics::Gdi::{
    GetSysColor, COLOR_3DFACE, COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_WINDOW, COLOR_WINDOWTEXT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::window::to_wide;

/// RGB color palette (`COLORREF` `0x00BBGGRR`) for active UI chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    /// Main surface/list background.
    pub window_bg: COLORREF,
    /// Primary foreground text color.
    pub window_fg: COLORREF,
    /// Secondary chrome/toolbar/taskbar surface background.
    pub chrome_bg: COLORREF,
    /// Button/accent foreground color.
    pub chrome_fg: COLORREF,
    /// Selection highlight fill.
    pub accent_bg: COLORREF,
    /// Selection highlight text.
    pub accent_fg: COLORREF,
}

/// Snapshot of active Windows theme and High Contrast state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeState {
    /// `true` when Windows dark app mode is active (and High Contrast is off).
    pub dark_mode: bool,
    /// `true` when Windows High Contrast mode (`HCF_HIGHCONTRASTON`) is active.
    pub high_contrast: bool,
    /// Active system or Win 11 light/dark color palette.
    pub colors: ThemeColors,
}

impl ThemeState {
    /// Returns `true` when custom Win 11 dark/light chrome styling should be applied.
    /// Always `false` under Windows High Contrast so system contrast colors win.
    #[must_use]
    pub const fn use_custom_chrome(&self) -> bool {
        !self.high_contrast
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

/// Detects current Windows Light/Dark preference and High Contrast state.
#[must_use]
pub fn detect_theme() -> ThemeState {
    let high_contrast = is_high_contrast();
    if high_contrast {
        return ThemeState {
            dark_mode: false,
            high_contrast: true,
            colors: system_colors(),
        };
    }

    let dark_mode = !apps_use_light_theme();
    let colors = if dark_mode {
        ThemeColors {
            window_bg: rgb(0x19, 0x19, 0x19),
            window_fg: rgb(0xF3, 0xF3, 0xF3),
            chrome_bg: rgb(0x20, 0x20, 0x20),
            chrome_fg: rgb(0xF3, 0xF3, 0xF3),
            accent_bg: rgb(0x00, 0x67, 0xC0),
            accent_fg: rgb(0xFF, 0xFF, 0xFF),
        }
    } else {
        ThemeColors {
            window_bg: rgb(0xFF, 0xFF, 0xFF),
            window_fg: rgb(0x1A, 0x1A, 0x1A),
            chrome_bg: rgb(0xF3, 0xF3, 0xF3),
            chrome_fg: rgb(0x1A, 0x1A, 0x1A),
            accent_bg: rgb(0x00, 0x67, 0xC0),
            accent_fg: rgb(0xFF, 0xFF, 0xFF),
        }
    };

    ThemeState {
        dark_mode,
        high_contrast: false,
        colors,
    }
}

/// Applies Win 11 DWM dark titlebar, rounded corners, and optional Mica backdrop.
///
/// Strictly skips custom DWM overrides when High Contrast is active.
pub fn apply_window_theme(hwnd: HWND, theme: &ThemeState, use_mica: bool) {
    if hwnd.0.is_null() {
        return;
    }

    if theme.high_contrast {
        // Clear custom DWM dark mode and Mica backdrop so live High Contrast toggles take effect immediately.
        let dark_off: i32 = 0;
        // SAFETY: `dark_off` is a 4-byte `BOOL` matching `DWMWA_USE_IMMERSIVE_DARK_MODE`.
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark_off as *const i32).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            )
        };
        if use_mica {
            // DWMSBT_NONE = 1 clears Mica backdrop on Win 11 22H2+.
            let backdrop = DWM_SYSTEMBACKDROP_TYPE(1);
            // SAFETY: `backdrop` is a 4-byte `DWM_SYSTEMBACKDROP_TYPE` value.
            let _ = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    std::ptr::from_ref(&backdrop).cast::<c_void>(),
                    std::mem::size_of_val(&backdrop) as u32,
                )
            };
        }
        return;
    }

    let dark_val: i32 = i32::from(theme.dark_mode);
    // SAFETY: `dark_val` is a 4-byte `BOOL` matching `DWMWA_USE_IMMERSIVE_DARK_MODE`.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const i32).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        )
    };

    let corner = DWMWCP_ROUND;
    // SAFETY: `corner` is a valid `DWM_WINDOW_CORNER_PREFERENCE` enum value.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&corner).cast::<c_void>(),
            std::mem::size_of_val(&corner) as u32,
        )
    };

    if use_mica {
        // DWMSBT_MAINWINDOW = 2 (Mica on Win 11 22H2+; silently ignored on Win 10).
        let backdrop = DWM_SYSTEMBACKDROP_TYPE(2);
        // SAFETY: `backdrop` is a 4-byte `DWM_SYSTEMBACKDROP_TYPE` value.
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                std::ptr::from_ref(&backdrop).cast::<c_void>(),
                std::mem::size_of_val(&backdrop) as u32,
            )
        };
    }
}

/// Applies Explorer visual theme (`"DarkMode_Explorer"` / `"Explorer"`) to a child Win32 control.
///
/// Resets custom visual styles under Windows High Contrast so system contrast colors take effect.
pub fn apply_control_theme(hwnd: HWND, theme: &ThemeState) {
    if hwnd.0.is_null() {
        return;
    }
    if theme.high_contrast {
        // SAFETY: `hwnd` is non-null; passing NULL restores default High Contrast theming.
        let _ = unsafe { SetWindowTheme(hwnd, PCWSTR::null(), PCWSTR::null()) };
        return;
    }
    let name = if theme.dark_mode {
        to_wide("DarkMode_Explorer")
    } else {
        to_wide("Explorer")
    };
    // SAFETY: `hwnd` is non-null and `name` is NUL-terminated UTF-16.
    let _ = unsafe { SetWindowTheme(hwnd, PCWSTR(name.as_ptr()), PCWSTR::null()) };
}

/// Enables dark Win32 context menus via optional `uxtheme.dll` ordinals #135/#136 (Win10 1903+).
/// Resets to default/light when High Contrast is active.
pub fn init_app_dark_mode_menus(dark: bool) {
    let allow_dark = dark && !is_high_contrast();
    let dll = to_wide("uxtheme.dll");
    // SAFETY: Loading system `uxtheme.dll` and resolving documented Win10/11 dark-mode ordinals
    // #135 (`SetPreferredAppMode`) and #136 (`FlushMenuThemes`) with null checks.
    unsafe {
        let Ok(module) = LoadLibraryW(PCWSTR(dll.as_ptr())) else {
            return;
        };
        if let Some(proc_135) = GetProcAddress(module, PCSTR(135usize as *const u8)) {
            type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
            let func: SetPreferredAppModeFn = std::mem::transmute(proc_135);
            // AllowDark = 1, Default = 0
            let _ = func(i32::from(allow_dark));
        }
        if let Some(proc_136) = GetProcAddress(module, PCSTR(136usize as *const u8)) {
            type FlushMenuThemesFn = unsafe extern "system" fn();
            let func: FlushMenuThemesFn = std::mem::transmute(proc_136);
            func();
        }
    }
}

fn is_high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..HIGHCONTRASTW::default()
    };
    // SAFETY: `hc` has valid `cbSize` matching `HIGHCONTRASTW`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&mut hc as *mut HIGHCONTRASTW).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && (hc.dwFlags & HCF_HIGHCONTRASTON) != Default::default()
}

fn apps_use_light_theme() -> bool {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = to_wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: Valid NUL-terminated registry paths and 4-byte output buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        data != 0
    } else {
        true
    }
}

fn system_colors() -> ThemeColors {
    // SAFETY: `GetSysColor` is read-only and accepts valid `SYS_COLOR_INDEX` values.
    unsafe {
        ThemeColors {
            window_bg: COLORREF(GetSysColor(COLOR_WINDOW)),
            window_fg: COLORREF(GetSysColor(COLOR_WINDOWTEXT)),
            chrome_bg: COLORREF(GetSysColor(COLOR_3DFACE)),
            chrome_fg: COLORREF(GetSysColor(COLOR_BTNTEXT)),
            accent_bg: COLORREF(GetSysColor(COLOR_HIGHLIGHT)),
            accent_fg: COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT)),
        }
    }
}

/// Returns the system button face color for classic controls.
#[must_use]
pub fn sys_btn_face() -> COLORREF {
    // SAFETY: `GetSysColor` is read-only.
    COLORREF(unsafe { GetSysColor(COLOR_BTNFACE) })
}
