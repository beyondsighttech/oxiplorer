//! Accessible Start Menu supporting live switching between Windows 11 single-column layout
//! and Classic Windows 7 two-column layout (left pinned/all apps + bottom search, right
//! quick places: User, Documents, Downloads, Pictures, Music, Computer, Control Panel,
//! Settings, Run, Shut down).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use explorer_core::{
    AppConfig, AppEntry, AppIndex, AppTarget, Location, PinnedApp, StartMenuStyle,
};
use explorer_win32::logon::{execute_power_action, PowerAction};
use explorer_win32::shell_hooks::{primary_work_area, stock_taskbar_rect};
use explorer_win32::shell_ops::shell_execute;
use explorer_win32::theme::{apply_control_theme, apply_window_theme, detect_theme, ThemeState};
use explorer_win32::uia::{set_accessible_name, UiaAnnouncer};
use explorer_win32::uwp::launch_app_by_id;
use explorer_win32::window::{
    create_ui_font, current_hinstance, delete_font, from_wide, register_window_class, scale_dpi,
    to_wide, window_dpi,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, HFONT};
use windows::Win32::UI::Controls::EM_SETCUEBANNER;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_APPS, VK_DOWN, VK_ESCAPE, VK_F10, VK_RETURN, VK_SHIFT,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, GetNextDlgTabItem, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, IsChild, IsWindow, IsWindowVisible, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, TrackPopupMenuEx, BM_CLICK, EN_CHANGE, ES_AUTOHSCROLL, GWLP_USERDATA, HMENU,
    LBN_DBLCLK, LBS_NOTIFY, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, MF_STRING,
    MSG, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_COMMAND,
    WM_ERASEBKGND, WM_KEYDOWN, WM_NCDESTROY, WM_SETFOCUS, WM_SETFONT, WM_SETREDRAW, WS_BORDER,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::dialogs::confirm_destructive_action;

const START_MENU_CLASS: &str = "OxiPlorerStartMenu";
const ID_START_SEARCH: usize = 5001;
const ID_START_LIST: usize = 5002;
const ID_START_POWER: usize = 5003;
const ID_START_SWITCH_STYLE: usize = 5004;
const ID_START_SHUTDOWN_DIRECT: usize = 5005;

// Classic Win 7 right-column quick places.
const ID_PLACE_USER: usize = 5101;
const ID_PLACE_DOCS: usize = 5102;
const ID_PLACE_DOWNLOADS: usize = 5103;
const ID_PLACE_PICTURES: usize = 5104;
const ID_PLACE_MUSIC: usize = 5105;
const ID_PLACE_COMPUTER: usize = 5106;
const ID_PLACE_CONTROL: usize = 5107;
const ID_PLACE_SETTINGS: usize = 5108;
const ID_PLACE_RUN: usize = 5109;

thread_local! {
    static ACTIVE_START_HWND: RefCell<Option<HWND>> = const { RefCell::new(None) };
    // Prevents clicking the Taskbar Start button from closing via WA_INACTIVE and immediately reopening.
    static LAST_DEACTIVATED_TO_TASKBAR: RefCell<Option<(Instant, HWND)>> = const { RefCell::new(None) };
}

/// Accessible Start Menu popup window (Win 11 or Classic Win 7 two-column layout).
pub struct StartMenuWindow {
    hwnd: HWND,
    anchor_taskbar: HWND,
    previous_focus: HWND,
    font: HFONT,
    theme: ThemeState,
    style: StartMenuStyle,
    search_edit: HWND,
    results_list: HWND,
    config: Rc<RefCell<AppConfig>>,
    app_index: Rc<RefCell<AppIndex>>,
    on_open_explorer: Rc<dyn Fn(Location)>,
    on_open_run: Rc<dyn Fn(HWND)>,
    displayed: Vec<AppEntry>,
    in_modal: bool,
}

impl StartMenuWindow {
    /// Refreshes the open Start Menu's app list (e.g., when background app indexing finishes).
    pub fn refresh_if_open() {
        let Some(hwnd) = ACTIVE_START_HWND.with(|c| *c.borrow()) else {
            return;
        };
        if let Some(state_rc) = clone_start_state(hwnd) {
            if let Ok(mut menu) = state_rc.try_borrow_mut() {
                menu.refresh_results();
            }
        }
    }

    /// Toggles the Start Menu above `anchor_taskbar` (closes if already open).
    pub fn toggle(
        anchor_taskbar: HWND,
        theme: &ThemeState,
        config: Rc<RefCell<AppConfig>>,
        app_index: Rc<RefCell<AppIndex>>,
        on_open_explorer: Rc<dyn Fn(Location)>,
        on_open_run: Rc<dyn Fn(HWND)>,
    ) {
        if let Some(existing) = ACTIVE_START_HWND.with(|c| *c.borrow()) {
            close_start_menu(existing);
            return;
        }
        let just_dismissed_by_taskbar = LAST_DEACTIVATED_TO_TASKBAR.with(|c| {
            c.borrow_mut().take().is_some_and(|(at, tb)| {
                tb == anchor_taskbar && at.elapsed() < Duration::from_millis(250)
            })
        });
        if just_dismissed_by_taskbar {
            return;
        }
        Self::open_now(
            anchor_taskbar,
            theme,
            config,
            app_index,
            on_open_explorer,
            on_open_run,
            None,
        );
    }

    fn open_now(
        anchor_taskbar: HWND,
        theme: &ThemeState,
        config: Rc<RefCell<AppConfig>>,
        app_index: Rc<RefCell<AppIndex>>,
        on_open_explorer: Rc<dyn Fn(Location)>,
        on_open_run: Rc<dyn Fn(HWND)>,
        previous_focus_override: Option<HWND>,
    ) {
        if register_window_class(START_MENU_CLASS, Some(start_menu_proc)).is_err() {
            return;
        }

        // SAFETY: Remember invoking control so Escape returns focus cleanly (preserving across style switches).
        let previous_focus = previous_focus_override.unwrap_or_else(|| unsafe { GetFocus() });
        let style = config.borrow().start_menu_style;
        let dpi = window_dpi(anchor_taskbar);
        let (base_w, base_h) = match style {
            StartMenuStyle::Win11 => (460, 540),
            StartMenuStyle::ClassicWin7 => (520, 560),
        };
        let work = primary_work_area();
        let stock_tb = stock_taskbar_rect();
        let mut tb_rc = RECT::default();
        // SAFETY: Queries anchor rect only when visible (hidden `OxiPlorerStartHost` docks to stock taskbar).
        let has_visible_anchor = !anchor_taskbar.0.is_null()
            && unsafe { IsWindowVisible(anchor_taskbar) }.as_bool()
            && unsafe { GetWindowRect(anchor_taskbar, &mut tb_rc) }.is_ok();
        let bottom_limit = if has_visible_anchor {
            tb_rc.top - 4
        } else if let Some(tb) = stock_tb.filter(|tb| tb.top > work.top + 200) {
            tb.top - 4
        } else {
            work.bottom - 4
        };
        let max_h = (bottom_limit - work.top - 8).max(scale_dpi(340, dpi));
        let width = scale_dpi(base_w, dpi).min((work.right - work.left - 16).max(320));
        let height = scale_dpi(base_h, dpi).min(max_h);

        let (x, y) = if has_visible_anchor {
            (tb_rc.left + 8, (tb_rc.top - height - 4).max(work.top + 8))
        } else {
            (work.left + 8, (bottom_limit - height).max(work.top + 8))
        };

        let cls = to_wide(START_MENU_CLASS);
        let title = to_wide("Start");
        // SAFETY: Creates accessible Start Menu popup window.
        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_CONTROLPARENT.0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_CLIPCHILDREN.0),
                x,
                y,
                width,
                height,
                anchor_taskbar,
                HMENU::default(),
                current_hinstance(),
                None,
            )
        }) else {
            return;
        };

        apply_window_theme(hwnd, theme, true);
        let _ = set_accessible_name(hwnd, "Start menu");
        let font = create_ui_font(dpi, 10, false);

        let pad = scale_dpi(12, dpi);
        let row_h = scale_dpi(30, dpi);
        let btn_h = scale_dpi(32, dpi);

        let (search_rect, list_rect) = match style {
            StartMenuStyle::Win11 => (
                (pad, pad, width - pad * 2, row_h),
                (
                    pad,
                    pad + row_h + 8,
                    width - pad * 2,
                    height - pad * 3 - row_h - btn_h - 12,
                ),
            ),
            StartMenuStyle::ClassicWin7 => {
                // Classic Windows 7 two-column layout:
                // Left: programs list + bottom "Search programs and files" box.
                // Right: User, Documents, Downloads, Pictures, Music, Computer, Control Panel,
                // Settings, Run..., style switch, Shut down + Power arrow.
                let right_w = scale_dpi(186, dpi);
                let left_w = (width - right_w - pad * 3).max(scale_dpi(200, dpi));
                let list_h = (height - pad * 3 - row_h - 10).max(scale_dpi(200, dpi));
                (
                    (pad, pad + list_h + 8, left_w, row_h),
                    (pad, pad, left_w, list_h),
                )
            }
        };

        let edit_cls = to_wide("EDIT");
        let empty = to_wide("");
        // SAFETY: Creates accessible Start Search box.
        let Ok(search_edit) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(edit_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_TABSTOP.0
                        | WS_BORDER.0
                        | (ES_AUTOHSCROLL as u32),
                ),
                search_rect.0,
                search_rect.1,
                search_rect.2,
                search_rect.3,
                hwnd,
                HMENU(ID_START_SEARCH as *mut _),
                current_hinstance(),
                None,
            )
        }) else {
            delete_font(font);
            // SAFETY: Destroys partially constructed Start Menu window on failure.
            let _ = unsafe { DestroyWindow(hwnd) };
            return;
        };
        apply_control_theme(search_edit, theme);
        let _ = set_accessible_name(search_edit, "Search apps");
        let cue = to_wide(match style {
            StartMenuStyle::Win11 => "Search apps...",
            StartMenuStyle::ClassicWin7 => "Search programs and files",
        });
        // SAFETY: Sets accessible cue banner on ComCtl32 v6 Edit box.
        unsafe {
            let _ = SendMessageW(
                search_edit,
                EM_SETCUEBANNER,
                WPARAM(1),
                LPARAM(cue.as_ptr() as isize),
            );
        }

        let lb_cls = to_wide("LISTBOX");
        // SAFETY: Creates accessible Win32 ListBox for pinned/matching apps.
        let Ok(results_list) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(lb_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_TABSTOP.0
                        | WS_BORDER.0
                        | WS_VSCROLL.0
                        | (LBS_NOTIFY as u32),
                ),
                list_rect.0,
                list_rect.1,
                list_rect.2,
                list_rect.3,
                hwnd,
                HMENU(ID_START_LIST as *mut _),
                current_hinstance(),
                None,
            )
        }) else {
            delete_font(font);
            // SAFETY: Destroys partially constructed Start Menu window on failure.
            let _ = unsafe { DestroyWindow(hwnd) };
            return;
        };
        apply_control_theme(results_list, theme);
        let _ = set_accessible_name(results_list, "App list");

        match style {
            StartMenuStyle::Win11 => {
                let foot_y = height - btn_h - pad;
                create_start_btn(
                    hwnd,
                    ID_START_SWITCH_STYLE,
                    "Classic Win 7 Style",
                    "Switch to Classic Windows 7 Start menu",
                    (pad, foot_y, scale_dpi(164, dpi), btn_h),
                    theme,
                    font,
                );
                create_start_btn(
                    hwnd,
                    ID_START_POWER,
                    "Power",
                    "Power options",
                    (
                        width - scale_dpi(96, dpi) - pad,
                        foot_y,
                        scale_dpi(96, dpi),
                        btn_h,
                    ),
                    theme,
                    font,
                );
            }
            StartMenuStyle::ClassicWin7 => {
                let right_w = scale_dpi(186, dpi);
                let rx = width - right_w - pad;
                let style_y = height - btn_h * 2 - pad * 2 - 4;
                let avail_places = (style_y - pad - scale_dpi(6, dpi)).max(180);
                let slot_h = (avail_places / 9).clamp(scale_dpi(22, dpi), scale_dpi(39, dpi));
                let gap = scale_dpi(4, dpi).min((slot_h / 6).max(2));
                let item_h = (slot_h - gap).max(scale_dpi(18, dpi));
                let user_label =
                    std::env::var("USERNAME").unwrap_or_else(|_| "User Folder".to_string());

                let places: [(usize, &str); 9] = [
                    (ID_PLACE_USER, &user_label),
                    (ID_PLACE_DOCS, "Documents"),
                    (ID_PLACE_DOWNLOADS, "Downloads"),
                    (ID_PLACE_PICTURES, "Pictures"),
                    (ID_PLACE_MUSIC, "Music"),
                    (ID_PLACE_COMPUTER, "Computer"),
                    (ID_PLACE_CONTROL, "Control Panel"),
                    (ID_PLACE_SETTINGS, "Settings"),
                    (ID_PLACE_RUN, "Run..."),
                ];
                let mut py = pad;
                for (id, label) in places {
                    create_start_btn(
                        hwnd,
                        id,
                        label,
                        label,
                        (rx, py, right_w, item_h),
                        theme,
                        font,
                    );
                    py += item_h + gap;
                }

                // Style toggle button above Shut down split bar.
                create_start_btn(
                    hwnd,
                    ID_START_SWITCH_STYLE,
                    "Win 11 Style",
                    "Switch to Windows 11 Start menu",
                    (rx, style_y, right_w, btn_h),
                    theme,
                    font,
                );

                // Classic Win 7 bottom Shut down + Power arrow split button.
                let foot_y = height - btn_h - pad;
                let arrow_w = scale_dpi(34, dpi);
                let shut_w = (right_w - arrow_w - 4).max(scale_dpi(90, dpi));
                create_start_btn(
                    hwnd,
                    ID_START_SHUTDOWN_DIRECT,
                    "Shut down",
                    "Shut down Windows",
                    (rx, foot_y, shut_w, btn_h),
                    theme,
                    font,
                );
                create_start_btn(
                    hwnd,
                    ID_START_POWER,
                    ">",
                    "More power options",
                    (rx + shut_w + 4, foot_y, arrow_w, btn_h),
                    theme,
                    font,
                );
            }
        }

        // SAFETY: Brings Start Menu to foreground, applies font, and focuses Search Edit immediately.
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SendMessageW(search_edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SendMessageW(results_list, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SetFocus(search_edit);
        }

        let state = Rc::new(RefCell::new(Self {
            hwnd,
            anchor_taskbar,
            previous_focus,
            font,
            theme: *theme,
            style,
            search_edit,
            results_list,
            config,
            app_index,
            on_open_explorer,
            on_open_run,
            displayed: Vec::new(),
            in_modal: false,
        }));
        state.borrow_mut().refresh_results();

        // SAFETY: Stores owned `Rc<RefCell<StartMenuWindow>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(state) as isize);
        }
        ACTIVE_START_HWND.with(|c| *c.borrow_mut() = Some(hwnd));

        let ann = match style {
            StartMenuStyle::Win11 => "Start menu opened, type to search apps",
            StartMenuStyle::ClassicWin7 => {
                "Classic Windows 7 Start menu opened, type to search programs and files"
            }
        };
        UiaAnnouncer::announce(hwnd, ann);
    }

    fn refresh_results(&mut self) {
        let mut buf = [0u16; 256];
        // SAFETY: Reads current search query from owned Edit control.
        let len = unsafe { GetWindowTextW(self.search_edit, &mut buf) } as usize;
        let query = from_wide(&buf[..len.min(buf.len())]);

        let entries: Vec<AppEntry> = {
            let idx = self.app_index.borrow();
            if query.trim().is_empty() {
                let mut list: Vec<AppEntry> = self
                    .config
                    .borrow()
                    .start_pins
                    .iter()
                    .map(|p| AppEntry {
                        display_name: p.name.clone(),
                        target: p.target.clone(),
                        keywords: String::new(),
                        is_uwp: matches!(p.target, AppTarget::UwpAumid(_)),
                    })
                    .collect();
                let mut rest: Vec<AppEntry> = idx
                    .entries()
                    .iter()
                    .filter(|e| !list.iter().any(|p| p.display_name == e.display_name))
                    .cloned()
                    .collect();
                rest.sort_by(|a, b| explorer_core::natural_cmp(&a.display_name, &b.display_name));
                list.extend(rest);
                list
            } else {
                idx.search(&query, 60).into_iter().cloned().collect()
            }
        };

        // SAFETY: Resets and populates owned ListBox synchronously without flickering.
        unsafe {
            let _ = SendMessageW(self.results_list, WM_SETREDRAW, WPARAM(0), LPARAM(0));
            let _ = SendMessageW(self.results_list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            for entry in &entries {
                let label = if entry.is_uwp {
                    format!("{} (App)", entry.display_name)
                } else {
                    entry.display_name.clone()
                };
                let w = to_wide(&label);
                let _ = SendMessageW(
                    self.results_list,
                    LB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(w.as_ptr() as isize),
                );
            }
            if !entries.is_empty() {
                let _ = SendMessageW(self.results_list, LB_SETCURSEL, WPARAM(0), LPARAM(0));
            }
            let _ = SendMessageW(self.results_list, WM_SETREDRAW, WPARAM(1), LPARAM(0));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.results_list, None, true);
        }
        self.displayed = entries;
    }

    fn select_entry(&self, name: &str) {
        if let Some(index) = self.displayed.iter().position(|e| e.display_name == name) {
            unsafe {
                let _ = SendMessageW(self.results_list, LB_SETCURSEL, WPARAM(index), LPARAM(0));
            }
        }
    }

    fn selected_entry(&self) -> Option<&AppEntry> {
        // SAFETY: Queries current ListBox selection index.
        let sel = unsafe { SendMessageW(self.results_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)) }.0;
        usize::try_from(sel)
            .ok()
            .and_then(|i| self.displayed.get(i))
            .or_else(|| self.displayed.first())
    }
}

fn create_start_btn(
    parent: HWND,
    id: usize,
    text: &str,
    acc_name: &str,
    rect: (i32, i32, i32, i32),
    theme: &ThemeState,
    font: HFONT,
) {
    let cls = to_wide("BUTTON");
    let w = to_wide(text);
    // SAFETY: Creates accessible child button inside Start Menu.
    if let Ok(b) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    } {
        apply_control_theme(b, theme);
        let _ = set_accessible_name(b, acc_name);
        // SAFETY: Applies UI font to button.
        unsafe {
            let _ = SendMessageW(b, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
}

fn clone_start_state(hwnd: HWND) -> Option<Rc<RefCell<StartMenuWindow>>> {
    // SAFETY: Reads `Rc<RefCell<StartMenuWindow>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<StartMenuWindow>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state while this frame runs.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

/// Intercepts `Escape`, `Enter`, `Down` (Search -> Results), and `Shift+F10` inside Start Menu.
pub fn handle_start_menu_key(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    let Some(start_hwnd) = ACTIVE_START_HWND.with(|c| *c.borrow()) else {
        return false;
    };
    // SAFETY: Checks whether the key target belongs to the live Start Menu popup.
    let belongs = msg.hwnd == start_hwnd || unsafe { IsChild(start_hwnd, msg.hwnd) }.as_bool();
    if !belongs {
        return false;
    }
    let Some(state_rc) = clone_start_state(start_hwnd) else {
        return false;
    };
    let (search_edit, results_list) = match state_rc.try_borrow() {
        Ok(m) => (m.search_edit, m.results_list),
        Err(_) => return false,
    };
    let vk = msg.wParam.0 as u16;
    // SAFETY: Read-only shift key state and focus query.
    let shift = unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 };
    let focused = unsafe { GetFocus() };

    if vk == VK_TAB.0 {
        // SAFETY: Moves keyboard focus across all WS_TABSTOP controls inside Start Menu.
        if let Ok(next) = unsafe { GetNextDlgTabItem(start_hwnd, focused, shift) } {
            if !next.0.is_null() {
                // SAFETY: Focuses next Start Menu control.
                let _ = unsafe { SetFocus(next) };
                return true;
            }
        }
    }
    if vk == VK_ESCAPE.0 {
        close_start_menu(start_hwnd);
        return true;
    }
    if vk == VK_DOWN.0 && focused == search_edit {
        // SAFETY: Moves keyboard focus from search box into results list.
        let _ = unsafe { SetFocus(results_list) };
        return true;
    }
    if vk == VK_UP.0 && focused == results_list {
        // SAFETY: Returns keyboard focus to search box when pressing Up on the first result.
        let sel = unsafe { SendMessageW(results_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)) }.0;
        if sel <= 0 {
            let _ = unsafe { SetFocus(search_edit) };
            return true;
        }
    }
    if vk == VK_RETURN.0 {
        if focused == search_edit || focused == results_list {
            launch_selected_and_close(&state_rc, false);
        } else if focused != start_hwnd {
            // SAFETY: Activates focused Start Menu button (Places, Style switch, Power) on Enter.
            let _ = unsafe { SendMessageW(focused, BM_CLICK, WPARAM(0), LPARAM(0)) };
        }
        return true;
    }
    if vk == VK_APPS.0 || (shift && vk == VK_F10.0) {
        show_item_context_menu_modal(&state_rc, true);
        return true;
    }
    false
}

fn close_start_menu(start_hwnd: HWND) {
    let prev = clone_start_state(start_hwnd)
        .and_then(|s| {
            let mut m = s.try_borrow_mut().ok()?;
            m.in_modal = true;
            Some(m.previous_focus)
        })
        .unwrap_or_default();
    // SAFETY: Closes Start Menu explicitly (without recording taskbar deactivation) and restores focus.
    unsafe {
        let _ = DestroyWindow(start_hwnd);
        if !prev.0.is_null() && IsWindow(prev).as_bool() {
            let _ = SetFocus(prev);
        }
    }
}

fn launch_selected_and_close(state_rc: &Rc<RefCell<StartMenuWindow>>, as_admin: bool) {
    let (hwnd, entry_opt) = match state_rc.try_borrow() {
        Ok(m) => (m.hwnd, m.selected_entry().cloned()),
        Err(_) => return,
    };
    let Some(entry) = entry_opt else {
        UiaAnnouncer::announce(hwnd, "No matching app found to launch.");
        return;
    };
    let res = match entry.target {
        AppTarget::Win32Path(path) => {
            let verb = as_admin.then_some("runas");
            shell_execute(hwnd, &path, verb, None)
        }
        AppTarget::UwpAumid(aumid) => launch_app_by_id(hwnd, &aumid),
    };
    if let Err(err) = res {
        UiaAnnouncer::announce(
            hwnd,
            &format!("Could not launch {}. {err}", entry.display_name),
        );
        return;
    }
    // SAFETY: Closes Start Menu after launching app; no `RefCell` borrow held.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn anchor_point_for_control(hwnd: HWND, from_keyboard: bool) -> POINT {
    let mut pt = POINT::default();
    if from_keyboard {
        let mut rc = RECT::default();
        // SAFETY: Anchors keyboard-opened popup menus near the focused control for screen-reader users.
        if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
            return POINT {
                x: rc.left + 8,
                y: rc.top + ((rc.bottom - rc.top) / 2).max(8),
            };
        }
    }
    // SAFETY: Fallback to mouse pointer position.
    let _ = unsafe { GetCursorPos(&mut pt) };
    pt
}

fn show_item_context_menu_modal(state_rc: &Rc<RefCell<StartMenuWindow>>, from_keyboard: bool) {
    let snapshot = state_rc.try_borrow().ok().and_then(|m| {
        Some((
            m.hwnd,
            m.results_list,
            m.selected_entry()?.clone(),
            Rc::clone(&m.config),
            Rc::clone(&m.on_open_explorer),
        ))
    });
    let Some((hwnd, results_list, entry, config, on_open_explorer)) = snapshot else {
        return;
    };
    // SAFETY: Creates temporary popup menu destroyed below.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let pinned = config
        .borrow()
        .start_pins
        .iter()
        .any(|p| p.name == entry.display_name);
    let pin_label = if pinned {
        "Unpin from &Start"
    } else {
        "Pin to &Start"
    };
    for (id, label) in [
        (1usize, "&Open"),
        (2, "Run as &administrator"),
        (3, "Open file &location"),
        (4, pin_label),
    ] {
        let w = to_wide(label);
        // SAFETY: Appends menu item to owned popup menu.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
    }

    let pt = anchor_point_for_control(results_list, from_keyboard);
    if let Ok(mut m) = state_rc.try_borrow_mut() {
        m.in_modal = true;
    }
    // SAFETY: Displays popup menu and cleans up handle; no `RefCell` borrow held.
    let cmd = unsafe {
        let sel = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        sel.0 as usize
    };
    if let Ok(mut m) = state_rc.try_borrow_mut() {
        m.in_modal = false;
    }

    match cmd {
        1 => launch_selected_and_close(state_rc, false),
        2 => launch_selected_and_close(state_rc, true),
        3 => {
            if let AppTarget::Win32Path(p) = &entry.target {
                if let Some(parent) = p.parent() {
                    on_open_explorer(Location::Path(parent.to_path_buf()));
                    // SAFETY: Closes Start Menu after opening file location.
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
            }
        }
        4 => {
            let mut updated = config.borrow().clone();
            let name = entry.display_name;
            if pinned {
                updated.start_pins.retain(|p| p.name != name);
            } else {
                updated.start_pins.push(PinnedApp {
                    name: name.clone(),
                    target: entry.target,
                });
            }
            if crate::preferences::save(hwnd, &updated) {
                *config.borrow_mut() = updated;
                if let Ok(mut m) = state_rc.try_borrow_mut() {
                    m.refresh_results();
                    m.select_entry(&name);
                }
                UiaAnnouncer::announce(
                    hwnd,
                    if pinned {
                        "Unpinned from Start"
                    } else {
                        "Pinned to Start"
                    },
                );
            }
        }
        _ => {}
    }
}

fn run_power_action(hwnd: HWND, action: PowerAction) {
    if let Err(err) = execute_power_action(action) {
        UiaAnnouncer::announce(hwnd, &format!("Windows refused the request. {err}"));
    }
}

fn show_power_menu_modal(state_rc: &Rc<RefCell<StartMenuWindow>>, hwnd: HWND) {
    // SAFETY: Creates temporary accessible Power popup menu.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    for (id, label) in [
        (1usize, "&Lock"),
        (2, "Sign &out"),
        (3, "&Sleep"),
        (4, "&Restart"),
        (5, "Shut &down"),
    ] {
        let w = to_wide(label);
        // SAFETY: Appends power option to owned menu.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
    }
    // SAFETY: Anchor near the focused Power button so keyboard activation stays next to it.
    let focused = unsafe { GetFocus() };
    let anchor_hwnd = if focused.0.is_null() { hwnd } else { focused };
    let pt = anchor_point_for_control(anchor_hwnd, !focused.0.is_null());
    if let Ok(mut m) = state_rc.try_borrow_mut() {
        m.in_modal = true;
    }
    // SAFETY: Shows Power popup menu and frees menu handle; no `RefCell` borrow held.
    let cmd = unsafe {
        let sel = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        sel.0 as usize
    };
    match cmd {
        1 => {
            run_power_action(hwnd, PowerAction::Lock);
        }
        2 if confirm_destructive_action(hwnd, "Sign Out", "Sign out now?") => {
            run_power_action(hwnd, PowerAction::SignOut);
        }
        3 => {
            run_power_action(hwnd, PowerAction::Sleep);
        }
        4 if confirm_destructive_action(hwnd, "Restart", "Restart Windows now?") => {
            run_power_action(hwnd, PowerAction::Restart);
        }
        5 if confirm_destructive_action(hwnd, "Shut Down", "Shut down Windows now?") => {
            run_power_action(hwnd, PowerAction::Shutdown);
        }
        _ => {}
    }
    if let Ok(mut m) = state_rc.try_borrow_mut() {
        m.in_modal = false;
    }
}

unsafe extern "system" fn start_menu_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        ACTIVE_START_HWND.with(|c| *c.borrow_mut() = None);
        // SAFETY: Reclaims owned `Rc<RefCell<StartMenuWindow>>` from `GWLP_USERDATA` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            // SAFETY: Matches `Rc::into_raw` stored in `StartMenuWindow::open_now`.
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<StartMenuWindow>) };
            if let Ok(menu) = rc.try_borrow() {
                delete_font(menu.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_start_state(hwnd) {
        match msg {
            WM_ACTIVATE if (wparam.0 & 0xFFFF) == 0 => {
                // Auto-dismiss when the user clicks outside Start Menu, unless a submenu/confirm is open.
                let info = state_rc
                    .try_borrow()
                    .ok()
                    .and_then(|m| (!m.in_modal).then_some(m.anchor_taskbar));
                if let Some(anchor_tb) = info {
                    if !anchor_tb.0.is_null() && lparam.0 == anchor_tb.0 as isize {
                        LAST_DEACTIVATED_TO_TASKBAR
                            .with(|c| *c.borrow_mut() = Some((Instant::now(), anchor_tb)));
                    }
                    // SAFETY: Closes inactive Start Menu popup so it never stays stuck on top.
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return LRESULT(0);
                }
            }
            WM_SETFOCUS => {
                if let Ok(menu) = state_rc.try_borrow() {
                    // SAFETY: Moves Start Menu focus into Search Edit for immediate typing/screen-reader speech.
                    let _ = unsafe { SetFocus(menu.search_edit) };
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => {
                if let Ok(menu) = state_rc.try_borrow() {
                    if menu.theme.use_custom_chrome() {
                        let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                        let mut rc = RECT::default();
                        // SAFETY: Paints Start Menu background respecting active theme.
                        unsafe {
                            let _ = GetClientRect(hwnd, &mut rc);
                            let brush = CreateSolidBrush(COLORREF(menu.theme.colors.chrome_bg.0));
                            let _ = FillRect(hdc, &rc, brush);
                            let _ = DeleteObject(brush);
                        }
                        return LRESULT(1);
                    }
                }
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                if id == ID_START_SEARCH && code == EN_CHANGE as u16 {
                    if let Ok(mut menu) = state_rc.try_borrow_mut() {
                        menu.refresh_results();
                    }
                    return LRESULT(0);
                }
                if id == ID_START_LIST && code == LBN_DBLCLK as u16 {
                    launch_selected_and_close(&state_rc, false);
                    return LRESULT(0);
                }
                match id {
                    ID_START_POWER => show_power_menu_modal(&state_rc, hwnd),
                    ID_START_SWITCH_STYLE => {
                        let next_args = state_rc.try_borrow_mut().ok().and_then(|mut m| {
                            let next = match m.style {
                                StartMenuStyle::Win11 => StartMenuStyle::ClassicWin7,
                                StartMenuStyle::ClassicWin7 => StartMenuStyle::Win11,
                            };
                            let mut updated = m.config.borrow().clone();
                            updated.start_menu_style = next;
                            if !crate::preferences::save(hwnd, &updated) {
                                return None;
                            }
                            *m.config.borrow_mut() = updated;
                            m.in_modal = true;
                            Some((
                                m.anchor_taskbar,
                                m.previous_focus,
                                Rc::clone(&m.config),
                                Rc::clone(&m.app_index),
                                Rc::clone(&m.on_open_explorer),
                                Rc::clone(&m.on_open_run),
                            ))
                        });
                        if let Some((anchor, prev_focus, cfg, idx, open_exp, open_run)) = next_args
                        {
                            // SAFETY: Closes current Start Menu and reopens in newly selected style; no borrow held.
                            let _ = unsafe { DestroyWindow(hwnd) };
                            let fresh_theme = detect_theme();
                            StartMenuWindow::open_now(
                                anchor,
                                &fresh_theme,
                                cfg,
                                idx,
                                open_exp,
                                open_run,
                                Some(prev_focus),
                            );
                        }
                    }
                    ID_START_SHUTDOWN_DIRECT => {
                        if let Ok(mut m) = state_rc.try_borrow_mut() {
                            m.in_modal = true;
                        }
                        if confirm_destructive_action(hwnd, "Shut Down", "Shut down Windows now?") {
                            run_power_action(hwnd, PowerAction::Shutdown);
                        }
                        if let Ok(mut m) = state_rc.try_borrow_mut() {
                            m.in_modal = false;
                        }
                    }
                    ID_PLACE_USER | ID_PLACE_DOCS | ID_PLACE_DOWNLOADS | ID_PLACE_PICTURES
                    | ID_PLACE_MUSIC | ID_PLACE_COMPUTER => {
                        let open_exp = state_rc
                            .try_borrow()
                            .ok()
                            .map(|m| Rc::clone(&m.on_open_explorer));
                        let loc = match id {
                            ID_PLACE_COMPUTER => Location::ThisPc,
                            ID_PLACE_USER => std::env::var_os("USERPROFILE")
                                .map(|p| Location::Path(PathBuf::from(p)))
                                .unwrap_or(Location::ThisPc),
                            _ => {
                                let sub = match id {
                                    ID_PLACE_DOCS => "Documents",
                                    ID_PLACE_DOWNLOADS => "Downloads",
                                    ID_PLACE_PICTURES => "Pictures",
                                    _ => "Music",
                                };
                                std::env::var_os("USERPROFILE")
                                    .map(|p| Location::Path(PathBuf::from(p).join(sub)))
                                    .unwrap_or(Location::ThisPc)
                            }
                        };
                        if let Some(f) = open_exp {
                            f(loc);
                        }
                        // SAFETY: Closes Start Menu after opening folder; no borrow held.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_PLACE_CONTROL => {
                        let _ = shell_execute(hwnd, Path::new("control.exe"), None, None);
                        // SAFETY: Closes Start Menu after opening Control Panel; no borrow held.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_PLACE_SETTINGS => {
                        let _ = shell_execute(hwnd, Path::new("ms-settings:"), None, None);
                        // SAFETY: Closes Start Menu after opening Settings; no borrow held.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_PLACE_RUN => {
                        let run_args = state_rc
                            .try_borrow()
                            .ok()
                            .map(|m| (m.anchor_taskbar, Rc::clone(&m.on_open_run)));
                        // SAFETY: Closes Start Menu before opening Run dialog; no borrow held.
                        let _ = unsafe { DestroyWindow(hwnd) };
                        if let Some((anchor, run_fn)) = run_args {
                            run_fn(anchor);
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
