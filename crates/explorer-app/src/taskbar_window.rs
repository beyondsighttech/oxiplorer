//! Full Windows Taskbar (`Shell_TrayWnd` / `RexplorerPreview_TrayWnd`), AppBar `WM_COPYDATA`
//! server, `TrayNotifyWnd` notification icon host, live window switcher, built-in OS indicators
//! (Volume, Network, Battery, Keyboard/IME, Clock, Show Desktop), plus live Uncluttered Taskbar
//! and Start Menu Style (Win 11 / Classic Windows 7) switching.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use explorer_core::{
    decode_shell_tray_data, AppBarEdge, AppBarManager, AppConfig, AppTarget, Location, ScreenRect,
    StartMenuStyle, TaskbarStyle, TrayIconState, TrayRegistry,
};
use explorer_win32::sensors::SystemSensors;
use explorer_win32::shell_hooks::{
    activate_or_toggle_window, broadcast_taskbar_created, enumerate_taskbar_windows,
    primary_monitor_rect, register_shell_hook, register_taskman_window, send_window_syscommand,
    set_work_area, TaskbarWindowInfo,
};
use explorer_win32::shell_ops::shell_execute;
use explorer_win32::theme::{apply_control_theme, apply_window_theme, detect_theme, ThemeState};
use explorer_win32::uia::{set_accessible_name, UiaAnnouncer};
use explorer_win32::uwp::activate_uwp_app;
use explorer_win32::window::{
    create_ui_font, current_hinstance, delete_font, register_window_class, scale_dpi, to_wide,
    window_dpi,
};
use explorer_win32::Win32Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, InvalidateRect, HFONT,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_APPS, VK_END, VK_F10, VK_HOME, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, IsChild, IsWindow,
    IsWindowVisible, KillTimer, MoveWindow, PostMessageW, PostQuitMessage, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TrackPopupMenuEx,
    BM_CLICK, BS_FLAT, GWLP_USERDATA, HMENU, HSHELL_REDRAW, HSHELL_TASKMAN, HSHELL_WINDOWACTIVATED,
    HSHELL_WINDOWCREATED, HSHELL_WINDOWDESTROYED, MF_SEPARATOR, MF_STRING, MSG, SC_CLOSE,
    SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_CONTEXTMENU,
    WM_COPYDATA, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_INPUTLANGCHANGE, WM_KEYDOWN, WM_LBUTTONUP,
    WM_NCDESTROY, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETFOCUS, WM_SETFONT, WM_SETTINGCHANGE,
    WM_TIMER, WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_CONTROLPARENT, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_TABSTOP, WS_VISIBLE,
};

const ID_TB_START: usize = 6001;
const ID_TB_RUN: usize = 6002;
const ID_TB_VOLUME: usize = 6010;
const ID_TB_NETWORK: usize = 6011;
const ID_TB_BATTERY: usize = 6012;
const ID_TB_KEYBOARD: usize = 6013;
const ID_TB_CLOCK: usize = 6014;
const ID_TB_SHOW_DESKTOP: usize = 6015;
const ID_TB_PIN_BASE: usize = 6100;
const ID_TB_WIN_BASE: usize = 6300;
const ID_TB_TRAY_BASE: usize = 6600;

const TIMER_CLOCK_AND_SENSORS: usize = 1;
const TIMER_WINDOW_SYNC: usize = 2;

/// Callbacks wired from `ShellSession` into the Taskbar.
pub struct TaskbarCallbacks {
    /// Invoked when the Start button or `HSHELL_TASKMAN` (`Win` / `Ctrl+Esc`) triggers.
    pub on_toggle_start: Rc<dyn Fn(HWND)>,
    /// Invoked when the Run button is clicked.
    pub on_open_run: Rc<dyn Fn(HWND)>,
    /// Invoked when Show Desktop is clicked.
    pub on_show_desktop: Rc<dyn Fn()>,
    /// Invoked when right-clicking Start (`Win+X` Quick Link menu). Bool indicates keyboard launch.
    pub on_quick_link: Rc<dyn Fn(HWND, bool)>,
    /// Invoked when launching File Explorer from taskbar settings menu.
    pub on_open_explorer: Rc<dyn Fn(Location)>,
    /// Invoked when "Hide Desktop" is toggled in OxiPlorer Settings.
    pub on_desktop_visibility: Rc<dyn Fn(bool)>,
}

/// Primary-monitor Taskbar host (`Shell_TrayWnd` / `RexplorerPreview_TrayWnd`).
pub struct TaskbarWindow {
    hwnd: HWND,
    preview: bool,
    dpi: u32,
    font: HFONT,
    theme: ThemeState,
    config: Rc<RefCell<AppConfig>>,
    callbacks: TaskbarCallbacks,
    shell_hook_msg: u32,

    appbar: AppBarManager,
    tray_registry: TrayRegistry,
    sensors: SystemSensors,
    has_battery: bool,

    start_btn: HWND,
    run_btn: HWND,
    tray_notify_hwnd: HWND,
    vol_btn: HWND,
    net_btn: HWND,
    bat_btn: HWND,
    kb_btn: HWND,
    clock_btn: HWND,
    show_desk_btn: HWND,

    pin_buttons: Vec<HWND>,
    window_buttons: Vec<(HWND, TaskbarWindowInfo)>,
    tray_buttons: Vec<(HWND, TrayIconState)>,
}

impl TaskbarWindow {
    /// Creates and docks the primary-monitor Taskbar window.
    pub fn create(
        preview: bool,
        theme: &ThemeState,
        config: Rc<RefCell<AppConfig>>,
        callbacks: TaskbarCallbacks,
    ) -> Win32Result<HWND> {
        let class_name = if preview {
            "OxiPlorerPreview_TrayWnd"
        } else {
            "Shell_TrayWnd"
        };
        register_window_class(class_name, Some(taskbar_wnd_proc))?;
        register_window_class("TrayNotifyWnd", Some(tray_notify_wnd_proc))?;

        let pm = primary_monitor_rect();
        let uncluttered = config.borrow().taskbar_style == TaskbarStyle::Uncluttered;
        let base_h = if uncluttered { 40 } else { 48 };
        let top = if preview {
            (pm.bottom - base_h * 2).max(pm.top)
        } else {
            pm.bottom - base_h
        };
        let width = (pm.right - pm.left).max(640);

        let cls = to_wide(class_name);
        let title = to_wide(if preview {
            "OxiPlorer Shell Preview Taskbar"
        } else {
            "Taskbar"
        });
        let ex_style = if preview {
            WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_APPWINDOW.0 | WS_EX_CONTROLPARENT.0)
        } else {
            WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_CONTROLPARENT.0)
        };
        // SAFETY: Valid registered class name and primary monitor screen coordinates.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(cls.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
                pm.left,
                top,
                width,
                base_h,
                HWND::default(),
                HMENU::default(),
                current_hinstance(),
                None,
            )
        }?;

        let dpi = window_dpi(hwnd);
        let scaled_h = scale_dpi(base_h, dpi);
        let final_top = if preview {
            (pm.bottom - scaled_h * 2).max(pm.top)
        } else {
            pm.bottom - scaled_h
        };
        // SAFETY: Resizes taskbar to DPI-scaled height.
        let _ = unsafe { MoveWindow(hwnd, pm.left, final_top, width, scaled_h, true) };

        let _ = set_accessible_name(hwnd, "Taskbar");
        apply_window_theme(hwnd, theme, false);
        let font = create_ui_font(dpi, 9, false);

        let start_btn = create_tb_button(hwnd, ID_TB_START, "Start", "Start", theme, font)?;
        let run_btn = create_tb_button(hwnd, ID_TB_RUN, "Run", "Run dialog", theme, font)?;
        let vol_btn = create_tb_button(hwnd, ID_TB_VOLUME, "Vol", "Volume", theme, font)?;
        let net_btn = create_tb_button(hwnd, ID_TB_NETWORK, "Net", "Network status", theme, font)?;
        let bat_btn = create_tb_button(hwnd, ID_TB_BATTERY, "Bat", "Battery status", theme, font)?;
        let kb_btn = create_tb_button(hwnd, ID_TB_KEYBOARD, "EN", "Keyboard layout", theme, font)?;
        let clock_btn = create_tb_button(hwnd, ID_TB_CLOCK, "00:00", "System clock", theme, font)?;
        let show_desk_btn =
            create_tb_button(hwnd, ID_TB_SHOW_DESKTOP, "|", "Show desktop", theme, font)?;

        let tn_cls = to_wide("TrayNotifyWnd");
        let tn_title = to_wide("System tray");
        // SAFETY: Creates standard child `TrayNotifyWnd` container window.
        let tray_notify_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(tn_cls.as_ptr()),
                PCWSTR(tn_title.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                100,
                scaled_h,
                hwnd,
                HMENU::default(),
                current_hinstance(),
                None,
            )
        }?;
        let _ = set_accessible_name(tray_notify_hwnd, "System tray");

        let appbar = AppBarManager::new(pm, AppBarEdge::Bottom, scaled_h);
        if !preview {
            let _ = set_work_area(appbar.work_area());
            register_taskman_window(hwnd);
            broadcast_taskbar_created();
        }
        let shell_hook_msg = register_shell_hook(hwnd);

        let state = Rc::new(RefCell::new(Self {
            hwnd,
            preview,
            dpi,
            font,
            theme: *theme,
            config,
            callbacks,
            shell_hook_msg,
            appbar,
            tray_registry: TrayRegistry::default(),
            sensors: SystemSensors::new(),
            has_battery: false,
            start_btn,
            run_btn,
            tray_notify_hwnd,
            vol_btn,
            net_btn,
            bat_btn,
            kb_btn,
            clock_btn,
            show_desk_btn,
            pin_buttons: Vec::new(),
            window_buttons: Vec::new(),
            tray_buttons: Vec::new(),
        }));

        {
            let mut s = state.borrow_mut();
            s.rebuild_pinned_buttons();
            s.refresh_windows();
            s.refresh_sensors();
            s.layout();
        }

        let ptr = Rc::into_raw(state);
        // SAFETY: Stores owned `Rc<RefCell<TaskbarWindow>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let _ = SetTimer(hwnd, TIMER_CLOCK_AND_SENSORS, 1_000, None);
            let _ = SetTimer(hwnd, TIMER_WINDOW_SYNC, 2_000, None);
            if preview {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(start_btn);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        if preview {
            UiaAnnouncer::announce(
                hwnd,
                "OxiPlorer Shell Preview ready. Press Enter for Start menu, Tab or arrows to move, Alt+Shift+S for Start, Alt+Shift+Q to exit.",
            );
        }

        Ok(hwnd)
    }

    fn reload_settings(&mut self) {
        let Ok(updated) = AppConfig::try_load(&AppConfig::default_config_path()) else {
            return;
        };
        let show_desktop = updated.show_desktop;
        let pins_changed = self.config.borrow().taskbar_pins != updated.taskbar_pins;
        *self.config.borrow_mut() = updated;
        if pins_changed {
            self.rebuild_pinned_buttons();
        }
        self.apply_taskbar_style_live();
        (self.callbacks.on_desktop_visibility)(show_desktop);
    }

    /// Moves keyboard focus to the Start/Taskbar strip (`Win+T` / `Alt+Shift+T`).
    pub fn focus_taskbar_strip(taskbar_hwnd: HWND) {
        if let Some(state_rc) = clone_taskbar_state(taskbar_hwnd) {
            if let Ok(tb) = state_rc.try_borrow() {
                let target = tb.start_btn;
                // SAFETY: Brings taskbar to foreground and focuses Start button.
                unsafe {
                    let _ = SetForegroundWindow(taskbar_hwnd);
                    let _ = SetFocus(target);
                }
            }
        }
    }

    /// Moves keyboard focus to the System Tray / OS indicators (`Win+B`).
    pub fn focus_system_tray(taskbar_hwnd: HWND) {
        if let Some(state_rc) = clone_taskbar_state(taskbar_hwnd) {
            if let Ok(tb) = state_rc.try_borrow() {
                let target = tb
                    .focus_zones()
                    .into_iter()
                    .find(|(name, _)| *name == "System tray")
                    .and_then(|(_, items)| items.first().copied())
                    .unwrap_or(tb.start_btn);
                // SAFETY: Brings taskbar to foreground and focuses first tray indicator button.
                unsafe {
                    let _ = SetForegroundWindow(taskbar_hwnd);
                    let _ = SetFocus(target);
                }
            }
        }
    }

    fn is_uncluttered(&self) -> bool {
        self.config.borrow().taskbar_style == TaskbarStyle::Uncluttered
    }

    fn apply_taskbar_style_live(&mut self) {
        let pm = primary_monitor_rect();
        let base_h = if self.is_uncluttered() { 40 } else { 48 };
        let scaled_h = scale_dpi(base_h, self.dpi);
        let top = if self.preview {
            (pm.bottom - scaled_h * 2).max(pm.top)
        } else {
            pm.bottom - scaled_h
        };
        self.appbar.set_monitor(pm, scaled_h);
        // SAFETY: Resizes taskbar to match Standard/Uncluttered height.
        unsafe {
            let _ = MoveWindow(
                self.hwnd,
                pm.left,
                top,
                (pm.right - pm.left).max(640),
                scaled_h,
                true,
            );
        }
        if !self.preview {
            let _ = set_work_area(self.appbar.work_area());
        }
        self.refresh_sensors();
        // SAFETY: If the active button disappears, restore focus to a visible taskbar control.
        let focused = unsafe { GetFocus() };
        let had_focus = unsafe { IsChild(self.hwnd, focused) }.as_bool();
        self.layout();
        if had_focus && !unsafe { IsWindowVisible(focused) }.as_bool() {
            let _ = unsafe { SetFocus(self.start_btn) };
        }
    }

    fn rebuild_pinned_buttons(&mut self) {
        for h in self.pin_buttons.drain(..) {
            // SAFETY: Destroys old owned child button.
            let _ = unsafe { DestroyWindow(h) };
        }
        let pins = self.config.borrow().taskbar_pins.clone();
        for (i, pin) in pins.iter().take(16).enumerate() {
            if let Ok(btn) = create_tb_button(
                self.hwnd,
                ID_TB_PIN_BASE + i,
                &truncate_label(&pin.name, 14),
                &format!("Pinned: {}", pin.name),
                &self.theme,
                self.font,
            ) {
                self.pin_buttons.push(btn);
            }
        }
    }

    fn refresh_windows(&mut self) {
        let self_hwnd = self.hwnd;
        let live: Vec<TaskbarWindowInfo> = enumerate_taskbar_windows()
            .into_iter()
            .filter(|info| info.hwnd != self_hwnd)
            .take(24)
            .collect();
        // Skip rebuilding if the set and order of windows + titles + minimized flags are unchanged,
        // preserving keyboard and screen-reader focus across periodic timer ticks.
        if self.window_buttons.len() == live.len()
            && self
                .window_buttons
                .iter()
                .zip(live.iter())
                .all(|((_, old), new)| {
                    old.hwnd == new.hwnd
                        && old.title == new.title
                        && old.is_minimized == new.is_minimized
                })
        {
            return;
        }
        // If only titles or minimized states changed for the same HWND sequence, update in place.
        if self.window_buttons.len() == live.len()
            && self
                .window_buttons
                .iter()
                .zip(live.iter())
                .all(|((_, old), new)| old.hwnd == new.hwnd)
        {
            for ((btn, old), new) in self.window_buttons.iter_mut().zip(live) {
                if old.title != new.title || old.is_minimized != new.is_minimized {
                    let label = truncate_label(&new.title, 20);
                    let acc = if new.is_minimized {
                        format!("{} (minimized)", new.title)
                    } else {
                        new.title.clone()
                    };
                    set_btn_text_and_acc(*btn, &label, &acc);
                    *old = new;
                }
            }
            return;
        }

        // Preserve keyboard focus on the matching target window if one of our buttons was focused.
        // SAFETY: Read-only query for currently focused control.
        let focused_btn = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let focused_target = self
            .window_buttons
            .iter()
            .find(|(b, _)| *b == focused_btn)
            .map(|(_, info)| info.hwnd);

        for (h, _) in self.window_buttons.drain(..) {
            // SAFETY: Destroys previous dynamic window button.
            let _ = unsafe { DestroyWindow(h) };
        }
        let mut restore_focus_btn = None;
        for (i, info) in live.into_iter().enumerate() {
            let label = truncate_label(&info.title, 20);
            let acc = if info.is_minimized {
                format!("{} (minimized)", info.title)
            } else {
                info.title.clone()
            };
            if let Ok(btn) = create_tb_button(
                self.hwnd,
                ID_TB_WIN_BASE + i,
                &label,
                &acc,
                &self.theme,
                self.font,
            ) {
                if focused_target == Some(info.hwnd) {
                    restore_focus_btn = Some(btn);
                }
                self.window_buttons.push((btn, info));
            }
        }
        self.layout();
        if let Some(btn) = restore_focus_btn {
            // SAFETY: Restores keyboard focus onto the replacement button for the same window.
            let _ = unsafe { SetFocus(btn) };
        }
    }

    fn rebuild_tray_buttons(&mut self) {
        for (h, _) in self.tray_buttons.drain(..) {
            // SAFETY: Destroys old owned tray button.
            let _ = unsafe { DestroyWindow(h) };
        }
        let items: Vec<TrayIconState> = self
            .tray_registry
            .items()
            .iter()
            .filter(|i| !i.hidden)
            .cloned()
            .collect();
        for (i, item) in items.into_iter().take(20).enumerate() {
            let name = if item.tooltip.trim().is_empty() {
                format!("Tray icon {}", item.key.uid)
            } else {
                item.tooltip.clone()
            };
            let short = truncate_label(&name, 8);
            if let Ok(btn) = create_tb_button(
                self.tray_notify_hwnd,
                ID_TB_TRAY_BASE + i,
                &short,
                &name,
                &self.theme,
                self.font,
            ) {
                self.tray_buttons.push((btn, item));
            }
        }
        self.layout();
    }

    fn refresh_sensors(&mut self) {
        let snap = self.sensors.snapshot();
        let uncluttered = self.is_uncluttered();
        self.has_battery = snap.battery_percent.is_some();

        let vol_lbl = match (snap.volume_percent, snap.muted) {
            (_, true) => "Muted".to_string(),
            (Some(p), false) if uncluttered => format!("{p}%"),
            (Some(p), false) => format!("Vol {p}%"),
            (None, false) => "No Audio".to_string(),
        };
        set_btn_text_and_acc(self.vol_btn, &vol_lbl, &format!("Volume: {vol_lbl}"));

        let net_lbl = if snap.network_connected {
            "Online"
        } else {
            "Offline"
        };
        set_btn_text_and_acc(self.net_btn, net_lbl, &format!("Network: {net_lbl}"));

        if let Some(pct) = snap.battery_percent {
            let chg = if snap.battery_charging { "+" } else { "" };
            let lbl = if uncluttered {
                format!("{pct}%{chg}")
            } else {
                format!("Bat {pct}%{chg}")
            };
            set_btn_text_and_acc(self.bat_btn, &lbl, &format!("Battery: {pct}%"));
        } else {
            set_btn_text_and_acc(self.bat_btn, "AC", "Power: AC");
        }

        set_btn_text_and_acc(
            self.kb_btn,
            &snap.keyboard_layout,
            &format!("Keyboard layout: {}", snap.keyboard_layout),
        );

        // SAFETY: Queries Windows local system time into stack struct.
        let st = unsafe { GetLocalTime() };
        let clock_lbl = format!("{:02}:{:02}", st.wHour, st.wMinute);
        let clock_acc = format!(
            "Clock {:02}:{:02}, {:04}-{:02}-{:02}",
            st.wHour, st.wMinute, st.wYear, st.wMonth, st.wDay
        );
        set_btn_text_and_acc(self.clock_btn, &clock_lbl, &clock_acc);
    }

    fn layout(&self) {
        let mut rc = RECT::default();
        // SAFETY: Queries taskbar client dimensions.
        if unsafe { GetClientRect(self.hwnd, &mut rc) }.is_err() {
            return;
        }
        let uncluttered = self.is_uncluttered();
        let elems = self.config.borrow().taskbar_elements;
        let w = (rc.right - rc.left).max(400);
        let h = (rc.bottom - rc.top).max(32);
        let pad = scale_dpi(4, self.dpi);
        let btn_h = (h - pad * 2).max(24);
        let mut lx = pad;

        // Left: Start, optional Run, optional Pinned apps
        let start_w = scale_dpi(60, self.dpi);
        let run_w = scale_dpi(48, self.dpi);
        let show_run = !uncluttered && elems.show_run_button;
        // SAFETY: Positions owned taskbar child buttons.
        unsafe {
            let _ = MoveWindow(self.start_btn, lx, pad, start_w, btn_h, true);
            lx += start_w + pad;
            if !show_run {
                let _ = ShowWindow(self.run_btn, SW_HIDE);
            } else {
                let _ = ShowWindow(self.run_btn, SW_SHOW);
                let _ = MoveWindow(self.run_btn, lx, pad, run_w, btn_h, true);
                lx += run_w + pad;
            }
        }
        let pin_w = scale_dpi(if uncluttered { 80 } else { 90 }, self.dpi);
        for &btn in &self.pin_buttons {
            // SAFETY: Shows/hides and positions owned pinned button.
            unsafe {
                if elems.show_pinned_apps {
                    let _ = ShowWindow(btn, SW_SHOW);
                    let _ = MoveWindow(btn, lx, pad, pin_w, btn_h, true);
                    lx += pin_w + pad;
                } else {
                    let _ = ShowWindow(btn, SW_HIDE);
                }
            }
        }

        // Right: Show Desktop, Clock, KB, Bat, Net, Vol, TrayNotifyWnd
        let mut rx = w - pad;
        let show_desk = elems.show_desktop_button;
        let show_clock = elems.show_clock;
        let show_bat = elems.show_battery && (!uncluttered || self.has_battery);
        let show_kb = elems.show_keyboard && !uncluttered;
        let show_net = elems.show_network;
        let show_vol = elems.show_volume;
        // SAFETY: Toggles visibility of configurable indicators.
        unsafe {
            let _ = ShowWindow(
                self.show_desk_btn,
                if show_desk { SW_SHOW } else { SW_HIDE },
            );
            let _ = ShowWindow(self.clock_btn, if show_clock { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.bat_btn, if show_bat { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.kb_btn, if show_kb { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.net_btn, if show_net { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.vol_btn, if show_vol { SW_SHOW } else { SW_HIDE });
        }

        let right_specs = [
            (self.show_desk_btn, scale_dpi(18, self.dpi), show_desk),
            (self.clock_btn, scale_dpi(60, self.dpi), show_clock),
            (self.kb_btn, scale_dpi(38, self.dpi), show_kb),
            (
                self.bat_btn,
                scale_dpi(if uncluttered { 52 } else { 68 }, self.dpi),
                show_bat,
            ),
            (self.net_btn, scale_dpi(54, self.dpi), show_net),
            (
                self.vol_btn,
                scale_dpi(if uncluttered { 50 } else { 66 }, self.dpi),
                show_vol,
            ),
        ];
        for (btn, bw, visible) in right_specs {
            if !visible {
                continue;
            }
            rx -= bw;
            // SAFETY: Positions right-aligned OS status buttons.
            unsafe {
                let _ = MoveWindow(btn, rx, pad, bw, btn_h, true);
            }
            rx -= pad;
        }

        if elems.show_system_tray {
            let tray_item_w = scale_dpi(52, self.dpi);
            let tray_w = (self.tray_buttons.len() as i32) * (tray_item_w + 2);
            let clamped_tray_w = tray_w
                .max(scale_dpi(28, self.dpi))
                .min(scale_dpi(260, self.dpi));
            rx -= clamped_tray_w;
            // SAFETY: Positions `TrayNotifyWnd` container and its tray icon child buttons.
            unsafe {
                let _ = ShowWindow(self.tray_notify_hwnd, SW_SHOW);
                let _ = MoveWindow(self.tray_notify_hwnd, rx, 0, clamped_tray_w, h, true);
            }
            for (i, &(btn, _)) in self.tray_buttons.iter().enumerate() {
                let tx = (i as i32) * (tray_item_w + 2);
                // SAFETY: Positions tray icon child button inside `TrayNotifyWnd`.
                unsafe {
                    let _ = MoveWindow(btn, tx, pad, tray_item_w, btn_h, true);
                }
            }
            rx -= pad;
        } else {
            // SAFETY: Hides system tray container when disabled in Settings.
            unsafe {
                let _ = ShowWindow(self.tray_notify_hwnd, SW_HIDE);
            }
        }

        // Center: Running window buttons sharing remaining space evenly.
        let avail = (rx - lx).max(0);
        if elems.show_running_windows && !self.window_buttons.is_empty() && avail > 40 {
            let count = self.window_buttons.len() as i32;
            let each_w = ((avail - pad * count) / count)
                .clamp(scale_dpi(64, self.dpi), scale_dpi(180, self.dpi));
            let mut wx = lx;
            for &(btn, _) in &self.window_buttons {
                if wx + 32 > rx {
                    // SAFETY: Hides overflowing window button.
                    let _ = unsafe { ShowWindow(btn, SW_HIDE) };
                    continue;
                }
                let bw = each_w.min(rx - wx);
                // SAFETY: Shows and positions running window button.
                unsafe {
                    let _ = ShowWindow(btn, SW_SHOW);
                    let _ = MoveWindow(btn, wx, pad, bw, btn_h, true);
                }
                wx += bw + pad;
            }
        } else {
            for &(btn, _) in &self.window_buttons {
                // SAFETY: Hides running window buttons when disabled in Settings.
                let _ = unsafe { ShowWindow(btn, SW_HIDE) };
            }
        }
    }

    fn handle_copy_data(&mut self, lparam: LPARAM) -> LRESULT {
        if lparam.0 == 0 {
            return LRESULT(0);
        }
        // SAFETY: `WM_COPYDATA` passes a valid `COPYDATASTRUCT` pointer for the message duration.
        let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
        if cds.lpData.is_null() || cds.cbData == 0 {
            return LRESULT(0);
        }
        // SAFETY: `lpData` points to `cbData` readable bytes marshaled by Windows.
        let data =
            unsafe { std::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize) };

        match cds.dwData {
            0 => self.handle_appbar_copydata(data),
            1 => {
                if let Ok(action) = decode_shell_tray_data(data) {
                    self.tray_registry.apply(action);
                    self.rebuild_tray_buttons();
                    return LRESULT(1);
                }
                LRESULT(0)
            }
            3 => {
                let mut rc = RECT::default();
                // SAFETY: Returns bounding rect packed for `Shell_NotifyIconGetRect`.
                if unsafe { GetWindowRect(self.tray_notify_hwnd, &mut rc) }.is_ok() {
                    let packed = ((rc.top as u32 & 0xFFFF) << 16) | (rc.left as u32 & 0xFFFF);
                    return LRESULT(packed as isize);
                }
                LRESULT(0)
            }
            _ => LRESULT(0),
        }
    }

    fn handle_appbar_copydata(&mut self, data: &[u8]) -> LRESULT {
        if data.len() < std::mem::size_of::<APPBARDATA>() + 4 {
            return LRESULT(0);
        }
        // SAFETY: Length checked above; read unaligned `APPBARDATA` and trailing `u32` message id.
        let abd: APPBARDATA =
            unsafe { std::ptr::read_unaligned(data.as_ptr().cast::<APPBARDATA>()) };
        let msg_offset = std::mem::size_of::<APPBARDATA>();
        let abm = u32::from_le_bytes([
            data[msg_offset],
            data[msg_offset + 1],
            data[msg_offset + 2],
            data[msg_offset + 3],
        ]);
        let client_hwnd = abd.hWnd.0 as usize;
        let edge = match abd.uEdge {
            0 => AppBarEdge::Left,
            1 => AppBarEdge::Top,
            2 => AppBarEdge::Right,
            _ => AppBarEdge::Bottom,
        };
        let req = ScreenRect {
            left: abd.rc.left,
            top: abd.rc.top,
            right: abd.rc.right,
            bottom: abd.rc.bottom,
        };

        let result = match abm {
            ABM_NEW => isize::from(self.appbar.register(client_hwnd)),
            ABM_REMOVE => {
                let ok = self.appbar.unregister(client_hwnd);
                if !self.preview {
                    let _ = set_work_area(self.appbar.work_area());
                }
                isize::from(ok)
            }
            ABM_QUERYPOS => {
                let _ = self.appbar.query_pos(client_hwnd, edge, req);
                1
            }
            ABM_SETPOS => {
                let _ = self.appbar.set_pos(client_hwnd, edge, req);
                if !self.preview {
                    let _ = set_work_area(self.appbar.work_area());
                }
                1
            }
            ABM_GETSTATE => 0,
            ABM_GETTASKBARPOS => 1,
            _ => 0,
        };
        LRESULT(result)
    }

    fn handle_command(&mut self, id: usize) {
        match id {
            ID_TB_START => (self.callbacks.on_toggle_start)(self.hwnd),
            ID_TB_RUN => (self.callbacks.on_open_run)(self.hwnd),
            ID_TB_VOLUME => {
                if let Ok(muted) = self.sensors.toggle_mute() {
                    self.refresh_sensors();
                    UiaAnnouncer::announce(
                        self.hwnd,
                        if muted {
                            "Volume muted"
                        } else {
                            "Volume unmuted"
                        },
                    );
                }
            }
            ID_TB_NETWORK => {
                let _ = shell_execute(self.hwnd, Path::new("ms-settings:network"), None, None);
            }
            ID_TB_BATTERY => {
                let _ = shell_execute(self.hwnd, Path::new("ms-settings:powersleep"), None, None);
            }
            ID_TB_CLOCK => {
                let _ = shell_execute(self.hwnd, Path::new("ms-settings:dateandtime"), None, None);
            }
            ID_TB_SHOW_DESKTOP => (self.callbacks.on_show_desktop)(),
            id if (ID_TB_PIN_BASE..ID_TB_WIN_BASE).contains(&id) => {
                let idx = id - ID_TB_PIN_BASE;
                if let Some(pin) = self.config.borrow().taskbar_pins.get(idx).cloned() {
                    match pin.target {
                        AppTarget::Win32Path(p) => {
                            let _ = shell_execute(self.hwnd, &p, None, None);
                        }
                        AppTarget::UwpAumid(a) => {
                            let _ = activate_uwp_app(&a);
                        }
                    }
                }
            }
            id if (ID_TB_WIN_BASE..ID_TB_TRAY_BASE).contains(&id) => {
                let idx = id - ID_TB_WIN_BASE;
                if let Some((_, info)) = self.window_buttons.get(idx) {
                    activate_or_toggle_window(info.hwnd);
                }
            }
            id if id >= ID_TB_TRAY_BASE => {
                let idx = id - ID_TB_TRAY_BASE;
                if let Some((_, icon)) = self.tray_buttons.get(idx) {
                    forward_tray_callback(icon, false);
                }
            }
            _ => {}
        }
    }

    fn prune_dead_tray_icons(&mut self) {
        let dead: Vec<u32> = self
            .tray_registry
            .items()
            .iter()
            .map(|i| i.key.hwnd)
            .filter(|&h| {
                // SAFETY: Read-only window validity check for pruning dead tray icons.
                !unsafe { IsWindow(HWND(h as usize as *mut _)) }.as_bool()
            })
            .collect();
        if !dead.is_empty() {
            for h in dead {
                self.tray_registry.remove_for_hwnd(h);
            }
            self.rebuild_tray_buttons();
        }
    }
}

fn forward_tray_callback(icon: &TrayIconState, context_menu: bool) {
    let target = HWND(icon.key.hwnd as usize as *mut _);
    if target.0.is_null() || icon.callback_msg == 0 {
        return;
    }
    let event = if context_menu {
        if icon.version >= 4 {
            WM_CONTEXTMENU
        } else {
            WM_RBUTTONUP
        }
    } else {
        WM_LBUTTONUP
    };
    if icon.version >= 4 {
        let mut pt = POINT::default();
        // SAFETY: Queries cursor screen position for v4 tray callback payload.
        let _ = unsafe { GetCursorPos(&mut pt) };
        let wp = (((pt.y as u32 & 0xFFFF) << 16) | (pt.x as u32 & 0xFFFF)) as usize;
        let lp = (((icon.key.uid & 0xFFFF) << 16) | (event & 0xFFFF)) as isize;
        // SAFETY: Asynchronous `PostMessageW` to tray icon owner window.
        let _ = unsafe { PostMessageW(target, icon.callback_msg, WPARAM(wp), LPARAM(lp)) };
    } else {
        // SAFETY: Asynchronous v0/v3 tray callback notification.
        let _ = unsafe {
            PostMessageW(
                target,
                icon.callback_msg,
                WPARAM(icon.key.uid as usize),
                LPARAM(event as isize),
            )
        };
    }
}

fn show_window_button_menu(owner: HWND, target: HWND) {
    // SAFETY: Creates temporary popup menu destroyed below.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    for (id, label) in [
        (1usize, "&Restore"),
        (2, "&Minimize"),
        (3, "Ma&ximize"),
        (4, "&Close"),
    ] {
        let w = to_wide(label);
        // SAFETY: Appends menu item to owned popup menu.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
    }
    let mut pt = POINT::default();
    // SAFETY: Displays accessible menu and frees handle.
    let cmd = unsafe {
        let _ = GetCursorPos(&mut pt);
        let sel = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            pt.x,
            pt.y,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        sel.0 as usize
    };
    match cmd {
        1 => send_window_syscommand(target, SC_RESTORE as usize),
        2 => send_window_syscommand(target, SC_MINIMIZE as usize),
        3 => send_window_syscommand(target, SC_MAXIMIZE as usize),
        4 => send_window_syscommand(target, SC_CLOSE as usize),
        _ => {}
    }
}

fn create_tb_button(
    parent: HWND,
    id: usize,
    text: &str,
    acc_name: &str,
    theme: &ThemeState,
    font: HFONT,
) -> Win32Result<HWND> {
    let cls = to_wide("BUTTON");
    let w = to_wide(text);
    // SAFETY: Creates accessible taskbar child pushbutton.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_FLAT as u32)),
            0,
            0,
            40,
            32,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    }?;
    apply_control_theme(hwnd, theme);
    let _ = set_accessible_name(hwnd, acc_name);
    if !font.0.is_null() {
        // SAFETY: Sets UI font on created button.
        unsafe {
            let _ = SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
    Ok(hwnd)
}

fn set_btn_text_and_acc(hwnd: HWND, text: &str, acc_name: &str) {
    let w = to_wide(text);
    // SAFETY: Updates button caption and accessible name.
    let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(w.as_ptr())) };
    let _ = set_accessible_name(hwnd, acc_name);
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

unsafe extern "system" fn tray_notify_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COMMAND || msg == WM_CONTEXTMENU {
        // SAFETY: Forwards tray child button commands and context menu requests to parent taskbar.
        if let Ok(parent) = unsafe { windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd) } {
            if !parent.0.is_null() {
                return unsafe { SendMessageW(parent, msg, wparam, lparam) };
            }
        }
    }
    // SAFETY: Default window procedure for `TrayNotifyWnd`.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn clone_taskbar_state(hwnd: HWND) -> Option<Rc<RefCell<TaskbarWindow>>> {
    // SAFETY: Reads `Rc<RefCell<TaskbarWindow>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<TaskbarWindow>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state while this frame runs.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

fn show_taskbar_settings_menu_modal(state_rc: &Rc<RefCell<TaskbarWindow>>) {
    let snapshot = state_rc.try_borrow().ok().map(|tb| {
        let cfg = tb.config.borrow();
        (
            tb.hwnd,
            cfg.start_menu_style,
            cfg.taskbar_style,
            Rc::clone(&tb.config),
            Rc::clone(&tb.callbacks.on_open_explorer),
            Rc::clone(&tb.callbacks.on_open_run),
            Rc::clone(&tb.callbacks.on_desktop_visibility),
        )
    });
    let Some((
        hwnd,
        start_style,
        tb_style,
        config,
        on_open_explorer,
        on_open_run,
        on_desktop_visibility,
    )) = snapshot
    else {
        return;
    };
    // SAFETY: Creates temporary accessible popup menu destroyed below.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let entries = [
        (
            if start_style == StartMenuStyle::Win11 {
                2
            } else {
                1
            },
            crate::settings_dialog::start_style_action(start_style),
        ),
        (3, crate::settings_dialog::taskbar_style_action(tb_style)),
    ];
    for (id, label) in entries {
        let w = to_wide(label);
        // SAFETY: Appends one action per setting to the owned popup.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
    }
    // SAFETY: Appends separator and quick utilities.
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        for (id, label) in [
            (
                9usize,
                "OxiPlorer &Settings (Customize Taskbar / Desktop)...",
            ),
            (10, "Task &Manager"),
            (11, "File &Explorer"),
            (12, "&Run..."),
        ] {
            let w = to_wide(label);
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr()));
        }
    }

    let mut pt = POINT::default();
    // SAFETY: Shows modal popup menu and frees handle; no `RefCell` borrow held.
    let cmd = unsafe {
        let _ = GetCursorPos(&mut pt);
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
            let mut updated = config.borrow().clone();
            updated.start_menu_style = StartMenuStyle::Win11;
            if !crate::preferences::save(hwnd, &updated) {
                return;
            }
            *config.borrow_mut() = updated;
            UiaAnnouncer::announce(hwnd, "Start menu set to Windows 11 style");
        }
        2 => {
            let mut updated = config.borrow().clone();
            updated.start_menu_style = StartMenuStyle::ClassicWin7;
            if !crate::preferences::save(hwnd, &updated) {
                return;
            }
            *config.borrow_mut() = updated;
            UiaAnnouncer::announce(hwnd, "Start menu set to Classic Windows 7 style");
        }
        3 => {
            let next = if tb_style == TaskbarStyle::Uncluttered {
                TaskbarStyle::Standard
            } else {
                TaskbarStyle::Uncluttered
            };
            let mut updated = config.borrow().clone();
            updated.taskbar_style = next;
            if !crate::preferences::save(hwnd, &updated) {
                return;
            }
            *config.borrow_mut() = updated;
            if let Ok(mut tb) = state_rc.try_borrow_mut() {
                tb.apply_taskbar_style_live();
            }
            UiaAnnouncer::announce(
                hwnd,
                if next == TaskbarStyle::Uncluttered {
                    "Uncluttered taskbar enabled"
                } else {
                    "Standard taskbar enabled"
                },
            );
        }
        9 => {
            let current = config.borrow().clone();
            if let Some(updated) = crate::settings_dialog::show_settings_dialog(hwnd, &current) {
                let show_desk = updated.show_desktop;
                if !crate::preferences::save(hwnd, &updated) {
                    return;
                }
                *config.borrow_mut() = updated;
                if let Ok(mut tb) = state_rc.try_borrow_mut() {
                    tb.apply_taskbar_style_live();
                }
                on_desktop_visibility(show_desk);
                UiaAnnouncer::announce(hwnd, "OxiPlorer settings saved");
            }
        }
        10 => {
            let _ = shell_execute(hwnd, Path::new("taskmgr.exe"), None, None);
        }
        11 => on_open_explorer(Location::ThisPc),
        12 => on_open_run(hwnd),
        _ => {}
    }
}

impl TaskbarWindow {
    /// Returns the logical Taskbar focus zones matching standard Windows Taskbar behavior:
    /// `Tab` / `Shift+Tab` moves between zones; `Left` / `Right` / `Home` / `End` moves within a zone.
    fn focus_zones(&self) -> Vec<(&'static str, Vec<HWND>)> {
        let mut zones: Vec<(&'static str, Vec<HWND>)> = Vec::new();
        let mut start_zone = vec![self.start_btn];
        if !self.is_uncluttered() {
            start_zone.push(self.run_btn);
        }
        zones.push(("Start", start_zone));

        let mut running_zone: Vec<HWND> = Vec::new();
        running_zone.extend(self.pin_buttons.iter().copied());
        running_zone.extend(self.window_buttons.iter().map(|(h, _)| *h));
        if !running_zone.is_empty() {
            zones.push(("Running applications", running_zone));
        }

        let mut tray_zone: Vec<HWND> = Vec::new();
        tray_zone.extend(self.tray_buttons.iter().map(|(h, _)| *h));
        for btn in [
            self.vol_btn,
            self.net_btn,
            self.bat_btn,
            self.kb_btn,
            self.clock_btn,
        ] {
            // SAFETY: Read-only visibility query on owned taskbar buttons.
            if unsafe { IsWindowVisible(btn) }.as_bool() {
                tray_zone.push(btn);
            }
        }
        if !tray_zone.is_empty() {
            zones.push(("System tray", tray_zone));
        }

        zones.push(("Show desktop", vec![self.show_desk_btn]));
        // A button can be hidden by preferences, a hidden parent or a narrow monitor.
        // Never put an unreachable control in the screen reader's focus order.
        zones.retain_mut(|(_, items)| {
            items.retain(|h| unsafe { IsWindowVisible(*h) }.as_bool());
            !items.is_empty()
        });
        zones
    }
}

/// Intercepts Windows-standard grouped Taskbar keyboard navigation:
/// - `Tab` / `Shift+Tab` switches between logical Taskbar zones (Start, Running applications, System tray, Show desktop)
/// - `Left` / `Right` / `Home` / `End` moves across items inside the active zone
/// - `Enter` activates the focused item, `Apps` / `Shift+F10` opens its context menu.
pub fn handle_taskbar_key(taskbar_hwnd: HWND, msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    // SAFETY: Checks whether the focused control belongs to the taskbar.
    let belongs = msg.hwnd == taskbar_hwnd || unsafe { IsChild(taskbar_hwnd, msg.hwnd) }.as_bool();
    if !belongs {
        return false;
    }
    let vk = msg.wParam.0 as u16;
    // SAFETY: Read-only shift state and focus query.
    let shift = unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 };
    let focused = unsafe { GetFocus() };

    if vk == VK_APPS.0 || (shift && vk == VK_F10.0) {
        // SAFETY: Dispatches standard `WM_CONTEXTMENU` for the focused taskbar control.
        let _ = unsafe {
            PostMessageW(
                taskbar_hwnd,
                WM_CONTEXTMENU,
                WPARAM(focused.0 as usize),
                LPARAM(-1),
            )
        };
        return true;
    }
    if vk == VK_RETURN.0 && focused != taskbar_hwnd {
        // SAFETY: Activates focused native taskbar BUTTON with Enter (in addition to Space).
        let _ = unsafe { SendMessageW(focused, BM_CLICK, WPARAM(0), LPARAM(0)) };
        return true;
    }

    if matches!(
        vk,
        x if x == VK_TAB.0
            || x == VK_LEFT.0
            || x == VK_RIGHT.0
            || x == VK_HOME.0
            || x == VK_END.0
    ) {
        let Some(state_rc) = clone_taskbar_state(taskbar_hwnd) else {
            return false;
        };
        let target_and_announce = state_rc.try_borrow().ok().and_then(|tb| {
            let zones = tb.focus_zones();
            if zones.is_empty() {
                return None;
            }
            let (cur_zone, cur_idx) = zones
                .iter()
                .enumerate()
                .find_map(|(zi, (_, items))| {
                    items.iter().position(|&h| h == focused).map(|ii| (zi, ii))
                })
                .unwrap_or((0, 0));

            if vk == VK_TAB.0 {
                let next_zone = if shift {
                    if cur_zone == 0 {
                        zones.len() - 1
                    } else {
                        cur_zone - 1
                    }
                } else {
                    (cur_zone + 1) % zones.len()
                };
                let (zone_name, items) = &zones[next_zone];
                let first = *items.first()?;
                let ann = if items.len() > 1 {
                    Some(format!("{zone_name}, {} items", items.len()))
                } else {
                    None
                };
                Some((first, ann))
            } else {
                let items = &zones[cur_zone].1;
                if items.is_empty() {
                    return None;
                }
                let next_idx = if vk == VK_HOME.0 {
                    0
                } else if vk == VK_END.0 {
                    items.len() - 1
                } else if vk == VK_LEFT.0 {
                    if cur_idx == 0 {
                        items.len() - 1
                    } else {
                        cur_idx - 1
                    }
                } else {
                    (cur_idx + 1) % items.len()
                };
                Some((items[next_idx], None))
            }
        });

        if let Some((target, ann)) = target_and_announce {
            // SAFETY: Moves keyboard focus to target taskbar button.
            let _ = unsafe { SetFocus(target) };
            if let Some(msg_text) = ann {
                UiaAnnouncer::announce(taskbar_hwnd, &msg_text);
            }
            return true;
        }
    }
    false
}

unsafe extern "system" fn taskbar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Cleans up timers, GDI font, owned `Rc<RefCell<TaskbarWindow>>`, and exits shell message loop.
        unsafe {
            let _ = KillTimer(hwnd, TIMER_CLOCK_AND_SENSORS);
            let _ = KillTimer(hwnd, TIMER_WINDOW_SYNC);
        }
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            // SAFETY: Matches `Rc::into_raw` stored in `TaskbarWindow::create`.
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<TaskbarWindow>) };
            if let Ok(tb) = rc.try_borrow() {
                delete_font(tb.font);
            }
            drop(rc);
        }
        // SAFETY: Signals shell message loop to exit cleanly.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_taskbar_state(hwnd) {
        let shell_hook_msg = state_rc
            .try_borrow()
            .map(|tb| tb.shell_hook_msg)
            .unwrap_or(0);
        if shell_hook_msg != 0 && msg == shell_hook_msg {
            let event = (wparam.0 & 0x7FFF) as u32;
            match event {
                HSHELL_TASKMAN => {
                    let cb = state_rc
                        .try_borrow()
                        .ok()
                        .map(|tb| Rc::clone(&tb.callbacks.on_toggle_start));
                    if let Some(f) = cb {
                        f(hwnd);
                    }
                }
                HSHELL_WINDOWCREATED
                | HSHELL_WINDOWDESTROYED
                | HSHELL_WINDOWACTIVATED
                | HSHELL_REDRAW => {
                    if let Ok(mut tb) = state_rc.try_borrow_mut() {
                        tb.refresh_windows();
                    }
                }
                _ => {}
            }
            return LRESULT(0);
        }
        match msg {
            WM_SETFOCUS => {
                if let Ok(tb) = state_rc.try_borrow() {
                    // SAFETY: Moves top-level taskbar focus directly to Start button for screen readers.
                    let _ = unsafe { SetFocus(tb.start_btn) };
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => {
                if let Ok(tb) = state_rc.try_borrow() {
                    if tb.theme.use_custom_chrome() {
                        let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                        let mut rc = RECT::default();
                        let border_color = if tb.theme.dark_mode {
                            0x003D_3D3D
                        } else {
                            0x00D4_D4D4
                        };
                        // SAFETY: Paints taskbar surface and crisp 1px top divider line.
                        unsafe {
                            let _ = GetClientRect(hwnd, &mut rc);
                            let brush = CreateSolidBrush(COLORREF(tb.theme.colors.chrome_bg.0));
                            let _ = FillRect(hdc, &rc, brush);
                            let _ = DeleteObject(brush);

                            let top_line = RECT {
                                left: rc.left,
                                top: rc.top,
                                right: rc.right,
                                bottom: rc.top + 1,
                            };
                            let line_brush = CreateSolidBrush(COLORREF(border_color));
                            let _ = FillRect(hdc, &top_line, line_brush);
                            let _ = DeleteObject(line_brush);
                        }
                        return LRESULT(1);
                    }
                }
            }
            WM_COPYDATA => {
                if let Ok(mut tb) = state_rc.try_borrow_mut() {
                    return tb.handle_copy_data(lparam);
                }
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                // Extract callbacks before invoking to avoid holding `RefCell` across modal UI.
                let cb_action = state_rc.try_borrow().ok().and_then(|tb| match id {
                    ID_TB_START => {
                        Some((Some(Rc::clone(&tb.callbacks.on_toggle_start)), None, None))
                    }
                    ID_TB_RUN => Some((None, Some(Rc::clone(&tb.callbacks.on_open_run)), None)),
                    ID_TB_SHOW_DESKTOP => {
                        Some((None, None, Some(Rc::clone(&tb.callbacks.on_show_desktop))))
                    }
                    _ => None,
                });
                if let Some((start_cb, run_cb, desk_cb)) = cb_action {
                    if let Some(f) = start_cb {
                        f(hwnd);
                    } else if let Some(f) = run_cb {
                        f(hwnd);
                    } else if let Some(f) = desk_cb {
                        f();
                    }
                } else if let Ok(mut tb) = state_rc.try_borrow_mut() {
                    tb.handle_command(id);
                }
                return LRESULT(0);
            }
            WM_CONTEXTMENU => {
                let source_hwnd = HWND(wparam.0 as *mut _);
                enum CtxKind {
                    QuickLink(Rc<dyn Fn(HWND, bool)>, bool),
                    WindowBtn(HWND),
                    TrayIcon(TrayIconState),
                    Background,
                }
                let from_keyboard = lparam.0 == -1;
                let kind = state_rc.try_borrow().ok().map(|tb| {
                    if source_hwnd == tb.start_btn {
                        CtxKind::QuickLink(Rc::clone(&tb.callbacks.on_quick_link), from_keyboard)
                    } else if let Some((_, info)) =
                        tb.window_buttons.iter().find(|(b, _)| *b == source_hwnd)
                    {
                        CtxKind::WindowBtn(info.hwnd)
                    } else if let Some((_, icon)) =
                        tb.tray_buttons.iter().find(|(b, _)| *b == source_hwnd)
                    {
                        CtxKind::TrayIcon(icon.clone())
                    } else {
                        CtxKind::Background
                    }
                });
                if let Some(k) = kind {
                    match k {
                        CtxKind::QuickLink(f, kbd) => f(hwnd, kbd),
                        CtxKind::WindowBtn(target) => show_window_button_menu(hwnd, target),
                        CtxKind::TrayIcon(icon) => forward_tray_callback(&icon, true),
                        CtxKind::Background => show_taskbar_settings_menu_modal(&state_rc),
                    }
                }
                return LRESULT(0);
            }
            m if crate::preferences::changed(m) => {
                if let Ok(mut tb) = state_rc.try_borrow_mut() {
                    tb.reload_settings();
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                if let Ok(mut tb) = state_rc.try_borrow_mut() {
                    if wparam.0 == TIMER_CLOCK_AND_SENSORS {
                        tb.refresh_sensors();
                    } else if wparam.0 == TIMER_WINDOW_SYNC {
                        tb.prune_dead_tray_icons();
                        tb.refresh_windows();
                    }
                }
                return LRESULT(0);
            }
            WM_POWERBROADCAST | WM_INPUTLANGCHANGE => {
                if let Ok(mut tb) = state_rc.try_borrow_mut() {
                    tb.refresh_sensors();
                }
                return LRESULT(0);
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                if let Ok(mut tb) = state_rc.try_borrow_mut() {
                    tb.theme = detect_theme();
                    apply_window_theme(hwnd, &tb.theme, false);
                    for btn in [
                        tb.start_btn,
                        tb.run_btn,
                        tb.vol_btn,
                        tb.net_btn,
                        tb.bat_btn,
                        tb.kb_btn,
                        tb.clock_btn,
                        tb.show_desk_btn,
                    ] {
                        apply_control_theme(btn, &tb.theme);
                    }
                    for &btn in &tb.pin_buttons {
                        apply_control_theme(btn, &tb.theme);
                    }
                    for &(btn, _) in &tb.window_buttons {
                        apply_control_theme(btn, &tb.theme);
                    }
                    for &(btn, _) in &tb.tray_buttons {
                        apply_control_theme(btn, &tb.theme);
                    }
                    tb.apply_taskbar_style_live();
                }
                // SAFETY: Repaints taskbar with refreshed theme colors.
                unsafe {
                    let _ = InvalidateRect(hwnd, None, true);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
