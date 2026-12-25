//! Native, keyboard-first search over the commands enabled in the current menu.
use std::cell::Cell;

use super::*;
use windows::core::w;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgCtrlID, GetDlgItem, EN_CHANGE, LBN_DBLCLK, LBS_NOTIFY, LB_ADDSTRING, LB_GETCURSEL,
    LB_GETITEMDATA, LB_RESETCONTENT, LB_SETCURSEL, LB_SETITEMDATA, WM_SETREDRAW,
};

const CLASS: &str = "OxiPlorerCommandSearch";
const QUERY: usize = 7401;
const RESULTS: usize = 7402;

struct Search {
    hwnd: HWND,
    query: HWND,
    results: HWND,
    commands: Vec<(usize, String)>,
    chosen: Cell<Option<usize>>,
}

impl Search {
    fn filter(&self) {
        let query = read_edit_text(self.query).to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let mut count = 0;
        // SAFETY: Each list row stores a scalar menu ID. No pointers outlive SendMessageW.
        unsafe {
            SendMessageW(self.results, WM_SETREDRAW, WPARAM(0), LPARAM(0));
            SendMessageW(self.results, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            for (id, label) in &self.commands {
                let lower = label.to_lowercase();
                if !terms.iter().all(|term| lower.contains(term)) {
                    continue;
                }
                let text = to_wide(label);
                let row = SendMessageW(
                    self.results,
                    LB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(text.as_ptr() as isize),
                )
                .0;
                if row >= 0 {
                    SendMessageW(
                        self.results,
                        LB_SETITEMDATA,
                        WPARAM(row as usize),
                        LPARAM(*id as isize),
                    );
                    count += 1;
                }
            }
            if count > 0 {
                SendMessageW(self.results, LB_SETCURSEL, WPARAM(0), LPARAM(0));
            }
            SendMessageW(self.results, WM_SETREDRAW, WPARAM(1), LPARAM(0));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.results, None, true);
        }
        if !terms.is_empty() {
            UiaAnnouncer::announce(self.hwnd, &format!("{count} matching commands"));
        }
    }

    fn choose(&self) {
        // SAFETY: Selection and row data belong to this dialog's ListBox.
        unsafe {
            let row = SendMessageW(self.results, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
            if row < 0 {
                UiaAnnouncer::announce(self.hwnd, "No matching commands");
                return;
            }
            let id = SendMessageW(
                self.results,
                LB_GETITEMDATA,
                WPARAM(row as usize),
                LPARAM(0),
            )
            .0;
            if id > 0 {
                self.chosen.set(Some(id as usize));
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

pub(super) fn move_to_results(dlg: HWND, msg: &MSG) -> bool {
    // SAFETY: These control IDs are unique to the command dialog.
    unsafe {
        let key = msg.wParam.0 as u16;
        if key == VK_DOWN.0 && GetDlgCtrlID(msg.hwnd) == QUERY as i32 {
            if let Ok(list) = GetDlgItem(dlg, RESULTS as i32) {
                let _ = SetFocus(list);
                return true;
            }
        } else if key == VK_UP.0
            && GetDlgCtrlID(msg.hwnd) == RESULTS as i32
            && SendMessageW(msg.hwnd, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 <= 0
        {
            if let Ok(query) = GetDlgItem(dlg, QUERY as i32) {
                let _ = SetFocus(query);
                return true;
            }
        }
    }
    false
}

unsafe extern "system" fn search_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: show_command_search holds the boxed state until the modal window is destroyed.
    unsafe {
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        } else if msg == WM_SETFOCUS {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Search;
            if let Some(s) = state.as_ref() {
                let _ = SetFocus(s.query);
                return LRESULT(0);
            }
        } else if msg == WM_COMMAND {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Search;
            if let Some(s) = state.as_ref() {
                let id = wp.0 & 0xffff;
                let code = (wp.0 >> 16) as u32;
                match id {
                    QUERY if code == EN_CHANGE => s.filter(),
                    RESULTS if code == LBN_DBLCLK => s.choose(),
                    ID_DLG_OK => s.choose(),
                    ID_DLG_CANCEL => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub fn show_command_search(owner: HWND, commands: Vec<(usize, String)>) -> Option<usize> {
    register_window_class(CLASS, Some(search_proc)).ok()?;
    let theme = detect_theme();
    let dpi = window_dpi(owner);
    let px = |n| scale_dpi(n, dpi);
    let (x, y) = center_over_owner(owner, px(540), px(405));
    // SAFETY: Create the popup hidden so focus moves only once, after the controls are ready.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_CONTROLPARENT,
            w!("OxiPlorerCommandSearch"),
            w!("Find a command - OxiPlorer"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            px(540),
            px(405),
            owner,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_window_theme(hwnd, &theme, false);
    let font = create_ui_font(dpi, 9, false);
    let result = (|| {
        create_label(
            hwnd,
            "Type a command or shortcut. Down to browse, Enter to run.",
            (px(14), px(12), px(500), px(22)),
            font,
        );
        let query = create_edit(
            hwnd,
            QUERY,
            "",
            "Find a command",
            (px(14), px(38), px(500), px(26)),
            &theme,
            font,
        )?;
        // SAFETY: Native notified single-select ListBox with full keyboard support.
        let results = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("LISTBOX"),
                w!("Matching commands"),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | WS_BORDER
                    | WS_VSCROLL
                    | WINDOW_STYLE(LBS_NOTIFY as u32),
                px(14),
                px(74),
                px(500),
                px(232),
                hwnd,
                HMENU(RESULTS as *mut _),
                current_hinstance(),
                None,
            )
        }
        .ok()?;
        apply_control_theme(results, &theme);
        let _ = set_accessible_name(results, "Matching commands");
        create_btn(
            hwnd,
            ID_DLG_OK,
            "&Run",
            "Run command",
            (px(320), px(316), px(92), px(30)),
            true,
            &theme,
            font,
        );
        create_btn(
            hwnd,
            ID_DLG_CANCEL,
            "Cancel",
            "Cancel",
            (px(422), px(316), px(92), px(30)),
            false,
            &theme,
            font,
        );
        let s = Box::new(Search {
            hwnd,
            query,
            results,
            commands,
            chosen: Cell::new(None),
        });
        // SAFETY: s remains in scope through the entire modal loop.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, std::ptr::from_ref(&*s) as isize);
            SendMessageW(results, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            s.filter();
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(query);
        }
        run_modal_loop(owner, hwnd, || s.chosen.get().is_some(), || s.choose());
        s.chosen.get()
    })();
    // SAFETY: Cover partial construction failures as well as normal dialog shutdown.
    unsafe {
        if IsWindow(hwnd).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    delete_font(font);
    result
}
