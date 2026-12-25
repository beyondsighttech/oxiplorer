//! Full Windows Shell session coordinator (`--shell` and safe side-by-side `--shell --preview`).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use anyhow::Result;
use crossbeam_channel::unbounded;
use explorer_core::{AppConfig, AppEntry, AppIndex, Location};
use explorer_win32::ipc::{pipe_name_for_current_user, start_ipc_server, IpcMessage};
use explorer_win32::logon::{run_logon_startup_once, signal_shell_ready_events};
use explorer_win32::theme::detect_theme;
use explorer_win32::uwp::{
    enumerate_start_menu_shortcuts, enumerate_taskbar_pinned_seed, enumerate_uwp_apps,
};
use explorer_win32::window::ComStaGuard;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW, GetWindowRect, PostMessageW,
    PostThreadMessageW, SetForegroundWindow, TranslateMessage, MSG, WM_APP, WM_CLOSE, WM_HOTKEY,
};

use crate::desktop_window::DesktopWindow;
use crate::explorer_window::{
    active_explorer_hwnd, handle_explorer_message_shortcut, open_tab_in_window,
    set_quit_on_last_close, ExplorerWindow,
};
use crate::quick_link::show_quick_link_menu;
use crate::run_dialog::{handle_run_dialog_key, RunDialog};
use crate::start_menu::{handle_start_menu_key, StartMenuWindow};
use crate::taskbar_window::{handle_taskbar_key, TaskbarCallbacks, TaskbarWindow};

const HK_WIN_E: i32 = 1;
const HK_WIN_R: i32 = 2;
const HK_WIN_D: i32 = 3;
const HK_WIN_M: i32 = 4;
const HK_WIN_T: i32 = 5;
const HK_WIN_B: i32 = 6;
const HK_WIN_X: i32 = 7;
const HK_CTRL_ESC: i32 = 8;

// Non-conflicting preview hotkeys (Alt+Shift+*) so `--shell --preview` can be driven
// without colliding with stock Windows Explorer's `Win+*` hotkeys.
const HK_PREV_START: i32 = 101;
const HK_PREV_TASKBAR: i32 = 102;
const HK_PREV_RUN: i32 = 103;
const HK_PREV_QUICK_LINK: i32 = 104;
const HK_PREV_EXPLORER: i32 = 105;
const HK_PREV_QUIT: i32 = 106;

const WM_APP_SHELL_IPC: u32 = WM_APP + 150;
const WM_APP_INDEX_READY: u32 = WM_APP + 151;

/// Runs the complete `rexplorer` Windows Shell session (Desktop, Taskbar, Tray, Start, Run, Win+X).
pub struct ShellSession;

impl ShellSession {
    pub fn preview_window() -> Option<HWND> {
        // SAFETY: Match only OxiPlorer's preview class. Never target Shell_TrayWnd.
        unsafe { FindWindowW(w!("OxiPlorerPreview_TrayWnd"), PCWSTR::null()) }.ok()
    }

    pub fn preview_action() -> &'static str {
        if Self::preview_window().is_some() {
            "Close taskbar &preview"
        } else {
            "Start taskbar &preview"
        }
    }

    pub fn toggle_preview() -> Result<&'static str> {
        if let Some(hwnd) = Self::preview_window() {
            // SAFETY: Request normal shutdown of the preview only.
            unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }?;
            Ok("Closing OxiPlorer taskbar preview")
        } else {
            std::process::Command::new(std::env::current_exe()?)
                .args(["--shell", "--preview"])
                .spawn()?;
            Ok("Starting OxiPlorer taskbar preview. Press Alt+Shift+Q to exit.")
        }
    }

    /// Starts Desktop, Taskbar, Start Menu index, Run dialog, Win+X, IPC, and hotkeys.
    ///
    /// When `preview == true`, runs non-invasively side-by-side with stock `explorer.exe`
    /// without altering `SPI_SETWORKAREA`, registering `Win+*` hotkeys, or running logon startups.
    pub fn run(preview: bool) -> Result<()> {
        if preview {
            if let Some(existing) = Self::preview_window() {
                // SAFETY: Focus the existing preview rather than stacking another taskbar.
                let _ = unsafe { SetForegroundWindow(existing) };
                let _ = unsafe {
                    PostMessageW(
                        existing,
                        WM_HOTKEY,
                        WPARAM(HK_PREV_TASKBAR as usize),
                        LPARAM(0),
                    )
                };
                return Ok(());
            }
        }
        let config_path = AppConfig::default_config_path();
        let mut loaded = AppConfig::load(&config_path);
        if loaded.taskbar_pins.is_empty() {
            loaded.taskbar_pins = enumerate_taskbar_pinned_seed();
        }
        let config = Rc::new(RefCell::new(loaded));
        let theme = detect_theme();
        set_quit_on_last_close(false);

        let app_index = Rc::new(RefCell::new(AppIndex::new(Vec::new())));

        let open_explorer_fn: Rc<dyn Fn(Location)> = {
            let cfg = Rc::clone(&config);
            Rc::new(move |loc| {
                let _ = ExplorerWindow::create(loc, None, false, Rc::clone(&cfg));
            })
        };

        let desktop_hwnd = DesktopWindow::create(preview, &theme, Rc::clone(&config))?;
        let desktop_vis_cb: Rc<dyn Fn(bool)> =
            Rc::new(move |visible| DesktopWindow::set_visible(desktop_hwnd, visible));

        let run_cb: Rc<dyn Fn(HWND)> = {
            let cfg = Rc::clone(&config);
            let open_exp = Rc::clone(&open_explorer_fn);
            Rc::new(move |owner| RunDialog::show(owner, Rc::clone(&cfg), Rc::clone(&open_exp)))
        };
        let start_cb: Rc<dyn Fn(HWND)> = {
            let cfg = Rc::clone(&config);
            let idx = Rc::clone(&app_index);
            let open_exp = Rc::clone(&open_explorer_fn);
            let open_run = Rc::clone(&run_cb);
            Rc::new(move |tb_hwnd| {
                let t = detect_theme();
                StartMenuWindow::toggle(
                    tb_hwnd,
                    &t,
                    Rc::clone(&cfg),
                    Rc::clone(&idx),
                    Rc::clone(&open_exp),
                    Rc::clone(&open_run),
                );
            })
        };
        let quick_link_cb: Rc<dyn Fn(HWND, bool)> = {
            let open_exp = Rc::clone(&open_explorer_fn);
            let open_run = Rc::clone(&run_cb);
            Rc::new(move |owner, from_keyboard| {
                let anchor = if from_keyboard {
                    let mut rc = RECT::default();
                    // SAFETY: Anchors keyboard Win+X menu above the taskbar left corner.
                    if unsafe { GetWindowRect(owner, &mut rc) }.is_ok() {
                        Some(POINT {
                            x: rc.left + 8,
                            y: (rc.top - 220).max(8),
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                let home = std::env::var_os("USERPROFILE")
                    .map(|p| Location::Path(PathBuf::from(p)))
                    .unwrap_or(Location::ThisPc);
                show_quick_link_menu(owner, anchor, &|| open_exp(home.clone()), &|| {
                    open_run(owner)
                });
            })
        };

        let taskbar_hwnd = TaskbarWindow::create(
            preview,
            &theme,
            Rc::clone(&config),
            TaskbarCallbacks {
                on_toggle_start: Rc::clone(&start_cb),
                on_open_run: Rc::clone(&run_cb),
                on_show_desktop: Rc::new(DesktopWindow::toggle_show_desktop),
                on_quick_link: Rc::clone(&quick_link_cb),
                on_open_explorer: Rc::clone(&open_explorer_fn),
                on_desktop_visibility: Rc::clone(&desktop_vis_cb),
            },
        )?;

        // SAFETY: The shell STA message queue lives for the duration of ShellSession::run.
        let ui_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };

        // Index Win32 + UWP Start Menu apps on a background thread so shell startup is instant.
        let (idx_tx, idx_rx) = unbounded::<Vec<AppEntry>>();
        let _ = thread::Builder::new()
            .name("oxiplorer-app-index".to_string())
            .spawn(move || {
                let _com = ComStaGuard::init();
                let mut entries = enumerate_start_menu_shortcuts();
                entries.extend(enumerate_uwp_apps());
                if idx_tx.send(entries).is_ok() {
                    // SAFETY: Wakes the shell UI thread even if a modal dialog or menu is active.
                    let _ = unsafe {
                        PostThreadMessageW(ui_thread, WM_APP_INDEX_READY, WPARAM(0), LPARAM(0))
                    };
                }
            });

        // Start per-user named-pipe IPC so `oxiplorer <path>` opens inside the shell session.
        let (ipc_tx, ipc_rx) = unbounded::<IpcMessage>();
        let pipe_name = pipe_name_for_current_user(preview);
        let _ipc_server = start_ipc_server(
            pipe_name,
            Arc::new(move |msg| {
                if ipc_tx.send(msg).is_ok() {
                    // SAFETY: Wakes shell UI loop on incoming IPC request.
                    let _ = unsafe {
                        PostThreadMessageW(ui_thread, WM_APP_SHELL_IPC, WPARAM(0), LPARAM(0))
                    };
                }
            }),
        )
        .ok();

        if preview {
            register_preview_hotkeys(taskbar_hwnd);
        } else {
            register_shell_hotkeys(taskbar_hwnd);
            signal_shell_ready_events();
            let _ = thread::Builder::new()
                .name("oxiplorer-logon".to_string())
                .spawn(move || {
                    let _ = run_logon_startup_once();
                });
        }

        let mut msg = MSG::default();
        // SAFETY: Standard Win32 shell message pump.
        while unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) }.as_bool() {
            // Drain pending background completions even if a nested modal dialog consumed the wake message.
            if !idx_rx.is_empty() {
                while let Ok(entries) = idx_rx.try_recv() {
                    *app_index.borrow_mut() = AppIndex::new(entries);
                    StartMenuWindow::refresh_if_open();
                }
            }
            if !ipc_rx.is_empty() {
                while let Ok(IpcMessage::OpenPath {
                    path,
                    select,
                    new_window,
                }) = ipc_rx.try_recv()
                {
                    let loc = path.map_or(Location::ThisPc, Location::Path);
                    let sel = select
                        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
                    if !new_window {
                        if let Some(target) = active_explorer_hwnd() {
                            open_tab_in_window(target, loc, sel);
                            continue;
                        }
                    }
                    let _ = ExplorerWindow::create(loc, sel, false, Rc::clone(&config));
                }
            }
            if msg.message == WM_APP_INDEX_READY || msg.message == WM_APP_SHELL_IPC {
                continue;
            }
            if msg.message == WM_HOTKEY {
                match msg.wParam.0 as i32 {
                    HK_WIN_E | HK_PREV_EXPLORER => open_explorer_fn(Location::ThisPc),
                    HK_WIN_R | HK_PREV_RUN => run_cb(taskbar_hwnd),
                    HK_WIN_D | HK_WIN_M => DesktopWindow::toggle_show_desktop(),
                    HK_WIN_T | HK_PREV_TASKBAR => TaskbarWindow::focus_taskbar_strip(taskbar_hwnd),
                    HK_WIN_B => TaskbarWindow::focus_system_tray(taskbar_hwnd),
                    HK_WIN_X | HK_PREV_QUICK_LINK => quick_link_cb(taskbar_hwnd, true),
                    HK_PREV_START | HK_CTRL_ESC => start_cb(taskbar_hwnd),
                    HK_PREV_QUIT => {
                        // SAFETY: Cleanly exits `--shell --preview` on Alt+Shift+Q.
                        let _ = unsafe { DestroyWindow(taskbar_hwnd) };
                    }
                    _ => {}
                }
                continue;
            }
            if handle_start_menu_key(&msg)
                || handle_run_dialog_key(&msg)
                || handle_taskbar_key(taskbar_hwnd, &msg)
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

        if preview {
            unregister_preview_hotkeys(taskbar_hwnd);
        } else {
            unregister_shell_hotkeys(taskbar_hwnd);
        }
        Ok(())
    }
}

fn register_preview_hotkeys(hwnd: HWND) {
    let alt_shift = HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0);
    let ctrl_alt = HOT_KEY_MODIFIERS(
        windows::Win32::UI::Input::KeyboardAndMouse::MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0,
    );
    // Try Alt+Shift+S first; if the OS already owns it, fall back to Ctrl+Alt+S.
    // SAFETY: Registers non-conflicting Start Menu preview hotkey on owned taskbar HWND.
    if unsafe { RegisterHotKey(hwnd, HK_PREV_START, alt_shift, u32::from(b'S')) }.is_err() {
        let _ = unsafe { RegisterHotKey(hwnd, HK_PREV_START, ctrl_alt, u32::from(b'S')) };
    }
    let keys = [
        (HK_PREV_TASKBAR, u32::from(b'T')),
        (HK_PREV_RUN, u32::from(b'R')),
        (HK_PREV_QUICK_LINK, u32::from(b'X')),
        (HK_PREV_EXPLORER, u32::from(b'E')),
        (HK_PREV_QUIT, u32::from(b'Q')),
    ];
    for (id, vk) in keys {
        // SAFETY: Registers non-conflicting Alt+Shift+* preview hotkeys on owned taskbar HWND.
        if unsafe { RegisterHotKey(hwnd, id, alt_shift, vk) }.is_err() {
            let _ = unsafe { RegisterHotKey(hwnd, id, ctrl_alt, vk) };
        }
    }
}

fn unregister_preview_hotkeys(hwnd: HWND) {
    for id in [
        HK_PREV_START,
        HK_PREV_TASKBAR,
        HK_PREV_RUN,
        HK_PREV_QUICK_LINK,
        HK_PREV_EXPLORER,
        HK_PREV_QUIT,
    ] {
        // SAFETY: Unregisters preview hotkey IDs registered above.
        let _ = unsafe { UnregisterHotKey(hwnd, id) };
    }
}

fn register_shell_hotkeys(hwnd: HWND) {
    let mods = HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_NOREPEAT.0);
    let keys = [
        (HK_WIN_E, u32::from(b'E')),
        (HK_WIN_R, u32::from(b'R')),
        (HK_WIN_D, u32::from(b'D')),
        (HK_WIN_M, u32::from(b'M')),
        (HK_WIN_T, u32::from(b'T')),
        (HK_WIN_B, u32::from(b'B')),
        (HK_WIN_X, u32::from(b'X')),
    ];
    for (id, vk) in keys {
        // SAFETY: Registers per-shell Win+* global hotkey on owned taskbar HWND.
        let _ = unsafe { RegisterHotKey(hwnd, id, mods, vk) };
    }
    // Also bind Ctrl+Esc explicitly as a reliable fallback alongside SetTaskmanWindow (HSHELL_TASKMAN).
    // SAFETY: Registers Ctrl+Esc on owned taskbar HWND.
    let _ = unsafe {
        RegisterHotKey(
            hwnd,
            HK_CTRL_ESC,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_NOREPEAT.0),
            u32::from(VK_ESCAPE.0),
        )
    };
}

fn unregister_shell_hotkeys(hwnd: HWND) {
    for id in [
        HK_WIN_E,
        HK_WIN_R,
        HK_WIN_D,
        HK_WIN_M,
        HK_WIN_T,
        HK_WIN_B,
        HK_WIN_X,
        HK_CTRL_ESC,
    ] {
        // SAFETY: Unregisters hotkey IDs registered above.
        let _ = unsafe { UnregisterHotKey(hwnd, id) };
    }
}
