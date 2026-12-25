//! `OxiPlorer` (`oxiplorer.exe`) — Fast, screen-reader-first native Rust Windows File Explorer
//! and Classic Start Menu companion (keeps Windows Taskbar, `Alt+Tab`, and `Win+B` native).

#![windows_subsystem = "windows"]

mod address_bar;
mod dialogs;
mod explorer_window;
mod preferences;
mod run_dialog;
mod settings_dialog;
mod start_companion;
mod start_menu;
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
    query_shell_status, restore_windows_shell, set_default_explorer, set_start_menu_autostart,
    uninstall_shell, unset_default_explorer, unset_start_menu_autostart, ShellRegistryPaths,
};
use explorer_win32::window::ComStaGuard;
use std::io::Write;
use tracing_subscriber::EnvFilter;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG, WM_APP,
};

use crate::explorer_window::{
    active_explorer_hwnd, handle_explorer_message_shortcut, open_tab_in_window,
    set_quit_on_last_close, ExplorerWindow,
};
use crate::start_companion::StartCompanion;

const WM_APP_IPC_WAKE: u32 = WM_APP + 100;

fn attach_parent_console_for_cli() {
    // Only attach to parent console when stdout is not already redirected to a pipe/file,
    // so piped/captured output in scripts and terminals both work reliably (Ruling R4).
    // SAFETY: Standard Win32 handle/type query and optional parent console attachment.
    unsafe {
        let already_redirected = GetStdHandle(STD_OUTPUT_HANDLE)
            .ok()
            .is_some_and(|h| !h.is_invalid() && GetFileType(h) != FILE_TYPE_UNKNOWN);
        if !already_redirected {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn print_cli_help() {
    println!(
        "OxiPlorer v{} — Native Rust Windows File Explorer & Classic Start Menu\n\
         \n\
         USAGE:\n\
         \toxiplorer.exe [OPTIONS] [PATH]\n\
         \n\
         OPTIONS:\n\
         \t-h, --help                 Print this help message and exit\n\
         \t-v, --version              Print version and exit\n\
         \t--new-window, /n           Open in a new File Explorer window\n\
         \t/select,<PATH>             Open parent folder and select PATH\n\
         \t--synthetic-1m             Load 1,000,000 virtual rows for stress/UIA testing\n\
         \t--start-menu               Run Start Menu companion (keeps Windows Taskbar, Alt+Tab & Win+B native)\n\
         \t--stop-start-menu          Stop running Start Menu companion\n\
         \t--install-start-menu       Launch Start Menu companion automatically at sign-in (HKCU Run)\n\
         \t--uninstall-start-menu     Remove Start Menu companion sign-in startup entry\n\
         \t--set-default-explorer     Register as per-user default folder handler (HKCU)\n\
         \t--unset-default-explorer   Remove per-user default folder handler\n\
         \t--shell-uninstall          Roll back any legacy HKCU Winlogon Shell override\n\
         \t--shell-status             Show current HKCU registration status\n\
         \t--restore-windows-shell    Roll back all overrides and launch C:\\Windows\\explorer.exe\n\
         \t--check-update             Check GitHub Releases for a newer version",
        explorer_core::version()
    );
    let _ = std::io::stdout().flush();
}

fn main() -> Result<()> {
    let cmd = parse_cli_args(std::env::args());

    // CLI management subcommands attach to parent console, execute, and exit immediately.
    match &cmd {
        CliCommand::Help => {
            attach_parent_console_for_cli();
            print_cli_help();
            return Ok(());
        }
        CliCommand::Version => {
            attach_parent_console_for_cli();
            println!("OxiPlorer v{}", explorer_core::version());
            let _ = std::io::stdout().flush();
            return Ok(());
        }
        CliCommand::CheckUpdate => {
            attach_parent_console_for_cli();
            let repo = explorer_core::resolve_update_repo();
            let current = explorer_core::version();
            match explorer_core::check_github_update(&repo, current) {
                Ok(explorer_core::UpdateStatus::UpToDate { current }) => {
                    println!("OxiPlorer v{current} is up to date ({repo}).");
                }
                Ok(explorer_core::UpdateStatus::UpdateAvailable(info)) => {
                    println!(
                        "Update available: v{} (current v{current})\nRelease page: {}",
                        info.version, info.html_url
                    );
                    if let Some(url) = info.installer_url {
                        println!("Installer: {url}");
                    }
                }
                Err(e) => {
                    anyhow::bail!("Update check failed ({repo}): {e}");
                }
            }
            let _ = std::io::stdout().flush();
            return Ok(());
        }
        CliCommand::StopStartMenu
        | CliCommand::InstallStartMenu
        | CliCommand::UninstallStartMenu
        | CliCommand::ShellUninstall
        | CliCommand::ShellStatus
        | CliCommand::RestoreWindowsShell
        | CliCommand::SetDefaultExplorer
        | CliCommand::UnsetDefaultExplorer => {
            attach_parent_console_for_cli();
            let res = run_cli_subcommand(&cmd);
            let _ = std::io::stdout().flush();
            return res;
        }
        CliCommand::DelegateClsid(clsid) => {
            if let Some(native_loc) = clsid_to_native_location(clsid) {
                let _com = ComStaGuard::init()?;
                return run_standalone_explorer_loc(native_loc, None, false, false);
            }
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
        CliCommand::StartMenu => StartCompanion::run(),
        _ => Ok(()),
    }
}

fn run_cli_subcommand(cmd: &CliCommand) -> Result<()> {
    let paths = ShellRegistryPaths::production_defaults();
    let exe = std::env::current_exe()?;
    match cmd {
        CliCommand::StopStartMenu => {
            if StartCompanion::stop_running()? {
                println!("Stopped OxiPlorer Start Menu companion.");
            } else {
                println!("OxiPlorer Start Menu companion is not running.");
            }
        }
        CliCommand::InstallStartMenu => {
            set_start_menu_autostart(&paths, &exe)?;
            println!("Enabled OxiPlorer Start Menu companion at sign-in (HKCU Run).");
        }
        CliCommand::UninstallStartMenu => {
            unset_start_menu_autostart(&paths)?;
            println!("Removed OxiPlorer Start Menu companion sign-in entry.");
        }
        CliCommand::ShellUninstall => {
            uninstall_shell(&paths)?;
            println!("Rolled back any legacy OxiPlorer login shell override.");
        }
        CliCommand::ShellStatus => {
            let status = query_shell_status(&paths)?;
            println!(
                "HKCU Shell value: {}",
                status.shell_value.as_deref().unwrap_or("<Windows default>")
            );
            println!("Legacy login shell active: {}", status.is_rexplorer_shell);
            println!("Default folder handler: {}", status.is_default_explorer);
            println!(
                "Start Menu companion autostart: {}",
                status.is_start_menu_autostart
            );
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
                "Registered OxiPlorer as per-user default handler for Folder/Directory/Drive."
            );
        }
        CliCommand::UnsetDefaultExplorer => {
            unset_default_explorer(&paths)?;
            println!("Rolled back any OxiPlorer folder handler overrides.");
        }
        _ => {}
    }
    Ok(())
}

fn clsid_to_native_location(clsid: &str) -> Option<Location> {
    let lower = clsid.trim().to_ascii_lowercase();
    if lower.contains("20d04fe0-3aea-1069-a2d8-08002b30309d") {
        // This PC
        Some(Location::ThisPc)
    } else if lower.contains("645ff040-5081-101b-9f08-00aa002f954e") {
        // Recycle Bin
        Some(Location::RecycleBin)
    } else if lower.contains("f02c1a0d-be21-4350-88b0-7367fc96ef3c") {
        // Network
        Some(Location::Network)
    } else if lower.contains("679f85cb-0220-4080-b29b-5540cc05aab6")
        || lower.contains("f874310e-b6b7-47dc-bc84-b9e6b38f5903")
    {
        // Quick Access / Home
        Some(Location::QuickAccess)
    } else {
        None
    }
}

fn run_standalone_explorer(
    location: Option<PathBuf>,
    select: Option<PathBuf>,
    new_window: bool,
    synthetic_1m: bool,
) -> Result<()> {
    let make_absolute = |path: PathBuf| std::path::absolute(&path).unwrap_or(path);
    let location = location.map(make_absolute);
    let select = select.map(make_absolute);
    let initial_loc = location.map_or_else(
        || {
            std::env::var_os("USERPROFILE")
                .map(|h| Location::Path(PathBuf::from(h)))
                .unwrap_or(Location::ThisPc)
        },
        Location::Path,
    );
    let pipe_name = pipe_name_for_current_user(false);

    // Single-instance IPC: forward path to running instance unless `--new-window` or `--synthetic-1m`.
    if !new_window && !synthetic_1m {
        let msg = IpcMessage::OpenPath {
            path: match &initial_loc {
                Location::Path(path) => Some(path.clone()),
                _ => None,
            },
            select: select.clone(),
            new_window: false,
        };
        if try_send_to_existing(&pipe_name, &msg) {
            return Ok(());
        }
    }

    run_standalone_explorer_loc(initial_loc, select, new_window, synthetic_1m)
}

fn run_standalone_explorer_loc(
    initial_loc: Location,
    select: Option<PathBuf>,
    _new_window: bool,
    synthetic_1m: bool,
) -> Result<()> {
    let pipe_name = pipe_name_for_current_user(false);
    let config = Rc::new(RefCell::new(AppConfig::load(
        &AppConfig::default_config_path(),
    )));
    set_quit_on_last_close(true);

    let select_name = select
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());

    let (ipc_tx, ipc_rx) = crossbeam_channel::unbounded::<IpcMessage>();

    ExplorerWindow::create(initial_loc, select_name, synthetic_1m, Rc::clone(&config))?;
    // SAFETY: The STA and its message queue live until the last Explorer window closes.
    let ui_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };

    let _ipc_server = if !synthetic_1m {
        start_ipc_server(
            pipe_name,
            Arc::new(move |msg| {
                if ipc_tx.send(msg).is_ok() {
                    // SAFETY: Wakes UI thread to process incoming IPC open-tab request.
                    let _ = unsafe {
                        PostThreadMessageW(ui_thread, WM_APP_IPC_WAKE, WPARAM(0), LPARAM(0))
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
        // A nested dialog loop may already have consumed the wake message.
        if !ipc_rx.is_empty() {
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
                    let _ = ExplorerWindow::create(loc, sel, false, Rc::clone(&config));
                } else if let Some(target) = active_explorer_hwnd() {
                    open_tab_in_window(target, loc, sel);
                }
            }
        }
        if msg.message == WM_APP_IPC_WAKE {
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
