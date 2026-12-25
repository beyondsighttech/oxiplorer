//! Standalone Start Menu companion (`--start-menu`) that runs quietly alongside stock Windows
//! `explorer.exe`. Leaves the Windows Taskbar, Desktop, `Alt+Tab`, `Win+B` Notification Area,
//! hidden tray icons chevron, Quick Settings, and Notifications 100% native.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread;

use anyhow::Result;
use crossbeam_channel::unbounded;
use explorer_core::{AppConfig, AppEntry, AppIndex, Location};
use explorer_win32::theme::detect_theme;
use explorer_win32::uwp::{enumerate_start_menu_shortcuts, enumerate_uwp_apps};
use explorer_win32::win_key_hook::WinKeyHook;
use explorer_win32::window::{current_hinstance, register_window_class, to_wide, ComStaGuard};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW,
    GetWindowLongPtrW, PostMessageW, PostQuitMessage, PostThreadMessageW, SetWindowLongPtrW,
    TranslateMessage, GWLP_USERDATA, HMENU, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
    WM_HOTKEY, WM_NCDESTROY, WS_POPUP,
};

use crate::explorer_window::{
    confirm_closing_all, handle_explorer_message_shortcut, set_quit_on_last_close, ExplorerWindow,
};
use crate::run_dialog::{handle_run_dialog_key, RunDialog};
use crate::start_menu::{handle_start_menu_key, StartMenuWindow};

pub const START_HOST_CLASS: &str = "OxiPlorerStartHost";
pub const WM_APP_TOGGLE_START: u32 = WM_APP + 160;
const WM_APP_INDEX_READY: u32 = WM_APP + 161;

const HK_TOGGLE_START: i32 = 201;
const HK_EXIT_COMPANION: i32 = 202;

struct HostState {
    config: Rc<RefCell<AppConfig>>,
    win_key_hook: Option<WinKeyHook>,
    on_toggle_start: Rc<dyn Fn()>,
}

/// Runs OxiPlorer's accessible Start Menu companion without replacing Windows Taskbar/Desktop.
pub struct StartCompanion;

impl StartCompanion {
    /// Returns the running `OxiPlorerStartHost` window handle, if active.
    #[must_use]
    pub fn host_window() -> Option<HWND> {
        // SAFETY: Read-only lookup matching only OxiPlorer's companion host class.
        unsafe { FindWindowW(w!("OxiPlorerStartHost"), PCWSTR::null()) }.ok()
    }

    /// Returns the Tools-menu label matching the current companion state.
    #[must_use]
    pub fn action_label() -> &'static str {
        if Self::host_window().is_some() {
            "Stop OxiPlorer Start &menu"
        } else {
            "Start OxiPlorer Start &menu"
        }
    }

    /// Starts the Start Menu companion if stopped, or stops it cleanly if running.
    pub fn toggle_running() -> Result<&'static str> {
        if let Some(hwnd) = Self::host_window() {
            // SAFETY: Requests clean exit of the companion only.
            unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }?;
            Ok("Stopping OxiPlorer Start Menu companion")
        } else {
            std::process::Command::new(std::env::current_exe()?)
                .arg("--start-menu")
                .spawn()?;
            Ok("Starting OxiPlorer Start Menu. Press Win or Alt+Shift+S to open, Alt+Shift+Q to exit.")
        }
    }

    /// Stops any running companion instance (used by `--stop-start-menu` and uninstall).
    pub fn stop_running() -> Result<bool> {
        if let Some(hwnd) = Self::host_window() {
            // SAFETY: Posts `WM_CLOSE` to our hidden companion host window.
            unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Runs the single-instance Start Menu companion message loop.
    pub fn run() -> Result<()> {
        if let Some(existing) = Self::host_window() {
            // Second launch toggles the already-running Start Menu instead of duplicating hooks.
            // SAFETY: Posts toggle notification to existing `OxiPlorerStartHost`.
            let _ = unsafe { PostMessageW(existing, WM_APP_TOGGLE_START, WPARAM(0), LPARAM(0)) };
            return Ok(());
        }

        register_window_class(START_HOST_CLASS, Some(host_wnd_proc))?;
        let cls = to_wide(START_HOST_CLASS);
        let title = to_wide("OxiPlorer Start Menu Host");
        // SAFETY: Creates hidden top-level owner window for global hotkeys and Win-key hook.
        let host_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(WS_POPUP.0),
                0,
                0,
                0,
                0,
                HWND::default(),
                HMENU::default(),
                current_hinstance(),
                None,
            )
        }?;

        let config = Rc::new(RefCell::new(AppConfig::load(
            &AppConfig::default_config_path(),
        )));
        let app_index = Rc::new(RefCell::new(AppIndex::new(Vec::new())));
        set_quit_on_last_close(false);

        let open_explorer_fn: Rc<dyn Fn(Location)> = {
            let cfg = Rc::clone(&config);
            Rc::new(move |loc| {
                let _ = ExplorerWindow::create(loc, None, false, Rc::clone(&cfg));
            })
        };
        let run_cb: Rc<dyn Fn(HWND)> = {
            let cfg = Rc::clone(&config);
            let open_exp = Rc::clone(&open_explorer_fn);
            Rc::new(move |owner| RunDialog::show(owner, Rc::clone(&cfg), Rc::clone(&open_exp)))
        };
        let toggle_start_cb: Rc<dyn Fn()> = {
            let cfg = Rc::clone(&config);
            let idx = Rc::clone(&app_index);
            let open_exp = Rc::clone(&open_explorer_fn);
            let open_run = Rc::clone(&run_cb);
            Rc::new(move || {
                let theme = detect_theme();
                StartMenuWindow::toggle(
                    host_hwnd,
                    &theme,
                    Rc::clone(&cfg),
                    Rc::clone(&idx),
                    Rc::clone(&open_exp),
                    Rc::clone(&open_run),
                );
            })
        };

        let win_key_hook = if config.borrow().intercept_win_key {
            WinKeyHook::install(host_hwnd, WM_APP_TOGGLE_START).ok()
        } else {
            None
        };

        let state = Rc::new(RefCell::new(HostState {
            config: Rc::clone(&config),
            win_key_hook,
            on_toggle_start: Rc::clone(&toggle_start_cb),
        }));
        // SAFETY: Stores owned `Rc<RefCell<HostState>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(host_hwnd, GWLP_USERDATA, Rc::into_raw(state) as isize);
        }

        register_companion_hotkeys(host_hwnd);

        // SAFETY: STA message queue lives for the duration of `StartCompanion::run`.
        let ui_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let (idx_tx, idx_rx) = unbounded::<Vec<AppEntry>>();
        let _ = thread::Builder::new()
            .name("oxiplorer-app-index".to_string())
            .spawn(move || {
                let _com = ComStaGuard::init();
                let mut entries = enumerate_start_menu_shortcuts();
                entries.extend(enumerate_uwp_apps());
                if idx_tx.send(entries).is_ok() {
                    // SAFETY: Wakes UI loop immediately when indexing completes.
                    let _ = unsafe {
                        PostThreadMessageW(ui_thread, WM_APP_INDEX_READY, WPARAM(0), LPARAM(0))
                    };
                }
            });

        let mut msg = MSG::default();
        // SAFETY: Standard Win32 STA message pump.
        while unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) }.as_bool() {
            if !idx_rx.is_empty() {
                while let Ok(entries) = idx_rx.try_recv() {
                    *app_index.borrow_mut() = AppIndex::new(entries);
                    StartMenuWindow::refresh_if_open();
                }
            }
            if msg.message == WM_APP_INDEX_READY {
                continue;
            }
            if msg.message == WM_HOTKEY {
                match msg.wParam.0 as i32 {
                    HK_TOGGLE_START => toggle_start_cb(),
                    HK_EXIT_COMPANION => {
                        let _ = unsafe { PostMessageW(host_hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
                    }
                    _ => {}
                }
                continue;
            }
            if handle_start_menu_key(&msg)
                || handle_run_dialog_key(&msg)
                || handle_explorer_message_shortcut(&msg)
            {
                continue;
            }
            // SAFETY: Standard Win32 message dispatch.
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }

        unregister_companion_hotkeys(host_hwnd);
        Ok(())
    }
}

fn clone_host_state(hwnd: HWND) -> Option<Rc<RefCell<HostState>>> {
    // SAFETY: Reads `Rc<RefCell<HostState>>` from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<HostState>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state during dispatch.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<HostState>>` (unhooking `WinKeyHook` on Drop) and quits.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<HostState>) };
            drop(rc);
        }
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_host_state(hwnd) {
        if msg == WM_APP_TOGGLE_START {
            let cb = state_rc
                .try_borrow()
                .ok()
                .map(|s| Rc::clone(&s.on_toggle_start));
            if let Some(f) = cb {
                f();
            }
            return LRESULT(0);
        }
        if crate::preferences::changed(msg) {
            if let Ok(mut s) = state_rc.try_borrow_mut() {
                if let Ok(updated) = AppConfig::try_load(&AppConfig::default_config_path()) {
                    let want_hook = updated.intercept_win_key;
                    *s.config.borrow_mut() = updated;
                    if want_hook && s.win_key_hook.is_none() {
                        s.win_key_hook = WinKeyHook::install(hwnd, WM_APP_TOGGLE_START).ok();
                    } else if !want_hook {
                        s.win_key_hook = None;
                    }
                }
            }
            return LRESULT(0);
        }
        if msg == WM_CLOSE {
            if !confirm_closing_all(hwnd) {
                return LRESULT(0);
            }
            // SAFETY: Destroys hidden host window, exiting cleanly.
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
    }

    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn register_companion_hotkeys(hwnd: HWND) {
    let alt_shift = HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0);
    let ctrl_alt = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);
    // SAFETY: Registers non-conflicting global hotkeys on hidden `OxiPlorerStartHost`.
    if unsafe { RegisterHotKey(hwnd, HK_TOGGLE_START, alt_shift, u32::from(b'S')) }.is_err() {
        let _ = unsafe { RegisterHotKey(hwnd, HK_TOGGLE_START, ctrl_alt, u32::from(b'S')) };
    }
    if unsafe { RegisterHotKey(hwnd, HK_EXIT_COMPANION, alt_shift, u32::from(b'Q')) }.is_err() {
        let _ = unsafe { RegisterHotKey(hwnd, HK_EXIT_COMPANION, ctrl_alt, u32::from(b'Q')) };
    }
}

fn unregister_companion_hotkeys(hwnd: HWND) {
    for id in [HK_TOGGLE_START, HK_EXIT_COMPANION] {
        // SAFETY: Unregisters hotkey IDs registered above.
        let _ = unsafe { UnregisterHotKey(hwnd, id) };
    }
}
