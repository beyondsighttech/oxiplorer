//! Accessible Settings dialog (`Tools -> Settings...` and Taskbar -> `Settings...`)
//! allowing full customization of Start Menu style, Taskbar density, individual Taskbar
//! elements (Run, Pins, Running apps, Tray, Volume, Network, Battery, Keyboard, Clock,
//! Show desktop), Hide Desktop completely, and File Explorer options.

use std::cell::RefCell;
use std::rc::Rc;

use explorer_core::{AppConfig, StartMenuStyle, TaskbarElements, TaskbarStyle};
use explorer_win32::theme::{apply_control_theme, apply_window_theme, detect_theme};
use explorer_win32::uia::set_accessible_name;
use explorer_win32::window::{
    create_ui_font, current_hinstance, delete_font, register_window_class, scale_dpi, to_wide,
    window_dpi,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetDlgCtrlID, GetMessageW,
    GetNextDlgTabItem, GetWindowLongPtrW, GetWindowRect, IsChild, IsWindow, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, BM_CLICK, BM_GETCHECK,
    BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL,
    CB_SETCURSEL, GWLP_USERDATA, HMENU, MSG, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_NCDESTROY, WM_SETFOCUS, WM_SETFONT, WS_CAPTION, WS_CHILD,
    WS_EX_CONTROLPARENT, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const SETTINGS_DLG_CLASS: &str = "OxiPlorerSettingsDialog";

const ID_SET_START_STYLE: usize = 7301;
const ID_SET_TB_STYLE: usize = 7302;
const ID_SET_HIDE_DESKTOP: usize = 7303;
const ID_SET_TB_RUN: usize = 7310;
const ID_SET_TB_PINS: usize = 7311;
const ID_SET_TB_WINDOWS: usize = 7312;
const ID_SET_TB_TRAY: usize = 7313;
const ID_SET_TB_VOL: usize = 7314;
const ID_SET_TB_NET: usize = 7315;
const ID_SET_TB_BAT: usize = 7316;
const ID_SET_TB_KB: usize = 7317;
const ID_SET_TB_CLOCK: usize = 7318;
const ID_SET_TB_SHOW_DESK: usize = 7319;
const ID_SET_SHOW_HIDDEN: usize = 7320;
const ID_SET_SHOW_EXT: usize = 7321;
const ID_SET_SAVE: usize = 7330;
const ID_SET_CANCEL: usize = 7331;

struct SettingsDlgState {
    hwnd: HWND,
    font: HFONT,
    start_combo: HWND,
    tb_style_combo: HWND,
    chk_hide_desktop: HWND,
    chk_tb_run: HWND,
    chk_tb_pins: HWND,
    chk_tb_windows: HWND,
    chk_tb_tray: HWND,
    chk_tb_vol: HWND,
    chk_tb_net: HWND,
    chk_tb_bat: HWND,
    chk_tb_kb: HWND,
    chk_tb_clock: HWND,
    chk_tb_show_desk: HWND,
    chk_show_hidden: HWND,
    chk_show_ext: HWND,
    base_cfg: AppConfig,
    result: Option<AppConfig>,
    done: bool,
}

/// Shows the accessible OxiPlorer Settings modal dialog.
///
/// Returns `Some(updated_config)` if the user clicked Save, or `None` on Cancel.
#[must_use]
pub fn show_settings_dialog(owner: HWND, current: &AppConfig) -> Option<AppConfig> {
    let _ = register_window_class(SETTINGS_DLG_CLASS, Some(settings_dlg_proc));
    let theme = detect_theme();
    let dpi = window_dpi(owner);
    let w = scale_dpi(540, dpi);
    let h = scale_dpi(520, dpi);
    let (x, y) = center_over_owner(owner, w, h);

    let cls = to_wide(SETTINGS_DLG_CLASS);
    let title = to_wide("OxiPlorer Settings");
    // SAFETY: Creates modal popup Settings dialog owned by `owner`.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            owner,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_window_theme(hwnd, &theme, false);
    let font = create_ui_font(dpi, 9, false);

    let pad = scale_dpi(14, dpi);
    let lbl_w = scale_dpi(150, dpi);
    let field_x = pad + lbl_w + scale_dpi(8, dpi);
    let field_w = w - field_x - pad - scale_dpi(14, dpi);
    let row_h = scale_dpi(24, dpi);
    let mut cy = pad;

    create_label(
        hwnd,
        "&Start menu style:",
        (pad, cy + 3, lbl_w, row_h),
        font,
    );
    let start_combo = create_dropdown(
        hwnd,
        ID_SET_START_STYLE,
        "Start menu style",
        (field_x, cy, field_w, scale_dpi(120, dpi)),
        &theme,
        font,
    )?;
    add_combo_items(
        start_combo,
        &[
            "Windows 11 (Single column)",
            "Classic Windows 7 (Two column)",
        ],
        usize::from(current.start_menu_style == StartMenuStyle::ClassicWin7),
    );
    cy += row_h + scale_dpi(8, dpi);

    create_label(hwnd, "&Taskbar mode:", (pad, cy + 3, lbl_w, row_h), font);
    let tb_style_combo = create_dropdown(
        hwnd,
        ID_SET_TB_STYLE,
        "Taskbar mode",
        (field_x, cy, field_w, scale_dpi(120, dpi)),
        &theme,
        font,
    )?;
    add_combo_items(
        tb_style_combo,
        &["Standard (Full)", "Uncluttered (Minimal)"],
        usize::from(current.taskbar_style == TaskbarStyle::Uncluttered),
    );
    cy += row_h + scale_dpi(12, dpi);

    let full_w = w - pad * 2 - scale_dpi(14, dpi);
    let chk_hide_desktop = create_checkbox(
        hwnd,
        ID_SET_HIDE_DESKTOP,
        "&Hide Desktop completely (shell mode — taskbar & apps only)",
        !current.show_desktop,
        (pad, cy, full_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + scale_dpi(10, dpi);

    create_label(
        hwnd,
        "Taskbar items to show (uncheck to hide):",
        (pad, cy, full_w, scale_dpi(20, dpi)),
        font,
    );
    cy += scale_dpi(22, dpi);

    let col_w = full_w / 2 - scale_dpi(6, dpi);
    let col2_x = pad + col_w + scale_dpi(12, dpi);
    let te = current.taskbar_elements;

    let chk_tb_run = create_checkbox(
        hwnd,
        ID_SET_TB_RUN,
        "Show &Run button",
        te.show_run_button,
        (pad, cy, col_w, row_h),
        &theme,
        font,
    )?;
    let chk_tb_vol = create_checkbox(
        hwnd,
        ID_SET_TB_VOL,
        "Show &Volume",
        te.show_volume,
        (col2_x, cy, col_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + 2;

    let chk_tb_pins = create_checkbox(
        hwnd,
        ID_SET_TB_PINS,
        "Show &Pinned apps",
        te.show_pinned_apps,
        (pad, cy, col_w, row_h),
        &theme,
        font,
    )?;
    let chk_tb_net = create_checkbox(
        hwnd,
        ID_SET_TB_NET,
        "Show &Network status",
        te.show_network,
        (col2_x, cy, col_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + 2;

    let chk_tb_windows = create_checkbox(
        hwnd,
        ID_SET_TB_WINDOWS,
        "Show Running &windows",
        te.show_running_windows,
        (pad, cy, col_w, row_h),
        &theme,
        font,
    )?;
    let chk_tb_bat = create_checkbox(
        hwnd,
        ID_SET_TB_BAT,
        "Show &Battery / Power",
        te.show_battery,
        (col2_x, cy, col_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + 2;

    let chk_tb_tray = create_checkbox(
        hwnd,
        ID_SET_TB_TRAY,
        "Show System &tray icons",
        te.show_system_tray,
        (pad, cy, col_w, row_h),
        &theme,
        font,
    )?;
    let chk_tb_kb = create_checkbox(
        hwnd,
        ID_SET_TB_KB,
        "Show &Keyboard layout",
        te.show_keyboard,
        (col2_x, cy, col_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + 2;

    let chk_tb_clock = create_checkbox(
        hwnd,
        ID_SET_TB_CLOCK,
        "Show System &Clock",
        te.show_clock,
        (pad, cy, col_w, row_h),
        &theme,
        font,
    )?;
    let chk_tb_show_desk = create_checkbox(
        hwnd,
        ID_SET_TB_SHOW_DESK,
        "Show 'Show &Desktop' button",
        te.show_desktop_button,
        (col2_x, cy, col_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + scale_dpi(14, dpi);

    create_label(
        hwnd,
        "File Explorer:",
        (pad, cy, full_w, scale_dpi(20, dpi)),
        font,
    );
    cy += scale_dpi(22, dpi);

    let chk_show_hidden = create_checkbox(
        hwnd,
        ID_SET_SHOW_HIDDEN,
        "Show &hidden and system files",
        current.show_hidden,
        (pad, cy, col_w, row_h),
        &theme,
        font,
    )?;
    let chk_show_ext = create_checkbox(
        hwnd,
        ID_SET_SHOW_EXT,
        "Always show file &extensions",
        current.show_extensions,
        (col2_x, cy, col_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + scale_dpi(22, dpi);

    let btn_w = scale_dpi(100, dpi);
    let btn_h = scale_dpi(30, dpi);
    create_btn(
        hwnd,
        ID_SET_SAVE,
        "&Save",
        "Save settings",
        (pad + full_w - btn_w * 2 - 8, cy, btn_w, btn_h),
        true,
        &theme,
        font,
    );
    create_btn(
        hwnd,
        ID_SET_CANCEL,
        "Cancel",
        "Cancel",
        (pad + full_w - btn_w, cy, btn_w, btn_h),
        false,
        &theme,
        font,
    );

    let state = Rc::new(RefCell::new(SettingsDlgState {
        hwnd,
        font,
        start_combo,
        tb_style_combo,
        chk_hide_desktop,
        chk_tb_run,
        chk_tb_pins,
        chk_tb_windows,
        chk_tb_tray,
        chk_tb_vol,
        chk_tb_net,
        chk_tb_bat,
        chk_tb_kb,
        chk_tb_clock,
        chk_tb_show_desk,
        chk_show_hidden,
        chk_show_ext,
        base_cfg: current.clone(),
        result: None,
        done: false,
    }));
    let ptr = Rc::into_raw(Rc::clone(&state));
    // SAFETY: Stores `Rc<RefCell<SettingsDlgState>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(start_combo);
    }

    run_modal_loop(
        owner,
        hwnd,
        || state.borrow().done,
        || {
            settings_commit(&state);
        },
    );

    let out = state.borrow_mut().result.take();
    out
}

fn is_checked(hwnd: HWND) -> bool {
    // SAFETY: Queries checkbox checked state on owned child HWND.
    unsafe { SendMessageW(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)) }.0 != 0
}

fn settings_commit(state: &Rc<RefCell<SettingsDlgState>>) {
    let hwnd = {
        let Ok(mut s) = state.try_borrow_mut() else {
            return;
        };
        let mut updated = s.base_cfg.clone();
        // SAFETY: Queries ComboBox selections.
        let sm_idx = unsafe { SendMessageW(s.start_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)) }.0;
        let tb_idx =
            unsafe { SendMessageW(s.tb_style_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)) }.0;
        updated.start_menu_style = if sm_idx == 1 {
            StartMenuStyle::ClassicWin7
        } else {
            StartMenuStyle::Win11
        };
        updated.taskbar_style = if tb_idx == 1 {
            TaskbarStyle::Uncluttered
        } else {
            TaskbarStyle::Standard
        };
        updated.show_desktop = !is_checked(s.chk_hide_desktop);
        updated.taskbar_elements = TaskbarElements {
            show_run_button: is_checked(s.chk_tb_run),
            show_pinned_apps: is_checked(s.chk_tb_pins),
            show_running_windows: is_checked(s.chk_tb_windows),
            show_system_tray: is_checked(s.chk_tb_tray),
            show_volume: is_checked(s.chk_tb_vol),
            show_network: is_checked(s.chk_tb_net),
            show_battery: is_checked(s.chk_tb_bat),
            show_keyboard: is_checked(s.chk_tb_kb),
            show_clock: is_checked(s.chk_tb_clock),
            show_desktop_button: is_checked(s.chk_tb_show_desk),
        };
        updated.show_hidden = is_checked(s.chk_show_hidden);
        updated.show_extensions = is_checked(s.chk_show_ext);
        s.result = Some(updated);
        s.done = true;
        s.hwnd
    };
    // SAFETY: Closes Settings modal dialog after capturing updated configuration.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn clone_settings_state(hwnd: HWND) -> Option<Rc<RefCell<SettingsDlgState>>> {
    // SAFETY: Reads `Rc<RefCell<SettingsDlgState>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<SettingsDlgState>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state during dispatch.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn settings_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<SettingsDlgState>>` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<SettingsDlgState>) };
            if let Ok(mut s) = rc.try_borrow_mut() {
                s.done = true;
                delete_font(s.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_settings_state(hwnd) {
        match msg {
            WM_SETFOCUS => {
                if let Ok(s) = state_rc.try_borrow() {
                    // SAFETY: Moves focus into first setting control.
                    let _ = unsafe { SetFocus(s.start_combo) };
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_SET_SAVE => settings_commit(&state_rc),
                    ID_SET_CANCEL => {
                        if let Ok(mut s) = state_rc.try_borrow_mut() {
                            s.done = true;
                        }
                        // SAFETY: Destroys modal Settings dialog on Cancel.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut s) = state_rc.try_borrow_mut() {
                    s.done = true;
                }
                // SAFETY: Destroys modal Settings dialog on Close.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn run_modal_loop<F, C>(owner: HWND, dlg: HWND, is_done: F, on_enter: C)
where
    F: Fn() -> bool,
    C: Fn(),
{
    if !owner.0.is_null() {
        // SAFETY: Disables owner window while modal dialog is active.
        let _ = unsafe { EnableWindow(owner, false) };
    }
    let mut msg = MSG::default();
    while !is_done() && unsafe { IsWindow(dlg) }.as_bool() {
        // SAFETY: Standard Win32 modal dialog message pump.
        let got = unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) };
        if got.0 <= 0 {
            break;
        }
        if msg.message == WM_KEYDOWN
            && (msg.hwnd == dlg || unsafe { IsChild(dlg, msg.hwnd) }.as_bool())
        {
            let vk = msg.wParam.0 as u16;
            if vk == VK_ESCAPE.0 {
                // SAFETY: Closes modal dialog on Escape.
                let _ = unsafe { DestroyWindow(dlg) };
                continue;
            }
            if vk == VK_TAB.0 {
                // SAFETY: Moves keyboard focus across all WS_TABSTOP controls.
                let shift = unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 };
                let focused = unsafe { GetFocus() };
                if let Ok(next) = unsafe { GetNextDlgTabItem(dlg, focused, shift) } {
                    if !next.0.is_null() {
                        let _ = unsafe { SetFocus(next) };
                        continue;
                    }
                }
            }
            if vk == VK_RETURN.0 {
                // SAFETY: Activates focused Cancel button or saves settings on Enter.
                let focused = unsafe { GetFocus() };
                let id = unsafe { GetDlgCtrlID(focused) as usize };
                if id == ID_SET_CANCEL {
                    let _ = unsafe { SendMessageW(focused, BM_CLICK, WPARAM(0), LPARAM(0)) };
                } else {
                    on_enter();
                }
                continue;
            }
        }
        // SAFETY: Standard Win32 message dispatch.
        unsafe {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
    if !owner.0.is_null() {
        // SAFETY: Re-enables owner window and restores foreground focus.
        unsafe {
            let _ = EnableWindow(owner, true);
            let _ = SetForegroundWindow(owner);
        }
    }
}

fn center_over_owner(owner: HWND, w: i32, h: i32) -> (i32, i32) {
    let mut rc = RECT::default();
    // SAFETY: Queries owner screen rectangle for centering.
    if !owner.0.is_null() && unsafe { GetWindowRect(owner, &mut rc) }.is_ok() {
        let x = rc.left + ((rc.right - rc.left) - w) / 2;
        let y = rc.top + ((rc.bottom - rc.top) - h) / 2;
        return (x.max(20), y.max(20));
    }
    (180, 140)
}

fn create_label(parent: HWND, text: &str, rect: (i32, i32, i32, i32), font: HFONT) {
    let cls = to_wide("STATIC");
    let w = to_wide(text);
    // SAFETY: Creates STATIC label child control.
    if let Ok(h) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    } {
        // SAFETY: Applies UI font to label.
        unsafe {
            let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
}

fn create_dropdown(
    parent: HWND,
    id: usize,
    acc_name: &str,
    rect: (i32, i32, i32, i32),
    theme: &explorer_win32::theme::ThemeState,
    font: HFONT,
) -> Option<HWND> {
    let cls = to_wide("COMBOBOX");
    let empty = to_wide("");
    // SAFETY: Creates accessible dropdown ComboBox child control.
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(empty.as_ptr()),
            WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | (CBS_DROPDOWNLIST as u32),
            ),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_control_theme(h, theme);
    let _ = set_accessible_name(h, acc_name);
    // SAFETY: Applies UI font.
    unsafe {
        let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
    Some(h)
}

fn add_combo_items(combo: HWND, items: &[&str], selected: usize) {
    for &item in items {
        let w = to_wide(item);
        // SAFETY: Appends dropdown option to owned ComboBox.
        unsafe {
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
        }
    }
    // SAFETY: Sets initial selection index.
    let _ = unsafe { SendMessageW(combo, CB_SETCURSEL, WPARAM(selected), LPARAM(0)) };
}

fn create_checkbox(
    parent: HWND,
    id: usize,
    label: &str,
    checked: bool,
    rect: (i32, i32, i32, i32),
    theme: &explorer_win32::theme::ThemeState,
    font: HFONT,
) -> Option<HWND> {
    let cls = to_wide("BUTTON");
    let w = to_wide(label);
    // SAFETY: Creates accessible child checkbox.
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_AUTOCHECKBOX as u32)),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_control_theme(h, theme);
    let clean_acc = label.replace('&', "");
    let _ = set_accessible_name(h, &clean_acc);
    // SAFETY: Sets UI font and initial check state.
    unsafe {
        let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        let _ = SendMessageW(h, BM_SETCHECK, WPARAM(usize::from(checked)), LPARAM(0));
    }
    Some(h)
}

#[allow(clippy::too_many_arguments)]
fn create_btn(
    parent: HWND,
    id: usize,
    text: &str,
    acc_name: &str,
    rect: (i32, i32, i32, i32),
    default_btn: bool,
    theme: &explorer_win32::theme::ThemeState,
    font: HFONT,
) {
    let cls = to_wide("BUTTON");
    let w = to_wide(text);
    let style = WS_CHILD.0
        | WS_VISIBLE.0
        | WS_TABSTOP.0
        | if default_btn {
            BS_DEFPUSHBUTTON as u32
        } else {
            0
        };
    // SAFETY: Creates accessible pushbutton.
    if let Ok(h) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(style),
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
        apply_control_theme(h, theme);
        let _ = set_accessible_name(h, acc_name);
        // SAFETY: Applies UI font.
        unsafe {
            let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
}
