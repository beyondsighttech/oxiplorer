//! `OxiPlorer` (`oxiplorer.exe`) — Native Rust Windows 11 + Classic File Explorer and Full Windows Shell.

#![windows_subsystem = "windows"]

mod address_bar;
mod desktop_window;
mod dialogs;
mod explorer_window;
mod quick_link;
mod run_dialog;
mod settings_dialog;
mod shell_session;
mod start_menu;
mod tab_bar;
mod taskbar_window;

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
use std::io::Write;
use tracing_subscriber::EnvFilter;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostMessageW, TranslateMessage, MSG, WM_APP,
};

use crate::explorer_window::{
    active_explorer_hwnd, handle_explorer_message_shortcut, open_tab_in_window,
    set_quit_on_last_close, ExplorerWindow,
};
use crate::shell_session::ShellSession;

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
        "OxiPlorer v{} — Native Rust Windows File Explorer & Shell\n\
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
         \t--shell                    Run full Windows Desktop + Taskbar + Start Menu shell\n\
         \t--shell --preview          Safe side-by-side shell preview (no registry edits)\n\
         \t--shell-install            Install OxiPlorer as per-user HKCU Windows shell\n\
         \t--shell-uninstall          Remove per-user HKCU Winlogon Shell override\n\
         \t--shell-status             Show current HKCU shell & default-explorer status\n\
         \t--restore-windows-shell    Restore Windows Explorer shell immediately\n\
         \t--set-default-explorer     Register as per-user default folder handler\n\
         \t--unset-default-explorer   Remove per-user default folder handler\n\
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
                    eprintln!("Update check failed ({repo}): {e}");
                }
            }
            let _ = std::io::stdout().flush();
            return Ok(());
        }
        CliCommand::ShellInstall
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
        CliCommand::Shell { preview } => ShellSession::run(preview),
        _ => Ok(()),
    }
}

fn run_cli_subcommand(cmd: &CliCommand) -> Result<()> {
    let paths = ShellRegistryPaths::production_defaults();
    let exe = std::env::current_exe()?;
    match cmd {
        CliCommand::ShellInstall => {
            let status = install_shell(&paths, &exe)?;
            println!("Installed OxiPlorer as per-user HKCU Windows shell.");
            println!("Recovery batch script: {}", status.recovery_bat.display());
            println!("Recovery registry file: {}", status.recovery_reg.display());
            println!("Sign out and sign back in to start the OxiPlorer shell.");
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
            println!("OxiPlorer shell active: {}", status.is_rexplorer_shell);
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
                "Registered OxiPlorer as per-user default handler for Folder/Directory/Drive."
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
    let initial_loc = location.clone().map_or_else(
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
            path: location,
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
                            WPARAM(0),
                            LPARAM(0),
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
