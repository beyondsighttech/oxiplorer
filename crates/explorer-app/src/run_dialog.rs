//! Accessible `Win+R` Run dialog with MRU ComboBox, Browse (`GetOpenFileNameW`), and Run as Admin.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use explorer_core::AppConfig;
use explorer_win32::shell_ops::shell_execute;
use explorer_win32::theme::{apply_control_theme, apply_window_theme, detect_theme};
use explorer_win32::uia::set_accessible_name;
use explorer_win32::window::{
    create_ui_font, current_hinstance, delete_font, from_wide, register_window_class, to_wide,
    window_dpi,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, GetWindowTextW, IsChild,
    SendMessageW, SetWindowLongPtrW, SetWindowTextW, ShowWindow, BM_GETCHECK, BS_AUTOCHECKBOX,
    BS_DEFPUSHBUTTON, CBS_AUTOHSCROLL, CBS_DROPDOWN, CB_ADDSTRING, GWLP_USERDATA, HMENU, MSG,
    SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_NCDESTROY,
    WM_SETFONT, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

const RUN_DIALOG_CLASS: &str = "RexplorerRunDialog";
const ID_COMBO_CMD: usize = 4001;
const ID_CHECK_ADMIN: usize = 4002;
const ID_BTN_OK: usize = 4003;
const ID_BTN_CANCEL: usize = 4004;
const ID_BTN_BROWSE: usize = 4005;

thread_local! {
    static ACTIVE_RUN_HWND: RefCell<Option<HWND>> = const { RefCell::new(None) };
}

/// Native accessible Run dialog (`Win+R`).
pub struct RunDialog {
    hwnd: HWND,
    font: HFONT,
    combo: HWND,
    admin_check: HWND,
    config: Rc<RefCell<AppConfig>>,
}

impl RunDialog {
    /// Displays or focuses the Run dialog.
    pub fn show(owner: HWND, config: Rc<RefCell<AppConfig>>) {
        if let Some(existing) = ACTIVE_RUN_HWND.with(|c| *c.borrow()) {
            // SAFETY: Focuses already-open Run dialog.
            unsafe {
                let _ = ShowWindow(existing, SW_SHOWNORMAL);
                let _ = SetFocus(existing);
            }
            return;
        }
        if register_window_class(RUN_DIALOG_CLASS, Some(run_dialog_proc)).is_err() {
            return;
        }

        let cls = to_wide(RUN_DIALOG_CLASS);
        let title = to_wide("Run");
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0);
        // SAFETY: Creates accessible Run popup dialog.
        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOPMOST.0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(title.as_ptr()),
                style,
                40,
                520,
                440,
                185,
                owner,
                HMENU::default(),
                current_hinstance(),
                None,
            )
        }) else {
            return;
        };

        let theme = detect_theme();
        apply_window_theme(hwnd, &theme, false);
        let font = create_ui_font(window_dpi(hwnd), 9, false);

        let static_cls = to_wide("STATIC");
        let prompt = to_wide("Type the name of a program, folder, document, or URL:");
        // SAFETY: Creates static instruction label.
        let _ = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(static_cls.as_ptr()),
                PCWSTR(prompt.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
                14,
                12,
                400,
                20,
                hwnd,
                HMENU::default(),
                current_hinstance(),
                None,
            )
            .map(|h| SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1)))
        };

        let combo_cls = to_wide("COMBOBOX");
        let empty = to_wide("");
        // SAFETY: Creates accessible MRU editable ComboBox.
        let Ok(combo) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(combo_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_TABSTOP.0
                        | (CBS_DROPDOWN as u32)
                        | (CBS_AUTOHSCROLL as u32),
                ),
                14,
                38,
                396,
                160,
                hwnd,
                HMENU(ID_COMBO_CMD as *mut _),
                current_hinstance(),
                None,
            )
        }) else {
            delete_font(font);
            return;
        };
        let _ = set_accessible_name(combo, "Open");
        apply_control_theme(combo, &theme);

        for item in &config.borrow().run_mru {
            let w = to_wide(item);
            // SAFETY: Adds MRU string to owned ComboBox.
            unsafe {
                let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
            }
        }

        let btn_cls = to_wide("BUTTON");
        let admin_lbl = to_wide("Run as administrator");
        // SAFETY: Creates accessible checkbox.
        let Ok(admin_check) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(admin_lbl.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_AUTOCHECKBOX as u32)),
                14,
                74,
                220,
                22,
                hwnd,
                HMENU(ID_CHECK_ADMIN as *mut _),
                current_hinstance(),
                None,
            )
        }) else {
            delete_font(font);
            return;
        };
        apply_control_theme(admin_check, &theme);

        for (id, label, x, is_def) in [
            (ID_BTN_OK, "OK", 156, true),
            (ID_BTN_CANCEL, "Cancel", 244, false),
            (ID_BTN_BROWSE, "Browse...", 332, false),
        ] {
            let w = to_wide(label);
            let st = WS_CHILD.0
                | WS_VISIBLE.0
                | WS_TABSTOP.0
                | if is_def { BS_DEFPUSHBUTTON as u32 } else { 0 };
            // SAFETY: Creates accessible dialog button.
            if let Ok(b) = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(btn_cls.as_ptr()),
                    PCWSTR(w.as_ptr()),
                    WINDOW_STYLE(st),
                    x,
                    108,
                    80,
                    28,
                    hwnd,
                    HMENU(id as *mut _),
                    current_hinstance(),
                    None,
                )
            } {
                apply_control_theme(b, &theme);
                // SAFETY: Applies UI font to button.
                unsafe {
                    let _ = SendMessageW(b, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
                }
            }
        }

        // SAFETY: Applies font and focuses ComboBox immediately.
        unsafe {
            let _ = SendMessageW(combo, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SendMessageW(admin_check, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SetFocus(combo);
        }

        let state = Box::new(Self {
            hwnd,
            font,
            combo,
            admin_check,
            config,
        });
        // SAFETY: Stores owned `RunDialog` pointer in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        }
        ACTIVE_RUN_HWND.with(|c| *c.borrow_mut() = Some(hwnd));
    }

    fn execute_command(&self) {
        let mut buf = [0u16; 1024];
        // SAFETY: Reads command text from owned ComboBox.
        let len = unsafe { GetWindowTextW(self.combo, &mut buf) } as usize;
        let cmd = from_wide(&buf[..len.min(buf.len())]).trim().to_string();
        if cmd.is_empty() {
            return;
        }
        // SAFETY: Queries checkbox state.
        let run_admin =
            unsafe { SendMessageW(self.admin_check, BM_GETCHECK, WPARAM(0), LPARAM(0)) }.0 != 0;

        {
            let mut cfg = self.config.borrow_mut();
            cfg.push_run_mru(cmd.clone());
            let _ = cfg.save(&AppConfig::default_config_path());
        }

        let (program, args) = split_command_and_args(&cmd);
        let verb = run_admin.then_some("runas");
        let _ = shell_execute(self.hwnd, Path::new(&program), verb, args.as_deref());
        // SAFETY: Closes dialog after launching command.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    fn browse_for_program(&self) {
        let mut file_buf = [0u16; 512];
        let filter =
            to_wide("Programs (*.exe;*.bat;*.cmd)\0*.exe;*.bat;*.cmd\0All Files (*.*)\0*.*\0\0");
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            lpstrFile: PWSTR(file_buf.as_mut_ptr()),
            nMaxFile: file_buf.len() as u32,
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
            ..OPENFILENAMEW::default()
        };
        // SAFETY: Standard Win32 `GetOpenFileNameW` modal file picker.
        if unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
            let chosen = from_wide(&file_buf);
            if !chosen.is_empty() {
                let wide = to_wide(&chosen);
                // SAFETY: Updates ComboBox text with picked executable path.
                let _ = unsafe { SetWindowTextW(self.combo, PCWSTR(wide.as_ptr())) };
            }
        }
    }
}

/// Intercepts `Enter`/`Escape` inside the Run dialog during the shell message loop.
pub fn handle_run_dialog_key(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    let Some(dlg_hwnd) = ACTIVE_RUN_HWND.with(|c| *c.borrow()) else {
        return false;
    };
    let belongs = msg.hwnd == dlg_hwnd || unsafe { IsChild(dlg_hwnd, msg.hwnd) }.as_bool();
    if !belongs {
        return false;
    }
    let vk = msg.wParam.0 as u16;
    if vk == VK_ESCAPE.0 {
        // SAFETY: Closes Run dialog on Escape.
        let _ = unsafe { DestroyWindow(dlg_hwnd) };
        return true;
    }
    if vk == VK_RETURN.0 {
        // SAFETY: Retrieves live `RunDialog` pointer stored on `dlg_hwnd`.
        let raw = unsafe { GetWindowLongPtrW(dlg_hwnd, GWLP_USERDATA) };
        if raw != 0 {
            let dlg = unsafe { &*(raw as *const RunDialog) };
            dlg.execute_command();
            return true;
        }
    }
    false
}

fn split_command_and_args(input: &str) -> (String, Option<String>) {
    let s = input.trim();
    if let Some(after_q) = s.strip_prefix('"') {
        if let Some(end_q) = after_q.find('"') {
            let prog = after_q[..end_q].to_string();
            let rest = after_q[end_q + 1..].trim();
            return (prog, (!rest.is_empty()).then(|| rest.to_string()));
        }
    }
    match s.find(char::is_whitespace) {
        Some(idx) => {
            let prog = s[..idx].to_string();
            let rest = s[idx..].trim();
            (prog, (!rest.is_empty()).then(|| rest.to_string()))
        }
        None => (s.to_string(), None),
    }
}

unsafe extern "system" fn run_dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Retrieves owned `RunDialog` pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw != 0 {
        // SAFETY: Live until `WM_NCDESTROY`.
        let dlg = unsafe { &*(raw as *const RunDialog) };
        match msg {
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_BTN_OK => dlg.execute_command(),
                    ID_BTN_CANCEL => {
                        // SAFETY: Destroys Run dialog.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_BTN_BROWSE => dlg.browse_for_program(),
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                // SAFETY: Destroys Run dialog.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                ACTIVE_RUN_HWND.with(|c| *c.borrow_mut() = None);
                delete_font(dlg.font);
                // SAFETY: Reclaims owned `RunDialog` allocation exactly once.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(raw as *mut RunDialog));
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
