//! `rexplorer` — Native Rust Windows 11 + Classic File Explorer and Full Windows Shell.

#![windows_subsystem = "windows"]

mod address_bar;
mod command_bar;
mod dialogs;
mod explorer_window;
mod tab_bar;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use explorer_core::{parse_cli_args, AppConfig, CliCommand, Location};
use explorer_win32::ipc::{
    pipe_name_for_current_user, start_ipc_server, try_send_to_existing, IpcMessage,
};
use explorer_win32::shell_ops::shell_execute;
use explorer_win32::shell_switch::{
    install_shell, query_shell_status, restore_windows_shell, set_default_explorer,
    uninstall_shell, unset_default_explorer, ShellRegistryPaths,
};
use explorer_win32::window::ComStaGuard;
use tracing_subscriber::EnvFilter;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostMessageW, TranslateMessage, MSG, WM_APP,
};

use crate::explorer_window::{
    active_explorer_hwnd, handle_explorer_message_shortcut, open_tab_in_window,
    set_quit_on_last_close, ExplorerWindow,
};

const WM_APP_IPC_WAKE: u32 = WM_APP + 100;

fn attach_parent_console_for_cli() {
    // SAFETY: Best-effort attach to invoking terminal so CLI subcommands print cleanly (Ruling R4).
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn main() -> Result<()> {
    let cmd = parse_cli_args(std::env::args());

    // CLI management subcommands attach to parent console, execute, and exit immediately.
    match &cmd {
        CliCommand::ShellInstall
        | CliCommand::ShellUninstall
        | CliCommand::ShellStatus
        | CliCommand::RestoreWindowsShell
        | CliCommand::SetDefaultExplorer
        | CliCommand::UnsetDefaultExplorer => {
            attach_parent_console_for_cli();
            return run_cli_subcommand(&cmd);
        }
        CliCommand::DelegateClsid(clsid) => {
            let _com = ComStaGuard::init()?;
            let _ = shell_execute(
                HWND::default(),
                Path::new(r"C:\Windows\explorer.exe"),
                None,
                Some(clsid),
            );
            return Ok(());
        }
        _ => {}
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::sink)
        .init();

    let _com = ComStaGuard::init()?;

    match cmd {
        CliCommand::Open {
            location,
            select,
            new_window,
            synthetic_1m,
        } => run_standalone_explorer(location, select, new_window, synthetic_1m),
        CliCommand::Shell { preview } => {
            // Full shell session wired in Task 12; launch explorer fallback if invoked early.
            let _ = preview;
            run_standalone_explorer(None, None, true, false)
        }
        _ => Ok(()),
    }
}

fn run_cli_subcommand(cmd: &CliCommand) -> Result<()> {
    let paths = ShellRegistryPaths::production_defaults();
    let exe = std::env::current_exe()?;
    match cmd {
        CliCommand::ShellInstall => {
            let status = install_shell(&paths, &exe)?;
            println!("Installed rexplorer as per-user HKCU Windows shell.");
            println!("Recovery batch script: {}", status.recovery_bat.display());
            println!("Recovery registry file: {}", status.recovery_reg.display());
            println!("Sign out and sign back in to start the rexplorer shell.");
        }
        CliCommand::ShellUninstall => {
            uninstall_shell(&paths)?;
            println!("Removed per-user HKCU Winlogon Shell override.");
        }
        CliCommand::ShellStatus => {
            let status = query_shell_status(&paths)?;
            println!(
                "HKCU Shell value: {}",
                status.shell_value.as_deref().unwrap_or("<Windows default>")
            );
            println!("rexplorer shell active: {}", status.is_rexplorer_shell);
            println!("Default folder handler: {}", status.is_default_explorer);
            println!("Recovery .bat: {}", status.recovery_bat.display());
            println!("Recovery .reg: {}", status.recovery_reg.display());
        }
        CliCommand::RestoreWindowsShell => {
            restore_windows_shell(&paths)?;
            println!("Restored Windows Explorer shell and launched C:\\Windows\\explorer.exe.");
        }
        CliCommand::SetDefaultExplorer => {
            set_default_explorer(&paths, &exe)?;
            println!(
                "Registered rexplorer as per-user default handler for Folder/Directory/Drive."
            );
        }
        CliCommand::UnsetDefaultExplorer => {
            unset_default_explorer(&paths)?;
            println!("Restored default Windows folder handler overrides.");
        }
        _ => {}
    }
    Ok(())
}

fn run_standalone_explorer(
    location: Option<PathBuf>,
    select: Option<PathBuf>,
    new_window: bool,
    synthetic_1m: bool,
) -> Result<()> {
    let pipe_name = pipe_name_for_current_user(false);

    // Single-instance IPC: forward path to running instance unless `--new-window` or `--synthetic-1m`.
    if !new_window && !synthetic_1m {
        let msg = IpcMessage::OpenPath {
            path: location.clone(),
            select: select.clone(),
            new_window: false,
        };
        if try_send_to_existing(&pipe_name, &msg) {
            return Ok(());
        }
    }

    let config = Rc::new(RefCell::new(AppConfig::load(
        &AppConfig::default_config_path(),
    )));
    set_quit_on_last_close(true);

    let initial_loc = location.map_or_else(
        || {
            std::env::var_os("USERPROFILE")
                .map(|h| Location::Path(PathBuf::from(h)))
                .unwrap_or(Location::ThisPc)
        },
        Location::Path,
    );
    let select_name = select
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());

    let (ipc_tx, ipc_rx) = crossbeam_channel::unbounded::<IpcMessage>();

    let cfg_for_new = Rc::clone(&config);
    let on_new_window: Rc<dyn Fn(Location)> = Rc::new(move |loc| {
        let cfg_clone = Rc::clone(&cfg_for_new);
        let noop: Rc<dyn Fn(Location)> = Rc::new(|_| {});
        let _ = ExplorerWindow::create(loc, None, false, cfg_clone, noop);
    });

    let main_hwnd = ExplorerWindow::create(
        initial_loc,
        select_name,
        synthetic_1m,
        Rc::clone(&config),
        on_new_window,
    )?;
    let main_raw = main_hwnd.0 as usize;

    let _ipc_server = if !synthetic_1m {
        start_ipc_server(
            pipe_name,
            Arc::new(move |msg| {
                if ipc_tx.send(msg).is_ok() {
                    // SAFETY: Wakes UI thread to process incoming IPC open-tab request.
                    let _ = unsafe {
                        PostMessageW(
                            HWND(main_raw as *mut _),
                            WM_APP_IPC_WAKE,
                            windows::Win32::Foundation::WPARAM(0),
                            windows::Win32::Foundation::LPARAM(0),
                        )
                    };
                }
            }),
        )
        .ok()
    } else {
        None
    };

    let mut msg = MSG::default();
    // SAFETY: Standard Win32 STA message pump.
    while unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) }.as_bool() {
        if msg.message == WM_APP_IPC_WAKE {
            while let Ok(IpcMessage::OpenPath {
                path,
                select,
                new_window,
            }) = ipc_rx.try_recv()
            {
                let loc = path.map_or(Location::ThisPc, Location::Path);
                let sel =
                    select.and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
                if new_window {
                    let _ = ExplorerWindow::create(
                        loc,
                        sel,
                        false,
                        Rc::clone(&config),
                        Rc::new(|_| {}),
                    );
                } else if let Some(target) = active_explorer_hwnd() {
                    open_tab_in_window(target, loc, sel);
                }
            }
            continue;
        }
        if handle_explorer_message_shortcut(&msg) {
            continue;
        }
        // SAFETY: Dispatches untranslated / translated Win32 window messages.
        unsafe {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }

    Ok(())
}
