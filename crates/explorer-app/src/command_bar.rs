//! Accessible Win 11 command bar buttons (New Folder, Cut, Copy, Paste, Rename, Delete,
//! Sort, View, ZIP Compress/Extract, Recycle Restore/Empty).

use explorer_win32::theme::{apply_control_theme, ThemeState};
use explorer_win32::uia::set_accessible_name;
use explorer_win32::window::{current_hinstance, to_wide};
use explorer_win32::Win32Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, MoveWindow, SendMessageW, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};

pub const ID_CMD_NEW_FOLDER: usize = 2201;
pub const ID_CMD_NEW_FILE: usize = 2202;
pub const ID_CMD_CUT: usize = 2203;
pub const ID_CMD_COPY: usize = 2204;
pub const ID_CMD_PASTE: usize = 2205;
pub const ID_CMD_RENAME: usize = 2206;
pub const ID_CMD_DELETE: usize = 2207;
pub const ID_CMD_SORT: usize = 2208;
pub const ID_CMD_VIEW: usize = 2209;
pub const ID_CMD_ZIP: usize = 2210;
pub const ID_CMD_UNZIP: usize = 2211;
pub const ID_CMD_RECYCLE_RESTORE: usize = 2212;

const BUTTON_SPECS: [(usize, &str, i32); 12] = [
    (ID_CMD_NEW_FOLDER, "New Folder", 84),
    (ID_CMD_NEW_FILE, "New File", 68),
    (ID_CMD_CUT, "Cut", 44),
    (ID_CMD_COPY, "Copy", 50),
    (ID_CMD_PASTE, "Paste", 52),
    (ID_CMD_RENAME, "Rename", 62),
    (ID_CMD_DELETE, "Delete", 56),
    (ID_CMD_SORT, "Sort", 48),
    (ID_CMD_VIEW, "View", 48),
    (ID_CMD_ZIP, "ZIP", 42),
    (ID_CMD_UNZIP, "Extract", 58),
    (ID_CMD_RECYCLE_RESTORE, "Restore", 64),
];

/// Accessible row of Win32 command buttons for common file actions.
pub struct CommandBar {
    buttons: Vec<(HWND, i32)>,
}

impl CommandBar {
    /// Creates all command bar buttons with accessible labels.
    pub fn create(parent: HWND, theme: &ThemeState, font: HFONT) -> Win32Result<Self> {
        let cls = to_wide("BUTTON");
        let mut buttons = Vec::with_capacity(BUTTON_SPECS.len());
        for &(id, label, base_w) in &BUTTON_SPECS {
            let wide = to_wide(label);
            // SAFETY: Standard Win32 child pushbutton creation.
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(cls.as_ptr()),
                    PCWSTR(wide.as_ptr()),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
                    0,
                    0,
                    base_w,
                    26,
                    parent,
                    HMENU(id as *mut _),
                    current_hinstance(),
                    None,
                )
            }?;
            let _ = set_accessible_name(hwnd, label);
            buttons.push((hwnd, base_w));
        }

        let bar = Self { buttons };
        bar.set_font(font);
        bar.apply_theme(theme);
        Ok(bar)
    }

    /// Updates UI font for all command bar buttons.
    pub fn set_font(&self, font: HFONT) {
        if font.0.is_null() {
            return;
        }
        for &(hwnd, _) in &self.buttons {
            // SAFETY: Valid child HWND and live HFONT.
            unsafe {
                let _ = SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
    }

    /// Applies Win 11 light/dark theme respecting High Contrast.
    pub fn apply_theme(&self, theme: &ThemeState) {
        for &(hwnd, _) in &self.buttons {
            apply_control_theme(hwnd, theme);
        }
    }

    /// Lays out visible command buttons left-to-right within `[x, y, width, height]`.
    pub fn layout(&self, x: i32, y: i32, width: i32, height: i32, dpi: u32) {
        let mut cx = x;
        let gap = 4;
        for &(hwnd, base_w) in &self.buttons {
            let w = explorer_win32::window::scale_dpi(base_w, dpi);
            let clamped_w = w.min((x + width - cx).max(0));
            // SAFETY: Positions owned child button inside parent client area.
            unsafe {
                let _ = MoveWindow(hwnd, cx, y, clamped_w, height, true);
            }
            cx += w + gap;
        }
    }
}
