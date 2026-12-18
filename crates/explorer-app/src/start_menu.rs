//! Accessible Start Menu supporting live switching between Windows 11 single-column layout
//! and Classic Windows 7 two-column layout (left pinned/all apps + bottom search, right
//! quick places: User, Documents, Downloads, Pictures, Music, Computer, Control Panel,
//! Settings, Run, Shut down).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use explorer_core::{
    AppConfig, AppEntry, AppIndex, AppTarget, Location, PinnedApp, StartMenuStyle,
};
use explorer_win32::logon::{execute_power_action, PowerAction};
use explorer_win32::shell_hooks::primary_monitor_rect;
use explorer_win32::shell_ops::shell_execute;
use explorer_win32::theme::{apply_control_theme, apply_window_theme, detect_theme, ThemeState};
use explorer_win32::uia::{set_accessible_name, UiaAnnouncer};
use explorer_win32::uwp::activate_uwp_app;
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
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, IsChild,
    SendMessageW, SetWindowLongPtrW, TrackPopupMenuEx, EN_CHANGE, ES_AUTOHSCROLL, GWLP_USERDATA,
    HMENU, LBN_DBLCLK, LBS_NOTIFY, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL,
    MF_STRING, MSG, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND,
    WM_ERASEBKGND, WM_KEYDOWN, WM_NCDESTROY, WM_SETFONT, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::dialogs::confirm_destructive_action;

const START_MENU_CLASS: &str = "RexplorerStartMenu";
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
}

/// Accessible Start Menu popup window (Win 11 or Classic Win 7 two-column layout).
pub struct StartMenuWindow {
    hwnd: HWND,
    anchor_taskbar: HWND,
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
}

impl StartMenuWindow {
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
            // SAFETY: Closes currently open Start Menu popup.
            let _ = unsafe { DestroyWindow(existing) };
            return;
        }
        Self::open_now(
            anchor_taskbar,
            theme,
            config,
            app_index,
            on_open_explorer,
            on_open_run,
        );
    }

    fn open_now(
        anchor_taskbar: HWND,
        theme: &ThemeState,
        config: Rc<RefCell<AppConfig>>,
        app_index: Rc<RefCell<AppIndex>>,
        on_open_explorer: Rc<dyn Fn(Location)>,
        on_open_run: Rc<dyn Fn(HWND)>,
    ) {
        if register_window_class(START_MENU_CLASS, Some(start_menu_proc)).is_err() {
            return;
        }

        let style = config.borrow().start_menu_style;
        let dpi = window_dpi(anchor_taskbar);
        let (base_w, base_h) = match style {
            StartMenuStyle::Win11 => (460, 540),
            StartMenuStyle::ClassicWin7 => (520, 560),
        };
        let width = scale_dpi(base_w, dpi);
        let height = scale_dpi(base_h, dpi);

        let mut tb_rc = RECT::default();
        let (x, y) = if !anchor_taskbar.0.is_null()
            && unsafe { GetWindowRect(anchor_taskbar, &mut tb_rc) }.is_ok()
        {
            (tb_rc.left + 8, (tb_rc.top - height - 4).max(8))
        } else {
            let pm = primary_monitor_rect();
            (pm.left + 8, (pm.bottom - height - 56).max(8))
        };

        let cls = to_wide(START_MENU_CLASS);
        let title = to_wide("Start");
        // SAFETY: Creates accessible Start Menu popup window.
        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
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
                let item_h = scale_dpi(34, dpi);
                let gap = scale_dpi(5, dpi);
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
                let style_y = height - btn_h * 2 - pad * 2 - 4;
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

        // SAFETY: Applies font and focuses Search Edit immediately on open.
        unsafe {
            let _ = SendMessageW(search_edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SendMessageW(results_list, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SetFocus(search_edit);
        }

        let mut state = Box::new(Self {
            hwnd,
            anchor_taskbar,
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
        });
        state.refresh_results();

        // SAFETY: Stores owned `StartMenuWindow` pointer in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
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
                for e in idx.entries().iter().take(60) {
                    if !list.iter().any(|p| p.display_name == e.display_name) {
                        list.push(e.clone());
                    }
                }
                list
            } else {
                idx.search(&query, 40).into_iter().cloned().collect()
            }
        };

        // SAFETY: Resets and populates owned ListBox synchronously.
        unsafe {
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
        }
        self.displayed = entries;
    }

    fn selected_entry(&self) -> Option<&AppEntry> {
        // SAFETY: Queries current ListBox selection index.
        let sel = unsafe { SendMessageW(self.results_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)) }.0;
        usize::try_from(sel)
            .ok()
            .and_then(|i| self.displayed.get(i))
            .or_else(|| self.displayed.first())
    }

    fn launch_selected(&self, as_admin: bool) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        match entry.target {
            AppTarget::Win32Path(path) => {
                let verb = as_admin.then_some("runas");
                let _ = shell_execute(self.hwnd, &path, verb, None);
            }
            AppTarget::UwpAumid(aumid) => {
                let _ = activate_uwp_app(&aumid);
            }
        }
        // SAFETY: Closes Start Menu after launching app.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    fn open_place_folder(&self, subdir: Option<&str>) {
        let loc = match subdir {
            None => std::env::var_os("USERPROFILE")
                .map(|p| Location::Path(PathBuf::from(p)))
                .unwrap_or(Location::ThisPc),
            Some(sub) => std::env::var_os("USERPROFILE")
                .map(|p| Location::Path(PathBuf::from(p).join(sub)))
                .unwrap_or(Location::ThisPc),
        };
        (self.on_open_explorer)(loc);
        // SAFETY: Closes Start Menu after opening folder.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    fn switch_style_live(&self) {
        let next = match self.style {
            StartMenuStyle::Win11 => StartMenuStyle::ClassicWin7,
            StartMenuStyle::ClassicWin7 => StartMenuStyle::Win11,
        };
        {
            let mut cfg = self.config.borrow_mut();
            cfg.start_menu_style = next;
            let _ = cfg.save(&AppConfig::default_config_path());
        }
        let anchor = self.anchor_taskbar;
        let cfg = Rc::clone(&self.config);
        let idx = Rc::clone(&self.app_index);
        let open_exp = Rc::clone(&self.on_open_explorer);
        let open_run = Rc::clone(&self.on_open_run);
        // SAFETY: Closes current Start Menu and immediately reopens in newly selected style.
        let _ = unsafe { DestroyWindow(self.hwnd) };
        let fresh_theme = detect_theme();
        Self::open_now(anchor, &fresh_theme, cfg, idx, open_exp, open_run);
    }

    fn show_item_context_menu(&self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        // SAFETY: Creates temporary popup menu destroyed below.
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        for (id, label) in [
            (1usize, "&Open"),
            (2, "Run as &administrator"),
            (3, "Open file &location"),
            (4, "Pin to &Start"),
            (5, "Pin to &Taskbar"),
        ] {
            let w = to_wide(label);
            // SAFETY: Appends menu item to owned popup menu.
            let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
        }

        let mut pt = POINT::default();
        // SAFETY: Displays popup menu at cursor and cleans up handle.
        let cmd = unsafe {
            let _ = GetCursorPos(&mut pt);
            let sel = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                pt.x,
                pt.y,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            sel.0 as usize
        };

        match cmd {
            1 => self.launch_selected(false),
            2 => self.launch_selected(true),
            3 => {
                if let AppTarget::Win32Path(p) = &entry.target {
                    if let Some(parent) = p.parent() {
                        (self.on_open_explorer)(Location::Path(parent.to_path_buf()));
                        // SAFETY: Closes Start Menu after opening file location.
                        let _ = unsafe { DestroyWindow(self.hwnd) };
                    }
                }
            }
            4 => {
                let mut cfg = self.config.borrow_mut();
                if !cfg.start_pins.iter().any(|p| p.name == entry.display_name) {
                    cfg.start_pins.push(PinnedApp {
                        name: entry.display_name,
                        target: entry.target,
                    });
                    let _ = cfg.save(&AppConfig::default_config_path());
                }
            }
            5 => {
                let mut cfg = self.config.borrow_mut();
                if !cfg
                    .taskbar_pins
                    .iter()
                    .any(|p| p.name == entry.display_name)
                {
                    cfg.taskbar_pins.push(PinnedApp {
                        name: entry.display_name,
                        target: entry.target,
                    });
                    let _ = cfg.save(&AppConfig::default_config_path());
                }
            }
            _ => {}
        }
    }

    fn show_power_menu(&self) {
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
        let mut pt = POINT::default();
        // SAFETY: Shows Power popup menu and frees menu handle.
        let cmd = unsafe {
            let _ = GetCursorPos(&mut pt);
            let sel = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                pt.x,
                pt.y,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            sel.0 as usize
        };
        match cmd {
            1 => {
                let _ = execute_power_action(PowerAction::Lock);
            }
            2 if confirm_destructive_action(self.hwnd, "Sign Out", "Sign out now?") => {
                let _ = execute_power_action(PowerAction::SignOut);
            }
            3 => {
                let _ = execute_power_action(PowerAction::Sleep);
            }
            4 if confirm_destructive_action(self.hwnd, "Restart", "Restart Windows now?") => {
                let _ = execute_power_action(PowerAction::Restart);
            }
            5 if confirm_destructive_action(self.hwnd, "Shut Down", "Shut down Windows now?") => {
                let _ = execute_power_action(PowerAction::Shutdown);
            }
            _ => {}
        }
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

/// Intercepts `Escape`, `Enter`, `Down` (Search -> Results), and `Shift+F10` inside Start Menu.
pub fn handle_start_menu_key(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    let Some(start_hwnd) = ACTIVE_START_HWND.with(|c| *c.borrow()) else {
        return false;
    };
    let belongs = msg.hwnd == start_hwnd || unsafe { IsChild(start_hwnd, msg.hwnd) }.as_bool();
    if !belongs {
        return false;
    }
    // SAFETY: Retrieves live `StartMenuWindow` pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(start_hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return false;
    }
    let menu = unsafe { &*(raw as *const StartMenuWindow) };
    let vk = msg.wParam.0 as u16;
    // SAFETY: Read-only shift key state and focus query.
    let shift = unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 };
    let focused = unsafe { GetFocus() };

    if vk == VK_ESCAPE.0 {
        // SAFETY: Closes Start Menu on Escape.
        let _ = unsafe { DestroyWindow(start_hwnd) };
        return true;
    }
    if vk == VK_DOWN.0 && focused == menu.search_edit {
        // SAFETY: Moves keyboard focus from search box into results list.
        let _ = unsafe { SetFocus(menu.results_list) };
        return true;
    }
    if vk == VK_RETURN.0 && (focused == menu.search_edit || focused == menu.results_list) {
        menu.launch_selected(false);
        return true;
    }
    if vk == VK_APPS.0 || (shift && vk == VK_F10.0) {
        menu.show_item_context_menu();
        return true;
    }
    false
}

unsafe extern "system" fn start_menu_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Retrieves owned `StartMenuWindow` pointer stored in `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw != 0 {
        // SAFETY: Live until `WM_NCDESTROY`.
        let menu = unsafe { &mut *(raw as *mut StartMenuWindow) };
        match msg {
            WM_ERASEBKGND => {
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
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                if id == ID_START_SEARCH && code == EN_CHANGE as u16 {
                    menu.refresh_results();
                    return LRESULT(0);
                }
                if id == ID_START_LIST && code == LBN_DBLCLK as u16 {
                    menu.launch_selected(false);
                    return LRESULT(0);
                }
                match id {
                    ID_START_POWER => menu.show_power_menu(),
                    ID_START_SWITCH_STYLE => menu.switch_style_live(),
                    ID_START_SHUTDOWN_DIRECT
                        if confirm_destructive_action(
                            hwnd,
                            "Shut Down",
                            "Shut down Windows now?",
                        ) =>
                    {
                        let _ = execute_power_action(PowerAction::Shutdown);
                    }
                    ID_PLACE_USER => menu.open_place_folder(None),
                    ID_PLACE_DOCS => menu.open_place_folder(Some("Documents")),
                    ID_PLACE_DOWNLOADS => menu.open_place_folder(Some("Downloads")),
                    ID_PLACE_PICTURES => menu.open_place_folder(Some("Pictures")),
                    ID_PLACE_MUSIC => menu.open_place_folder(Some("Music")),
                    ID_PLACE_COMPUTER => {
                        (menu.on_open_explorer)(Location::ThisPc);
                        // SAFETY: Closes Start Menu after opening This PC.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_PLACE_CONTROL => {
                        let _ = shell_execute(hwnd, Path::new("control.exe"), None, None);
                        // SAFETY: Closes Start Menu after opening Control Panel.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_PLACE_SETTINGS => {
                        let _ = shell_execute(hwnd, Path::new("ms-settings:"), None, None);
                        // SAFETY: Closes Start Menu after opening Settings.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_PLACE_RUN => {
                        let anchor = menu.anchor_taskbar;
                        let run_fn = Rc::clone(&menu.on_open_run);
                        // SAFETY: Closes Start Menu before opening Run dialog.
                        let _ = unsafe { DestroyWindow(hwnd) };
                        run_fn(anchor);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                ACTIVE_START_HWND.with(|c| *c.borrow_mut() = None);
                delete_font(menu.font);
                // SAFETY: Reclaims owned `StartMenuWindow` allocation once.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(raw as *mut StartMenuWindow));
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
