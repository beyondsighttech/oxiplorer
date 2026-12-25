//! CLI argument parser supporting `explorer.exe`-compatible `/select,` flags and CLSID detection.

use std::path::PathBuf;

/// Parsed top-level command for `rexplorer.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Open a File Explorer window or tab.
    Open {
        /// Directory to navigate to (`None` opens default home / Quick Access / This PC).
        location: Option<PathBuf>,
        /// Optional file/folder path to focus and select after opening its parent.
        select: Option<PathBuf>,
        /// Force opening a brand-new Explorer window instead of adding a tab via IPC.
        new_window: bool,
        /// Populate a deterministic 1,000,000-entry virtual dataset for UIA/stress verification.
        synthetic_1m: bool,
    },
    /// Virtual shell namespace CLSID (`::{...}` or `shell:::{...}`) delegated safely to Windows.
    DelegateClsid(String),
    /// Run full shell session (`--shell` or safe side-by-side `--shell --preview`).
    Shell {
        /// Non-invasive preview mode (alternate window classes, no Winlogon/workarea takeover).
        preview: bool,
    },
    /// Register `rexplorer.exe --shell` in per-user `HKCU\...\Winlogon\Shell`.
    ShellInstall,
    /// Remove per-user `HKCU\...\Winlogon\Shell` override.
    ShellUninstall,
    /// Print current per-user shell and default-explorer registration status.
    ShellStatus,
    /// Restore Windows default shell and immediately launch `C:\Windows\explorer.exe`.
    RestoreWindowsShell,
    /// Opt-in per-user default folder handler (`HKCU\Software\Classes\Folder|Directory|Drive`).
    SetDefaultExplorer,
    /// Remove per-user default folder handler overrides.
    UnsetDefaultExplorer,
    /// Print CLI usage help and exit.
    Help,
    /// Print version string and exit.
    Version,
    /// Check GitHub Releases for a newer version of OxiPlorer and exit.
    CheckUpdate,
}

/// Returns `true` if `arg` refers to a Windows virtual shell CLSID (`::{...}` or `shell:::{...}`).
#[must_use]
pub fn is_virtual_clsid(arg: &str) -> bool {
    let trimmed = strip_surrounding_quotes(arg.trim());
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("::{")
        || lower.starts_with("shell:::{")
        || lower.starts_with("shell:")
            && !lower.starts_with("shell-install")
            && !lower.starts_with("shell-uninstall")
            && !lower.starts_with("shell-status")
}

/// Parses command-line arguments (including argv\[0\] program name).
#[must_use]
pub fn parse_cli_args<I: IntoIterator<Item = String>>(args: I) -> CliCommand {
    let items: Vec<String> = args.into_iter().skip(1).collect();

    let mut shell_mode = false;
    let mut preview = false;
    let mut new_window = false;
    let mut synthetic_1m = false;
    let mut select: Option<PathBuf> = None;
    let mut location: Option<PathBuf> = None;

    let mut i = 0;
    while i < items.len() {
        let raw = items[i].trim();
        let lower = raw.to_ascii_lowercase();

        match lower.as_str() {
            "--help" | "-h" | "/?" | "/h" | "help" => return CliCommand::Help,
            "--version" | "-v" | "-V" => return CliCommand::Version,
            "--check-update" | "check-update" => return CliCommand::CheckUpdate,
            "--shell" => {
                shell_mode = true;
                i += 1;
                continue;
            }
            "--preview" => {
                preview = true;
                i += 1;
                continue;
            }
            "--new-window" | "/n" | "/n," => {
                new_window = true;
                i += 1;
                continue;
            }
            "--synthetic-1m" => {
                synthetic_1m = true;
                i += 1;
                continue;
            }
            "shell-install" | "--shell-install" => return CliCommand::ShellInstall,
            "shell-uninstall" | "--shell-uninstall" => return CliCommand::ShellUninstall,
            "shell-status" | "--shell-status" => return CliCommand::ShellStatus,
            "--restore-windows-shell" | "restore-windows-shell" => {
                return CliCommand::RestoreWindowsShell;
            }
            "set-default-explorer" | "--set-default-explorer" => {
                return CliCommand::SetDefaultExplorer;
            }
            "unset-default-explorer" | "--unset-default-explorer" => {
                return CliCommand::UnsetDefaultExplorer;
            }
            "/e" | "/e," | "/separate" => {
                i += 1;
                continue;
            }
            _ => {}
        }

        let select_target = if matches!(lower.as_str(), "/select" | "/select,") {
            i += 1;
            Some(items.get(i).map_or("", String::as_str))
        } else {
            strip_prefix_ascii_ci(raw, "/select,")
        };
        if let Some(rest) = select_target {
            let target = normalize_drive_input(rest);
            if is_virtual_clsid(&target) {
                return CliCommand::DelegateClsid(target);
            }
            if !target.is_empty() {
                let pb = PathBuf::from(target);
                if pb.has_root() && pb.parent().is_none() {
                    location = Some(pb);
                    select = None;
                } else {
                    location = pb
                        .parent()
                        .map(PathBuf::from)
                        .filter(|p| !p.as_os_str().is_empty());
                    select = Some(pb);
                }
            }
            i += 1;
            continue;
        }

        if let Some(rest) =
            strip_prefix_ascii_ci(raw, "/e,").or_else(|| strip_prefix_ascii_ci(raw, "/root,"))
        {
            let target = normalize_drive_input(rest);
            if is_virtual_clsid(&target) {
                return CliCommand::DelegateClsid(target);
            }
            if !target.is_empty() {
                location = Some(PathBuf::from(target));
            }
            i += 1;
            continue;
        }

        let cleaned = normalize_drive_input(raw);
        if is_virtual_clsid(&cleaned) {
            return CliCommand::DelegateClsid(cleaned);
        }

        if !cleaned.is_empty() && !cleaned.starts_with("--") {
            location = Some(PathBuf::from(cleaned));
        }

        i += 1;
    }

    if shell_mode {
        return CliCommand::Shell { preview };
    }

    CliCommand::Open {
        location,
        select,
        new_window,
        synthetic_1m,
    }
}

fn strip_surrounding_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(s)
}

/// Resolve a bare Windows drive to its root in the CLI, Run and address bar.
/// A quoted root from a shell handler can arrive with a literal trailing quote.
#[must_use]
pub fn normalize_drive_input(raw: &str) -> String {
    let path = strip_surrounding_quotes(raw.trim()).trim_end_matches('"');
    match path.as_bytes() {
        [drive, b':'] | [drive, b':', b'\\' | b'/'] if drive.is_ascii_alphabetic() => {
            format!("{}:\\", char::from(drive.to_ascii_uppercase()))
        }
        _ => path.to_owned(),
    }
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}
