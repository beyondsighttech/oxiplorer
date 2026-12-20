//! Native Win32 `SysTabControl32` tab bar with accessible New Tab (`+`) and Close Tab (`×`) buttons.

use explorer_core::TabState;
use explorer_win32::theme::{apply_control_theme, ThemeState};
use explorer_win32::uia::set_accessible_name;
use explorer_win32::window::{current_hinstance, to_wide};
use explorer_win32::Win32Result;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    TCIF_TEXT, TCITEMW, TCM_DELETEALLITEMS, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL,
    TCS_FOCUSNEVER, TCS_TABS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, MoveWindow, SendMessageW, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT,
    WS_CHILD, WS_CLIPSIBLINGS, WS_TABSTOP, WS_VISIBLE,
};

pub const ID_TAB_CONTROL: usize = 2001;
pub const ID_BTN_NEW_TAB: usize = 2002;
pub const ID_BTN_CLOSE_TAB: usize = 2003;

/// Accessible Win32 tab strip backed by `SysTabControl32` (`ControlType::Tab` in UIA).
pub struct TabBar {
    tab_hwnd: HWND,
    new_btn: HWND,
    close_btn: HWND,
}

impl TabBar {
    /// Creates the `SysTabControl32` and adjacent `+` / `×` accessible pushbuttons.
    pub fn create(parent: HWND, theme: &ThemeState, font: HFONT) -> Win32Result<Self> {
        let tab_cls = to_wide("SysTabControl32");
        let tab_title = to_wide("Tabs");
        // SAFETY: Valid NUL-terminated UTF-16 class/title and parent HWND.
        let tab_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(tab_cls.as_ptr()),
                PCWSTR(tab_title.as_ptr()),
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_CLIPSIBLINGS.0
                        | WS_TABSTOP.0
                        | TCS_TABS
                        | TCS_FOCUSNEVER,
                ),
                0,
                0,
                400,
                28,
                parent,
                HMENU(ID_TAB_CONTROL as *mut _),
                current_hinstance(),
                None,
            )
        }?;

        let btn_cls = to_wide("BUTTON");
        let plus = to_wide("+");
        // SAFETY: Standard Win32 child pushbutton creation.
        let new_btn = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(plus.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
                0,
                0,
                28,
                26,
                parent,
                HMENU(ID_BTN_NEW_TAB as *mut _),
                current_hinstance(),
                None,
            )
        }?;

        let close = to_wide("\u{00D7}");
        // SAFETY: Standard Win32 child pushbutton creation.
        let close_btn = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(close.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
                0,
                0,
                28,
                26,
                parent,
                HMENU(ID_BTN_CLOSE_TAB as *mut _),
                current_hinstance(),
                None,
            )
        }?;

        let bar = Self {
            tab_hwnd,
            new_btn,
            close_btn,
        };
        bar.set_font(font);
        bar.apply_theme(theme);
        let _ = set_accessible_name(tab_hwnd, "Tabs");
        let _ = set_accessible_name(new_btn, "New tab");
        let _ = set_accessible_name(close_btn, "Close tab");
        Ok(bar)
    }

    /// Returns the `SysTabControl32` window handle.
    #[must_use]
    pub const fn hwnd(&self) -> HWND {
        self.tab_hwnd
    }

    /// Applies UI font to tab strip and buttons.
    pub fn set_font(&self, font: HFONT) {
        if font.0.is_null() {
            return;
        }
        for h in [self.tab_hwnd, self.new_btn, self.close_btn] {
            // SAFETY: Valid child HWND and live HFONT.
            unsafe {
                let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
    }

    /// Applies Win 11 light/dark theme respecting High Contrast.
    pub fn apply_theme(&self, theme: &ThemeState) {
        apply_control_theme(self.tab_hwnd, theme);
        apply_control_theme(self.new_btn, theme);
        apply_control_theme(self.close_btn, theme);
    }

    /// Positions the tab bar across `[x, y, width, height]`.
    pub fn layout(&self, x: i32, y: i32, width: i32, height: i32) {
        let btn_w = height.max(26);
        let tab_w = (width - btn_w * 2 - 8).max(80);
        // SAFETY: Resizes owned child controls inside parent client coordinates.
        unsafe {
            let _ = MoveWindow(self.tab_hwnd, x, y, tab_w, height, true);
            let _ = MoveWindow(self.new_btn, x + tab_w + 4, y, btn_w, height, true);
            let _ = MoveWindow(
                self.close_btn,
                x + tab_w + btn_w + 6,
                y,
                btn_w,
                height,
                true,
            );
        }
    }

    /// Rebuilds visible tab titles from `tabs` and highlights `active_index`.
    pub fn sync(&self, tabs: &[TabState], active_index: usize) {
        // SAFETY: Clears existing items on valid `SysTabControl32`.
        unsafe {
            let _ = SendMessageW(self.tab_hwnd, TCM_DELETEALLITEMS, WPARAM(0), LPARAM(0));
        }
        for (i, tab) in tabs.iter().enumerate() {
            let mut label = to_wide(&tab.location.display_title());
            let mut item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: PWSTR(label.as_mut_ptr()),
                ..TCITEMW::default()
            };
            // SAFETY: `item` and `label` stay alive during synchronous `TCM_INSERTITEMW`.
            unsafe {
                let _ = SendMessageW(
                    self.tab_hwnd,
                    TCM_INSERTITEMW,
                    WPARAM(i),
                    LPARAM(std::ptr::from_mut(&mut item) as isize),
                );
            }
        }
        // SAFETY: Selects active tab index.
        unsafe {
            let _ = SendMessageW(
                self.tab_hwnd,
                TCM_SETCURSEL,
                WPARAM(active_index),
                LPARAM(0),
            );
        }
    }

    /// Returns the currently selected tab index from `SysTabControl32`.
    #[must_use]
    pub fn current_selection(&self) -> Option<usize> {
        // SAFETY: Read-only query on `SysTabControl32`.
        let idx = unsafe { SendMessageW(self.tab_hwnd, TCM_GETCURSEL, WPARAM(0), LPARAM(0)) }.0;
        usize::try_from(idx).ok()
    }
}
