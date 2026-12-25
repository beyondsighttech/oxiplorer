//! Safe per-user (`HKCU`) Windows Shell switcher, opt-in default folder handler, and
//! automatic one-click recovery script generator (`restore-windows-explorer.bat` / `.reg`).

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HWND};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::shell_ops::shell_execute;
use crate::window::{from_wide, to_wide};
use crate::{Win32Error, Win32Result};

const FOLDER_CLASSES: [&str; 3] = ["Folder", "Directory", "Drive"];
const WIN_E_CLSID: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const MANAGED_MARKER: &str = "OxiPlorerManaged";
const START_MENU_RUN_NAME: &str = "OxiPlorerStartMenu";

/// Parameterized HKCU registry paths and recovery directory (allows full isolated testing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellRegistryPaths {
    /// HKCU subkey holding legacy per-user `Shell` value (kept for safe rollback).
    pub winlogon_subkey: String,
    /// HKCU subkey holding per-user sign-in `Run` entries (Start Menu companion autostart).
    pub run_subkey: String,
    /// HKCU prefix holding per-user shell class overrides (`Folder`, `Directory`, `Drive`).
    pub classes_prefix: String,
    /// Directory where `restore-windows-explorer.bat` and `.reg` are written.
    pub recovery_dir: PathBuf,
}

impl ShellRegistryPaths {
    /// Production HKCU paths (`Winlogon`, `Run`, `Software\Classes`, `%LOCALAPPDATA%\oxiplorer`).
    #[must_use]
    pub fn production_defaults() -> Self {
        let recovery_dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("oxiplorer");
        Self {
            winlogon_subkey: r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon".to_string(),
            run_subkey: r"Software\Microsoft\Windows\CurrentVersion\Run".to_string(),
            classes_prefix: r"Software\Classes".to_string(),
            recovery_dir,
        }
    }

    /// Path to the generated one-click batch recovery script.
    #[must_use]
    pub fn recovery_bat_path(&self) -> PathBuf {
        self.recovery_dir.join("restore-windows-explorer.bat")
    }

    /// Path to the generated Windows Registry rollback file.
    #[must_use]
    pub fn recovery_reg_path(&self) -> PathBuf {
        self.recovery_dir.join("restore-windows-explorer.reg")
    }
}

/// Snapshot of per-user shell, Start Menu autostart, and default file explorer status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSwitchStatus {
    /// Current `HKCU\...\Winlogon\Shell` string, if present.
    pub shell_value: Option<String>,
    /// `true` when legacy `HKCU\...\Winlogon\Shell` points to OxiPlorer.
    pub is_rexplorer_shell: bool,
    /// `true` when `Folder`, `Directory`, and `Drive` open handlers are registered to OxiPlorer.
    pub is_default_explorer: bool,
    /// `true` when the Start Menu companion is set to launch at sign-in (`HKCU\...\Run`).
    pub is_start_menu_autostart: bool,
    /// Path to `restore-windows-explorer.bat`.
    pub recovery_bat: PathBuf,
    /// Path to `restore-windows-explorer.reg`.
    pub recovery_reg: PathBuf,
}

// A snapshot is attached to each specific value, never to an entire class tree.
// Keep the original type as well as the unexpanded text for REG_EXPAND_SZ.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct TextValue {
    text: String,
    expand: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    previous: Option<TextValue>,
    installed: String,
}

struct Setting {
    key: String,
    name: &'static str,
    value: String,
}

impl Setting {
    fn marker(&self) -> String {
        format!("OxiPlorerBackup.{}", self.name)
    }

    fn current(&self) -> Win32Result<Option<TextValue>> {
        read_hkcu_text(&self.key, self.name)
    }

    fn snapshot(&self) -> Win32Result<Option<Snapshot>> {
        let Some(raw) = read_hkcu_text(&self.key, &self.marker())? else {
            return Ok(None);
        };
        serde_json::from_str(&raw.text)
            .map(Some)
            .map_err(|err| Win32Error::InvalidInput(format!("Unreadable OxiPlorer backup. {err}")))
    }

    fn legacy(&self, current: &str) -> bool {
        // v0.1 used a shared marker for folder verbs and none for the login shell.
        if self.name == "Shell" {
            return is_legacy_command(current, true);
        }
        if self.name == "DelegateExecute" {
            return current.is_empty()
                && read_hkcu_sz(&self.key, "")
                    .is_some_and(|command| is_legacy_command(&command, false));
        }
        if self.key.ends_with(r"\shell") {
            return current == "open"
                && read_hkcu_sz(&self.key, MANAGED_MARKER).as_deref() == Some("1");
        }
        is_legacy_command(current, false)
    }

    fn owned(&self, current: &Option<TextValue>, snapshot: &Option<Snapshot>) -> bool {
        current.as_ref().is_some_and(|v| {
            !v.expand
                && match snapshot {
                    Some(backup) => backup.installed == v.text,
                    None => self.legacy(&v.text),
                }
        })
    }

    fn is_active(&self) -> Win32Result<bool> {
        Ok(self.owned(&self.current()?, &self.snapshot()?))
    }

    fn restore(&self) -> Win32Result<()> {
        let current = self.current()?;
        let backup = self.snapshot()?;
        if self.owned(&current, &backup) {
            match backup.as_ref().and_then(|b| b.previous.as_ref()) {
                Some(old) => write_hkcu_text(&self.key, self.name, &old.text, old.expand)?,
                None => delete_hkcu_value(&self.key, self.name)?,
            }
        }
        if backup.is_some() {
            delete_hkcu_value(&self.key, &self.marker())?;
        }
        if self.name.is_empty() && read_hkcu_sz(&self.key, MANAGED_MARKER).as_deref() == Some("1") {
            delete_hkcu_value(&self.key, MANAGED_MARKER)?;
        }
        Ok(())
    }
}

fn is_legacy_command(command: &str, shell: bool) -> bool {
    let Some((exe, args)) = command
        .trim()
        .strip_prefix('"')
        .and_then(|s| s.split_once('"'))
    else {
        return false;
    };
    let name = Path::new(exe)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    (name.eq_ignore_ascii_case("oxiplorer.exe") || name.eq_ignore_ascii_case("rexplorer.exe"))
        && if shell {
            args.trim() == "--shell"
        } else {
            matches!(args.trim(), "" | "%1" | "\"%1\"")
        }
}

fn shell_setting(paths: &ShellRegistryPaths, exe: &str) -> Setting {
    Setting {
        key: paths.winlogon_subkey.clone(),
        name: "Shell",
        value: format!("\"{exe}\" --shell"),
    }
}

fn folder_settings(paths: &ShellRegistryPaths, exe: &str) -> Vec<Setting> {
    let mut settings = Vec::new();
    for class in FOLDER_CLASSES {
        let shell = format!(r"{}\{class}\shell", paths.classes_prefix);
        let key = format!(r"{shell}\open\command");
        settings.push(Setting {
            key: shell,
            name: "",
            value: "open".into(),
        });
        // A trailing backslash before a closing quote is special to Windows command-line
        // parsing. Drive letters contain no spaces, so pass just the drive root unquoted.
        let arg = if class == "Drive" { "%1" } else { "\"%1\"" };
        settings.push(Setting {
            key: key.clone(),
            name: "",
            value: format!("\"{exe}\" {arg}"),
        });
        settings.push(Setting {
            key,
            name: "DelegateExecute",
            value: String::new(),
        });
    }
    let key = format!(
        r"{}\{WIN_E_CLSID}\shell\opennewwindow\command",
        paths.classes_prefix
    );
    settings.push(Setting {
        key: key.clone(),
        name: "",
        value: format!("\"{exe}\""),
    });
    settings.push(Setting {
        key,
        name: "DelegateExecute",
        value: String::new(),
    });
    settings
}

fn register(paths: &ShellRegistryPaths, exe_path: &Path, login_shell: bool) -> Win32Result<()> {
    if !exe_path.is_file() {
        return Err(Win32Error::InvalidInput(format!(
            "executable does not exist: {}",
            exe_path.display()
        )));
    }
    let canonical = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf());
    let exe = strip_verbatim_prefix(&canonical);
    let mut settings = folder_settings(paths, &exe);
    settings.push(shell_setting(paths, &exe));
    let mut plan = Vec::new();
    let mut reg = "Windows Registry Editor Version 5.00\r\n\r\n".to_string();
    for setting in settings {
        let apply = login_shell == (setting.name == "Shell");
        let current = setting.current()?;
        let backup = setting.snapshot()?;
        let ours = setting.owned(&current, &backup);
        if !apply && !ours {
            continue;
        }
        let previous = if ours {
            backup.and_then(|b| b.previous)
        } else {
            current
        };
        recovery_entry(&mut reg, &setting, previous.as_ref());
        if apply {
            let snapshot = Snapshot {
                previous,
                installed: setting.value.clone(),
            };
            let json = serde_json::to_string(&snapshot)
                .map_err(|e| Win32Error::InvalidInput(e.to_string()))?;
            plan.push((setting, json));
        }
    }
    // A failed backup or script write must never leave a new handler without recovery.
    write_recovery_scripts(paths, &reg)?;
    for (setting, data) in plan {
        write_hkcu_text(&setting.key, &setting.marker(), &data, false)?;
        write_hkcu_text(&setting.key, setting.name, &setting.value, false)?;
    }
    Ok(())
}

/// Registers `--start-menu` under per-user `HKCU\...\CurrentVersion\Run` (reversible;
/// keeps stock Windows Taskbar, `Alt+Tab`, and `Win+B` untouched).
pub fn set_start_menu_autostart(paths: &ShellRegistryPaths, exe_path: &Path) -> Win32Result<()> {
    if !exe_path.is_file() {
        return Err(Win32Error::InvalidInput(format!(
            "executable does not exist: {}",
            exe_path.display()
        )));
    }
    let canonical = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf());
    let exe = strip_verbatim_prefix(&canonical);
    let cmd = format!("\"{exe}\" --start-menu");
    write_hkcu_text(&paths.run_subkey, START_MENU_RUN_NAME, &cmd, false)
}

/// Removes OxiPlorer's Start Menu companion sign-in entry from `HKCU\...\CurrentVersion\Run`.
pub fn unset_start_menu_autostart(paths: &ShellRegistryPaths) -> Win32Result<()> {
    delete_hkcu_value(&paths.run_subkey, START_MENU_RUN_NAME)
}

/// Returns `true` when `HKCU\...\CurrentVersion\Run\OxiPlorerStartMenu` points to `--start-menu`.
pub fn is_start_menu_autostart(paths: &ShellRegistryPaths) -> Win32Result<bool> {
    Ok(read_hkcu_text(&paths.run_subkey, START_MENU_RUN_NAME)?
        .is_some_and(|v| !v.expand && v.text.contains("--start-menu")))
}

/// Restore the prior per-user login shell only if the current one is still ours.
pub fn uninstall_shell(paths: &ShellRegistryPaths) -> Win32Result<()> {
    shell_setting(paths, "").restore()
}

fn notify_folder_change(paths: &ShellRegistryPaths) {
    if paths
        .classes_prefix
        .eq_ignore_ascii_case(r"Software\Classes")
    {
        // SAFETY: Broadcast only when changing real associations, never for isolated tests.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}

/// Opt into the per-user folder, drive and Win+E associations independently of login.
pub fn set_default_explorer(paths: &ShellRegistryPaths, exe_path: &Path) -> Win32Result<()> {
    register(paths, exe_path, false)?;
    notify_folder_change(paths);
    Ok(())
}

/// Restore only our individual values, leaving sibling handlers and later changes untouched.
pub fn unset_default_explorer(paths: &ShellRegistryPaths) -> Win32Result<()> {
    // Restore legacy DelegateExecute while its identifying command still exists.
    for setting in folder_settings(paths, "").into_iter().rev() {
        setting.restore()?;
    }
    notify_folder_change(paths);
    Ok(())
}

/// Queries current per-user shell, Start Menu companion autostart, and default explorer status.
pub fn query_shell_status(paths: &ShellRegistryPaths) -> Win32Result<ShellSwitchStatus> {
    let shell = shell_setting(paths, "");
    let mut is_default_explorer = true;
    for setting in folder_settings(paths, "") {
        if setting.key.ends_with(r"\open\command") && setting.name.is_empty() {
            is_default_explorer &= setting.is_active()?;
        }
    }
    Ok(ShellSwitchStatus {
        shell_value: shell.current()?.map(|v| v.text),
        is_rexplorer_shell: shell.is_active()?,
        is_default_explorer,
        is_start_menu_autostart: is_start_menu_autostart(paths)?,
        recovery_bat: paths.recovery_bat_path(),
        recovery_reg: paths.recovery_reg_path(),
    })
}

/// Roll back our registrations, then launch Windows Explorer for this session.
pub fn restore_windows_shell(paths: &ShellRegistryPaths) -> Win32Result<()> {
    uninstall_shell(paths)?;
    unset_default_explorer(paths)?;
    let root =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    shell_execute(HWND::default(), &root.join("explorer.exe"), None, None)
}

fn recovery_entry(reg: &mut String, setting: &Setting, old: Option<&TextValue>) {
    use std::fmt::Write;
    let name = if setting.name.is_empty() {
        "@".into()
    } else {
        format!("\"{}\"", setting.name)
    };
    reg.push_str(&format!("[HKEY_CURRENT_USER\\{}]\r\n{name}=", setting.key));
    if let Some(value) = old {
        // Use hex encoding so Unicode, quotes and line breaks round-trip without
        // embedding any previous command in the batch program.
        let _ = write!(reg, "hex({}):", if value.expand { 2 } else { 1 });
        for (i, byte) in to_wide(&value.text)
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .enumerate()
        {
            if i > 0 {
                reg.push(',');
            }
            if i > 0 && i % 24 == 0 {
                reg.push_str("\\\r\n  ");
            }
            let _ = write!(reg, "{byte:02x}");
        }
    } else {
        reg.push('-');
    }
    reg.push_str(&format!("\r\n\"{}\"=-\r\n", setting.marker()));
    if setting.name.is_empty() {
        reg.push_str("\"OxiPlorerManaged\"=-\r\n");
    }
    reg.push_str("\r\n");
}

fn write_recovery_scripts(paths: &ShellRegistryPaths, reg: &str) -> Win32Result<()> {
    let bat = "@echo off\r\n\
        echo Restoring the saved Windows Explorer settings...\r\n\
        \"%SystemRoot%\\System32\\reg.exe\" import \"%~dp0restore-windows-explorer.reg\" || exit /b 1\r\n\
        start \"\" \"%SystemRoot%\\explorer.exe\"\r\n";
    fs::create_dir_all(&paths.recovery_dir)
        .and_then(|_| fs::write(paths.recovery_reg_path(), reg))
        .and_then(|_| fs::write(paths.recovery_bat_path(), bat))
        .map_err(|e| Win32Error::Core(explorer_core::CoreError::Io(e)))
}

fn strip_verbatim_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\")
        .unwrap_or(raw.as_ref())
        .to_string()
}

fn write_hkcu_text(subkey: &str, name: &str, value: &str, expand: bool) -> Win32Result<()> {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let val = to_wide(value);
    let bytes: &[u8] =
        // SAFETY: `val` is a valid aligned `Vec<u16>`; reinterpreting as bytes matches `REG_SZ`.
        unsafe { std::slice::from_raw_parts(val.as_ptr().cast::<u8>(), val.len() * 2) };

    let mut hkey = HKEY::default();
    // SAFETY: Creates/opens per-user HKCU subkey, writes REG_SZ value, and closes handle.
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .ok()?;
        let write_res = RegSetValueExW(
            hkey,
            if name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(nm.as_ptr())
            },
            0,
            if expand { REG_EXPAND_SZ } else { REG_SZ },
            Some(bytes),
        )
        .ok();
        let _ = RegCloseKey(hkey);
        write_res?;
    }
    Ok(())
}

fn read_hkcu_sz(subkey: &str, name: &str) -> Option<String> {
    read_hkcu_text(subkey, name).ok().flatten().map(|v| v.text)
}

fn read_hkcu_text(subkey: &str, name: &str) -> Win32Result<Option<TextValue>> {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let mut kind = REG_VALUE_TYPE::default();
    let mut byte_len = 0u32;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    // SAFETY: First request only the byte count, then read that many bytes into
    // owned UTF-16 storage. Any type mismatch or concurrent change stops the operation.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            PCWSTR(nm.as_ptr()),
            flags,
            Some(&mut kind),
            None,
            Some(&mut byte_len),
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    status.ok()?;
    let mut buf = vec![0u16; byte_len as usize / 2 + 1];
    byte_len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            PCWSTR(nm.as_ptr()),
            flags,
            Some(&mut kind),
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut byte_len),
        )
        .ok()?;
    }
    Ok(Some(TextValue {
        text: from_wide(&buf),
        expand: kind == REG_EXPAND_SZ,
    }))
}

fn delete_hkcu_value(subkey: &str, name: &str) -> Win32Result<()> {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let mut hkey = HKEY::default();
    // SAFETY: Opens HKCU subkey with `KEY_SET_VALUE`, deletes only `name`, and closes key.
    let open_status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    open_status.ok()?;
    // SAFETY: `hkey` is open and valid.
    let del_status = unsafe {
        RegDeleteValueW(
            hkey,
            if name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(nm.as_ptr())
            },
        )
    };
    // SAFETY: Closes `hkey`.
    let _ = unsafe { RegCloseKey(hkey) };
    if del_status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    del_status.ok()?;
    Ok(())
}
