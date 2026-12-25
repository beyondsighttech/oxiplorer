//! Accessible `Win+R` Run dialog with MRU ComboBox, Browse (`GetOpenFileNameW`), and Run as Admin.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use crate::explorer_window::expand_env_vars;
use explorer_core::cli::normalize_drive_input;
use explorer_core::{AppConfig, Location};
use explorer_win32::shell_ops::shell_execute;
use explorer_win32::theme::{apply_control_theme, apply_window_theme, detect_theme};
use explorer_win32::uia::{set_accessible_name, UiaAnnouncer};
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
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, GetDlgCtrlID, GetNextDlgTabItem,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsChild, IsWindowVisible,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow, BM_CLICK,
    BM_GETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CBS_AUTOHSCROLL, CBS_DROPDOWN, CB_ADDSTRING,
    CB_GETDROPPEDSTATE, GWLP_USERDATA, HMENU, MSG, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_NCDESTROY, WM_SETFOCUS, WM_SETFONT, WS_CAPTION, WS_CHILD,
    WS_EX_CONTROLPARENT, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

const RUN_DIALOG_CLASS: &str = "OxiPlorerRunDialog";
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
    previous_focus: HWND,
    open_explorer: Rc<dyn Fn(Location)>,
    config: Rc<RefCell<AppConfig>>,
}

impl RunDialog {
    /// Displays or focuses the Run dialog.
    pub fn show(owner: HWND, config: Rc<RefCell<AppConfig>>, open_explorer: Rc<dyn Fn(Location)>) {
        // SAFETY: Remember the invoking control to restore on Cancel.
        let previous_focus = unsafe { GetFocus() };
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
                WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_CONTROLPARENT.0),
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
        let _ = set_accessible_name(combo, "Open command");
        let edit_cls = to_wide("Edit");
        // SAFETY: Queries internal child EDIT control of the dropdown ComboBox to set its UIA Name.
        if let Ok(combo_edit) = unsafe {
            FindWindowExW(
                combo,
                HWND::default(),
                PCWSTR(edit_cls.as_ptr()),
                PCWSTR::null(),
            )
        } {
            if !combo_edit.0.is_null() {
                let _ = set_accessible_name(combo_edit, "Open command");
            }
        }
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

        // SAFETY: Brings Run dialog to foreground, applies font, and focuses ComboBox immediately.
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SendMessageW(combo, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SendMessageW(admin_check, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let _ = SetFocus(combo);
        }

        let state = Rc::new(RefCell::new(Self {
            hwnd,
            font,
            combo,
            admin_check,
            previous_focus,
            open_explorer,
            config,
        }));
        // SAFETY: Stores owned `Rc<RefCell<RunDialog>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(state) as isize);
        }
        ACTIVE_RUN_HWND.with(|c| *c.borrow_mut() = Some(hwnd));
    }

    fn take_command_to_execute(&self) -> Option<(HWND, String, Option<String>, bool)> {
        // SAFETY: Query the entire command including long quoted paths.
        let mut buf = vec![0u16; unsafe { GetWindowTextLengthW(self.combo) }.max(0) as usize + 1];
        // SAFETY: Reads command text from owned ComboBox.
        let len = unsafe { GetWindowTextW(self.combo, &mut buf) } as usize;
        let cmd = from_wide(&buf[..len.min(buf.len())]).trim().to_string();
        if cmd.is_empty() {
            return None;
        }
        // SAFETY: Queries checkbox state.
        let run_admin =
            unsafe { SendMessageW(self.admin_check, BM_GETCHECK, WPARAM(0), LPARAM(0)) }.0 != 0;

        let (program, args) = split_command_and_args(&cmd);
        let program = normalize_drive_input(&expand_env_vars(&program));
        let args = args.map(|arguments| expand_env_vars(&arguments));
        Some((self.hwnd, program, args, run_admin))
    }
}

fn cancel_run(state: &Rc<RefCell<RunDialog>>) {
    let (hwnd, focus) = {
        let d = state.borrow();
        (d.hwnd, d.previous_focus)
    };
    // SAFETY: No live borrow during teardown. The invoking control may have disappeared.
    unsafe {
        let _ = DestroyWindow(hwnd);
        if IsWindowVisible(focus).as_bool() {
            let _ = SetFocus(focus);
        }
    }
}

fn execute_run_command(state: &Rc<RefCell<RunDialog>>) {
    let Some((hwnd, program, args, run_admin)) = state.borrow().take_command_to_execute() else {
        UiaAnnouncer::announce(state.borrow().hwnd, "Enter a command or folder path first.");
        return;
    };
    let path = Path::new(&program);
    let (config, open_explorer) = {
        let d = state.borrow();
        (Rc::clone(&d.config), Rc::clone(&d.open_explorer))
    };
    let folder = !run_admin && args.is_none() && path.is_dir();
    if !folder {
        if let Err(err) = shell_execute(hwnd, path, run_admin.then_some("runas"), args.as_deref()) {
            UiaAnnouncer::announce(hwnd, &format!("Could not open the command. {err}"));
            return;
        }
    }
    {
        let mut updated = config.borrow().clone();
        let cmd = match args {
            Some(arguments) if program.contains(' ') => format!("\"{program}\" {arguments}"),
            Some(arguments) => format!("{program} {arguments}"),
            None => program.clone(),
        };
        updated.push_run_mru(cmd);
        if crate::preferences::save(hwnd, &updated) {
            *config.borrow_mut() = updated;
        }
    }
    // SAFETY: Tear down the popup before opening and focusing an Explorer window.
    let _ = unsafe { DestroyWindow(hwnd) };
    if folder {
        open_explorer(Location::Path(path.to_path_buf()));
    }
}

fn browse_for_program_modal(state: &Rc<RefCell<RunDialog>>) {
    let Ok((hwnd, combo)) = state.try_borrow().map(|d| (d.hwnd, d.combo)) else {
        return;
    };
    let mut file_buf = [0u16; 512];
    let filter =
        to_wide("Programs (*.exe;*.bat;*.cmd)\0*.exe;*.bat;*.cmd\0All Files (*.*)\0*.*\0\0");
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..OPENFILENAMEW::default()
    };
    // SAFETY: Standard Win32 `GetOpenFileNameW` modal file picker; no `RefCell` borrow held.
    if unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        let chosen = from_wide(&file_buf);
        if !chosen.is_empty() {
            let wide = to_wide(&chosen);
            // SAFETY: Updates ComboBox text with picked executable path.
            let _ = unsafe { SetWindowTextW(combo, PCWSTR(wide.as_ptr())) };
        }
    }
}

fn clone_run_state(hwnd: HWND) -> Option<Rc<RefCell<RunDialog>>> {
    // SAFETY: Reads `Rc<RefCell<RunDialog>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<RunDialog>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state while this frame runs.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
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
    // SAFETY: Checks whether the focused message target is a child of our live Run dialog.
    let belongs = msg.hwnd == dlg_hwnd || unsafe { IsChild(dlg_hwnd, msg.hwnd) }.as_bool();
    if !belongs {
        return false;
    }
    let vk = msg.wParam.0 as u16;
    let Some(state_rc) = clone_run_state(dlg_hwnd) else {
        return false;
    };
    let combo = state_rc.borrow().combo;
    // SAFETY: Let the native dropdown commit or dismiss its selection without submitting Run.
    if (vk == VK_ESCAPE.0 || vk == VK_RETURN.0)
        && unsafe { SendMessageW(combo, CB_GETDROPPEDSTATE, WPARAM(0), LPARAM(0)) }.0 != 0
    {
        return false;
    }
    if vk == VK_TAB.0 {
        // SAFETY: Queries shift state and current focus for dialog-style Tab traversal.
        let shift = unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 };
        let focused = unsafe { GetFocus() };
        if let Ok(next) = unsafe { GetNextDlgTabItem(dlg_hwnd, focused, shift) } {
            if !next.0.is_null() {
                // SAFETY: Moves keyboard focus to next Run dialog control.
                let _ = unsafe { SetFocus(next) };
                return true;
            }
        }
    }
    if vk == VK_ESCAPE.0 {
        cancel_run(&state_rc);
        return true;
    }
    if vk == VK_RETURN.0 {
        // SAFETY: Trigger the actual focused native button, including Cancel and Browse.
        let focused = unsafe { GetFocus() };
        match unsafe { GetDlgCtrlID(focused) } as usize {
            ID_BTN_CANCEL | ID_BTN_BROWSE | ID_BTN_OK => {
                let _ = unsafe { SendMessageW(focused, BM_CLICK, WPARAM(0), LPARAM(0)) };
            }
            _ => execute_run_command(&state_rc),
        }
        return true;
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
    if s.contains(char::is_whitespace) && Path::new(s).exists() {
        return (s.to_owned(), None);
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
    if msg == WM_NCDESTROY {
        ACTIVE_RUN_HWND.with(|c| *c.borrow_mut() = None);
        // SAFETY: Reclaims owned `Rc<RefCell<RunDialog>>` from `GWLP_USERDATA` exactly once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            // SAFETY: Matches `Rc::into_raw` stored in `RunDialog::show`.
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<RunDialog>) };
            if let Ok(dlg) = rc.try_borrow() {
                delete_font(dlg.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_run_state(hwnd) {
        match msg {
            WM_SETFOCUS => {
                if let Ok(dlg) = state_rc.try_borrow() {
                    // SAFETY: Moves Run dialog focus into the command ComboBox.
                    let _ = unsafe { SetFocus(dlg.combo) };
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_BTN_OK => execute_run_command(&state_rc),
                    ID_BTN_CANCEL => cancel_run(&state_rc),
                    ID_BTN_BROWSE => browse_for_program_modal(&state_rc),
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                cancel_run(&state_rc);
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
