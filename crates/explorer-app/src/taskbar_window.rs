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
use explorer_win32::theme::{apply_control_theme, detect_theme, ThemeState};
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
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, IsWindow, KillTimer, MoveWindow,
    PostMessageW, PostQuitMessage, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TrackPopupMenuEx, GWLP_USERDATA, HMENU, HSHELL_REDRAW, HSHELL_TASKMAN,
    HSHELL_WINDOWACTIVATED, HSHELL_WINDOWCREATED, HSHELL_WINDOWDESTROYED, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, SW_HIDE, SW_SHOW,
    SW_SHOWNOACTIVATE, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND,
    WM_CONTEXTMENU, WM_COPYDATA, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_INPUTLANGCHANGE, WM_LBUTTONUP,
    WM_NCDESTROY, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETFONT, WM_SETTINGCHANGE, WM_TIMER,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_TABSTOP, WS_VISIBLE,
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
    /// Invoked when right-clicking Start (`Win+X` Quick Link menu).
    pub on_quick_link: Rc<dyn Fn(HWND)>,
    /// Invoked when launching File Explorer from taskbar settings menu.
    pub on_open_explorer: Rc<dyn Fn(Location)>,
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
        let title = to_wide("Taskbar");
        // SAFETY: Valid registered class name and primary monitor screen coordinates.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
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
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        Ok(hwnd)
    }

    /// Moves keyboard focus to the Start/Taskbar strip (`Win+T`).
    pub fn focus_taskbar_strip(taskbar_hwnd: HWND) {
        if let Some(state_rc) = clone_taskbar_state(taskbar_hwnd) {
            if let Ok(tb) = state_rc.try_borrow() {
                let target = tb
                    .window_buttons
                    .first()
                    .map(|(b, _)| *b)
                    .unwrap_or(tb.start_btn);
                // SAFETY: Moves keyboard focus to first taskbar button.
                let _ = unsafe { SetFocus(target) };
            }
        }
    }

    /// Moves keyboard focus to the System Tray / OS indicators (`Win+B`).
    pub fn focus_system_tray(taskbar_hwnd: HWND) {
        if let Some(state_rc) = clone_taskbar_state(taskbar_hwnd) {
            if let Ok(tb) = state_rc.try_borrow() {
                let target = tb
                    .tray_buttons
                    .first()
                    .map(|(b, _)| *b)
                    .unwrap_or(tb.vol_btn);
                // SAFETY: Moves keyboard focus to first tray indicator button.
                let _ = unsafe { SetFocus(target) };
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
        self.layout();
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
        let live: Vec<TaskbarWindowInfo> =
            enumerate_taskbar_windows().into_iter().take(24).collect();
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
        let w = (rc.right - rc.left).max(400);
        let h = (rc.bottom - rc.top).max(32);
        let pad = scale_dpi(4, self.dpi);
        let btn_h = (h - pad * 2).max(24);
        let mut lx = pad;

        // Left: Start, optional Run (hidden in Uncluttered mode), Pinned apps
        let start_w = scale_dpi(60, self.dpi);
        let run_w = scale_dpi(48, self.dpi);
        // SAFETY: Positions owned taskbar child buttons.
        unsafe {
            let _ = MoveWindow(self.start_btn, lx, pad, start_w, btn_h, true);
            lx += start_w + pad;
            if uncluttered {
                let _ = ShowWindow(self.run_btn, SW_HIDE);
            } else {
                let _ = ShowWindow(self.run_btn, SW_SHOW);
                let _ = MoveWindow(self.run_btn, lx, pad, run_w, btn_h, true);
                lx += run_w + pad;
            }
        }
        let pin_w = scale_dpi(if uncluttered { 80 } else { 90 }, self.dpi);
        for &btn in &self.pin_buttons {
            // SAFETY: Positions owned pinned button.
            unsafe {
                let _ = MoveWindow(btn, lx, pad, pin_w, btn_h, true);
            }
            lx += pin_w + pad;
        }

        // Right: Show Desktop, Clock, optional KB, optional Bat, Net, Vol, TrayNotifyWnd
        let mut rx = w - pad;
        let show_bat = !uncluttered || self.has_battery;
        let show_kb = !uncluttered;
        // SAFETY: Toggles visibility of optional indicators in Uncluttered mode.
        unsafe {
            let _ = ShowWindow(self.bat_btn, if show_bat { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.kb_btn, if show_kb { SW_SHOW } else { SW_HIDE });
        }

        let right_specs = [
            (self.show_desk_btn, scale_dpi(18, self.dpi), true),
            (self.clock_btn, scale_dpi(60, self.dpi), true),
            (self.kb_btn, scale_dpi(38, self.dpi), show_kb),
            (
                self.bat_btn,
                scale_dpi(if uncluttered { 52 } else { 68 }, self.dpi),
                show_bat,
            ),
            (self.net_btn, scale_dpi(54, self.dpi), true),
            (
                self.vol_btn,
                scale_dpi(if uncluttered { 50 } else { 66 }, self.dpi),
                true,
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

        let tray_item_w = scale_dpi(52, self.dpi);
        let tray_w = (self.tray_buttons.len() as i32) * (tray_item_w + 2);
        let clamped_tray_w = tray_w
            .max(scale_dpi(28, self.dpi))
            .min(scale_dpi(260, self.dpi));
        rx -= clamped_tray_w;
        // SAFETY: Positions `TrayNotifyWnd` container and its tray icon child buttons.
        unsafe {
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

        // Center: Running window buttons sharing remaining space evenly.
        let avail = (rx - lx).max(0);
        if !self.window_buttons.is_empty() && avail > 40 {
            let count = self.window_buttons.len() as i32;
            let each_w = ((avail - pad * count) / count)
                .clamp(scale_dpi(64, self.dpi), scale_dpi(180, self.dpi));
            let mut wx = lx;
            for &(btn, _) in &self.window_buttons {
                if wx + 32 > rx {
                    break;
                }
                let bw = each_w.min(rx - wx);
                // SAFETY: Positions running window button.
                unsafe {
                    let _ = MoveWindow(btn, wx, pad, bw, btn_h, true);
                }
                wx += bw + pad;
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
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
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
        )
    });
    let Some((hwnd, start_style, tb_style, config, on_open_explorer, on_open_run)) = snapshot
    else {
        return;
    };
    // SAFETY: Creates temporary accessible popup menu destroyed below.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let entries = [
        (
            1usize,
            "Start menu: Windows &11",
            start_style == StartMenuStyle::Win11,
        ),
        (
            2,
            "Start menu: Classic Windows &7",
            start_style == StartMenuStyle::ClassicWin7,
        ),
        (
            3,
            "&Uncluttered taskbar",
            tb_style == TaskbarStyle::Uncluttered,
        ),
    ];
    for (id, label, checked) in entries {
        let w = to_wide(label);
        let flag = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
        // SAFETY: Appends menu item to owned popup menu.
        let _ = unsafe { AppendMenuW(menu, flag, id, PCWSTR(w.as_ptr())) };
    }
    // SAFETY: Appends separator and quick utilities.
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        for (id, label) in [
            (10usize, "Task &Manager"),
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
            {
                let mut cfg = config.borrow_mut();
                cfg.start_menu_style = StartMenuStyle::Win11;
                let _ = cfg.save(&AppConfig::default_config_path());
            }
            UiaAnnouncer::announce(hwnd, "Start menu set to Windows 11 style");
        }
        2 => {
            {
                let mut cfg = config.borrow_mut();
                cfg.start_menu_style = StartMenuStyle::ClassicWin7;
                let _ = cfg.save(&AppConfig::default_config_path());
            }
            UiaAnnouncer::announce(hwnd, "Start menu set to Classic Windows 7 style");
        }
        3 => {
            let next = if tb_style == TaskbarStyle::Uncluttered {
                TaskbarStyle::Standard
            } else {
                TaskbarStyle::Uncluttered
            };
            {
                let mut cfg = config.borrow_mut();
                cfg.taskbar_style = next;
                let _ = cfg.save(&AppConfig::default_config_path());
            }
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
        10 => {
            let _ = shell_execute(hwnd, Path::new("taskmgr.exe"), None, None);
        }
        11 => on_open_explorer(Location::ThisPc),
        12 => on_open_run(hwnd),
        _ => {}
    }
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
            WM_ERASEBKGND => {
                if let Ok(tb) = state_rc.try_borrow() {
                    if tb.theme.use_custom_chrome() {
                        let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                        let mut rc = RECT::default();
                        // SAFETY: Paints taskbar background surface using temporary brush.
                        unsafe {
                            let _ = GetClientRect(hwnd, &mut rc);
                            let brush = CreateSolidBrush(COLORREF(tb.theme.colors.chrome_bg.0));
                            let _ = FillRect(hdc, &rc, brush);
                            let _ = DeleteObject(brush);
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
                    QuickLink(Rc<dyn Fn(HWND)>),
                    WindowBtn(HWND),
                    TrayIcon(TrayIconState),
                    Background,
                }
                let kind = state_rc.try_borrow().ok().map(|tb| {
                    if source_hwnd == tb.start_btn {
                        CtxKind::QuickLink(Rc::clone(&tb.callbacks.on_quick_link))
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
                        CtxKind::QuickLink(f) => f(hwnd),
                        CtxKind::WindowBtn(target) => show_window_button_menu(hwnd, target),
                        CtxKind::TrayIcon(icon) => forward_tray_callback(&icon, true),
                        CtxKind::Background => show_taskbar_settings_menu_modal(&state_rc),
                    }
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
