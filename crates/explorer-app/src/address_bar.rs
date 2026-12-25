//! Navigation buttons (Back/Forward/Up/Refresh), editable `"Address bar"` with
//! `SHAutoComplete`, and `"Search current folder"` filter/search box.

use explorer_win32::theme::{apply_control_theme, ThemeState};
use explorer_win32::uia::set_accessible_name;
use explorer_win32::window::{current_hinstance, from_wide, to_wide};
use explorer_win32::Win32Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{SHAutoComplete, SHACF_FILESYS_DIRS};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetWindowTextLengthW, GetWindowTextW, MoveWindow, SendMessageW,
    SetWindowTextW, ES_AUTOHSCROLL, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT, WS_BORDER,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};

pub const ID_BTN_BACK: usize = 2101;
pub const ID_BTN_FORWARD: usize = 2102;
pub const ID_BTN_UP: usize = 2103;
pub const ID_BTN_REFRESH: usize = 2104;
pub const ID_EDIT_ADDRESS: usize = 2105;
pub const ID_EDIT_SEARCH: usize = 2106;

/// Combined navigation strip: Back/Forward/Up/Refresh + Address bar + Search current folder.
pub struct AddressBar {
    back_btn: HWND,
    fwd_btn: HWND,
    up_btn: HWND,
    refresh_btn: HWND,
    address_edit: HWND,
    search_edit: HWND,
}

impl AddressBar {
    /// Creates all navigation buttons, `"Address bar"` Edit (with `SHAutoComplete`), and
    /// `"Search current folder"` Edit control.
    pub fn create(parent: HWND, theme: &ThemeState, font: HFONT) -> Win32Result<Self> {
        let back_btn = create_btn(parent, ID_BTN_BACK, "\u{2190}", "Back")?;
        let fwd_btn = create_btn(parent, ID_BTN_FORWARD, "\u{2192}", "Forward")?;
        let up_btn = create_btn(parent, ID_BTN_UP, "\u{2191}", "Up")?;
        let refresh_btn = create_btn(parent, ID_BTN_REFRESH, "\u{21BB}", "Refresh")?;

        let edit_cls = to_wide("EDIT");
        let empty = to_wide("");
        let edit_style = WINDOW_STYLE(
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_BORDER.0 | (ES_AUTOHSCROLL as u32),
        );

        // SAFETY: Creates standard native Win32 Edit control for Address bar.
        let address_edit = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(edit_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                edit_style,
                0,
                0,
                300,
                26,
                parent,
                HMENU(ID_EDIT_ADDRESS as *mut _),
                current_hinstance(),
                None,
            )
        }?;

        // SAFETY: Creates standard native Win32 Edit control for Search current folder.
        let search_edit = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(edit_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                edit_style,
                0,
                0,
                200,
                26,
                parent,
                HMENU(ID_EDIT_SEARCH as *mut _),
                current_hinstance(),
                None,
            )
        }?;

        // Enable Windows filesystem directory autocomplete on the Address bar.
        // SAFETY: `address_edit` is a valid Win32 EDIT HWND on a COM STA thread.
        let _ = unsafe { SHAutoComplete(address_edit, SHACF_FILESYS_DIRS) };

        let cue = to_wide("Search current folder (Enter for recursive)");
        // SAFETY: Sets accessible cue banner text on ComCtl32 v6 EDIT control.
        unsafe {
            let _ = SendMessageW(
                search_edit,
                EM_SETCUEBANNER,
                WPARAM(1),
                LPARAM(cue.as_ptr() as isize),
            );
        }

        let bar = Self {
            back_btn,
            fwd_btn,
            up_btn,
            refresh_btn,
            address_edit,
            search_edit,
        };
        bar.set_font(font);
        bar.apply_theme(theme);
        let _ = set_accessible_name(address_edit, "Address bar");
        let _ = set_accessible_name(search_edit, "Search current folder");
        Ok(bar)
    }

    /// Returns the `"Address bar"` Edit HWND.
    #[must_use]
    pub const fn address_hwnd(&self) -> HWND {
        self.address_edit
    }

    /// Returns the `"Search current folder"` Edit HWND.
    #[must_use]
    pub const fn search_hwnd(&self) -> HWND {
        self.search_edit
    }

    /// Applies UI font to all child controls in the address bar strip.
    pub fn set_font(&self, font: HFONT) {
        if font.0.is_null() {
            return;
        }
        for h in [
            self.back_btn,
            self.fwd_btn,
            self.up_btn,
            self.refresh_btn,
            self.address_edit,
            self.search_edit,
        ] {
            // SAFETY: Valid child HWND and live HFONT.
            unsafe {
                let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
    }

    /// Applies theme respecting High Contrast.
    pub fn apply_theme(&self, theme: &ThemeState) {
        for h in [
            self.back_btn,
            self.fwd_btn,
            self.up_btn,
            self.refresh_btn,
            self.address_edit,
            self.search_edit,
        ] {
            apply_control_theme(h, theme);
        }
    }

    /// Arranges Back/Forward/Up/Refresh, Address bar, and Search box horizontally.
    pub fn layout(&self, x: i32, y: i32, width: i32, height: i32) {
        let btn_w = height.max(26);
        let gap = 4;
        let nav_total = btn_w * 4 + gap * 4;
        let remaining = (width - nav_total - gap).max(160);
        let search_w = (remaining / 3).clamp(140, 280);
        let addr_w = (remaining - search_w - gap).max(100);

        // SAFETY: Resizes owned child controls inside parent client area.
        unsafe {
            let mut cx = x;
            let _ = MoveWindow(self.back_btn, cx, y, btn_w, height, true);
            cx += btn_w + gap;
            let _ = MoveWindow(self.fwd_btn, cx, y, btn_w, height, true);
            cx += btn_w + gap;
            let _ = MoveWindow(self.up_btn, cx, y, btn_w, height, true);
            cx += btn_w + gap;
            let _ = MoveWindow(self.refresh_btn, cx, y, btn_w, height, true);
            cx += btn_w + gap;
            let _ = MoveWindow(self.address_edit, cx, y, addr_w, height, true);
            cx += addr_w + gap;
            let _ = MoveWindow(self.search_edit, cx, y, search_w, height, true);
        }
    }

    /// Updates displayed address bar path string.
    pub fn set_address_text(&self, text: &str) {
        let wide = to_wide(text);
        // SAFETY: `address_edit` is a valid Edit HWND and `wide` is NUL-terminated.
        let _ = unsafe { SetWindowTextW(self.address_edit, PCWSTR(wide.as_ptr())) };
    }

    /// Reads the current address bar text.
    #[must_use]
    pub fn address_text(&self) -> String {
        read_edit_text(self.address_edit)
    }

    /// Reads the current search box text.
    #[must_use]
    pub fn search_text(&self) -> String {
        read_edit_text(self.search_edit)
    }

    /// Clears the search box text.
    pub fn clear_search(&self) {
        let empty = to_wide("");
        // SAFETY: Valid Edit HWND.
        let _ = unsafe { SetWindowTextW(self.search_edit, PCWSTR(empty.as_ptr())) };
    }

    /// Focuses the `"Address bar"` and selects all text (`Alt+D` / `Ctrl+L` / `F4`).
    pub fn focus_address(&self) {
        // SAFETY: Focuses and selects all text in owned Edit control.
        unsafe {
            let _ = SetFocus(self.address_edit);
            let _ = SendMessageW(self.address_edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
        }
    }

    /// Focuses `"Search current folder"` and selects all text (`Ctrl+F` / `Ctrl+E`).
    pub fn focus_search(&self) {
        // SAFETY: Focuses and selects all text in owned Edit control.
        unsafe {
            let _ = SetFocus(self.search_edit);
            let _ = SendMessageW(self.search_edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
        }
    }
}

fn create_btn(parent: HWND, id: usize, caption: &str, acc_name: &str) -> Win32Result<HWND> {
    let cls = to_wide("BUTTON");
    let text = to_wide(caption);
    // SAFETY: Creates standard accessible Win32 pushbutton.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(text.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
            0,
            0,
            26,
            26,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    }?;
    let _ = set_accessible_name(hwnd, acc_name);
    Ok(hwnd)
}

fn read_edit_text(hwnd: HWND) -> String {
    // SAFETY: Query exact text length so long paths (`longPathAware`) and search queries are never truncated.
    let len_hint = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut buf = vec![0u16; len_hint + 1];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    from_wide(&buf[..len.min(buf.len())])
}
