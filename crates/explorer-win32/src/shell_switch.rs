//! Safe per-user (`HKCU`) Windows Shell switcher, opt-in default folder handler, and
//! automatic one-click recovery script generator (`restore-windows-explorer.bat` / `.reg`).

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::shell_ops::shell_execute;
use crate::window::{from_wide, to_wide};
use crate::{Win32Error, Win32Result};

const FOLDER_CLASSES: [&str; 3] = ["Folder", "Directory", "Drive"];
const WIN_E_CLSID: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const MANAGED_MARKER: &str = "OxiPlorerManaged";

/// Parameterized HKCU registry paths and recovery directory (allows full isolated testing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellRegistryPaths {
    /// HKCU subkey holding the per-user `Shell` value.
    pub winlogon_subkey: String,
    /// HKCU prefix holding per-user shell class overrides (`Folder`, `Directory`, `Drive`).
    pub classes_prefix: String,
    /// Directory where `restore-windows-explorer.bat` and `.reg` are written.
    pub recovery_dir: PathBuf,
}

impl ShellRegistryPaths {
    /// Production HKCU paths (`Winlogon`, `Software\Classes`, `%LOCALAPPDATA%\oxiplorer`).
    #[must_use]
    pub fn production_defaults() -> Self {
        let recovery_dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("oxiplorer");
        Self {
            winlogon_subkey: r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon".to_string(),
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

/// Snapshot of per-user shell and default file explorer registration status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSwitchStatus {
    /// Current `HKCU\...\Winlogon\Shell` string, if present.
    pub shell_value: Option<String>,
    /// `true` when `HKCU\...\Winlogon\Shell` is configured to launch `rexplorer --shell`.
    pub is_rexplorer_shell: bool,
    /// `true` when `Folder`, `Directory`, and `Drive` open handlers are registered to `rexplorer`.
    pub is_default_explorer: bool,
    /// Path to `restore-windows-explorer.bat`.
    pub recovery_bat: PathBuf,
    /// Path to `restore-windows-explorer.reg`.
    pub recovery_reg: PathBuf,
}

/// Writes recovery scripts BEFORE mutating HKCU `Winlogon\Shell` to `"<exe_path>" --shell`.
pub fn install_shell(
    paths: &ShellRegistryPaths,
    exe_path: &Path,
) -> Win32Result<ShellSwitchStatus> {
    if !exe_path.is_file() {
        return Err(Win32Error::InvalidInput(format!(
            "executable does not exist: {}",
            exe_path.display()
        )));
    }
    write_recovery_scripts(paths)?;

    let canonical = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf());
    let cleaned = strip_verbatim_prefix(&canonical);
    let shell_cmd = format!("\"{cleaned}\" --shell");
    write_hkcu_sz(&paths.winlogon_subkey, "Shell", &shell_cmd)?;

    query_shell_status(paths)
}

/// Removes ONLY the per-user `Shell` value from `winlogon_subkey`, leaving all other values intact.
pub fn uninstall_shell(paths: &ShellRegistryPaths) -> Win32Result<()> {
    delete_hkcu_value(&paths.winlogon_subkey, "Shell")
}

/// Registers `OxiPlorer` as the per-user default handler for `Folder`, `Directory`, `Drive`,
/// and `Win+E` (`CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}`), overriding Windows 11's
/// `DelegateExecute` COM hook cleanly inside `HKCU` only.
pub fn set_default_explorer(paths: &ShellRegistryPaths, exe_path: &Path) -> Win32Result<()> {
    if !exe_path.is_file() {
        return Err(Win32Error::InvalidInput(format!(
            "executable does not exist: {}",
            exe_path.display()
        )));
    }
    write_recovery_scripts(paths)?;

    let canonical = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf());
    let cleaned = strip_verbatim_prefix(&canonical);
    let open_path_cmd = format!("\"{cleaned}\" \"%1\"");
    let launch_cmd = format!("\"{cleaned}\"");

    for class in FOLDER_CLASSES {
        // Override HKLM's `shell\(default) = "none"` on Directory/Drive so our `open` verb runs.
        let shell_key = format!(r"{}\{class}\shell", paths.classes_prefix);
        write_hkcu_sz(&shell_key, "", "open")?;
        write_hkcu_sz(&shell_key, MANAGED_MARKER, "1")?;

        let open_cmd_key = format!(r"{}\{class}\shell\open\command", paths.classes_prefix);
        write_hkcu_sz(&open_cmd_key, "", &open_path_cmd)?;
        // Empty `DelegateExecute` shadows HKLM's `{11dbb47c-...}` so Windows runs `(default)` instead of explorer.exe.
        write_hkcu_sz(&open_cmd_key, "DelegateExecute", "")?;
        write_hkcu_sz(&open_cmd_key, MANAGED_MARKER, "1")?;
    }

    // Override `Win+E` and Taskbar File Explorer launch handler (`CLSID\{52205fd8-...}`).
    let win_e_cmd_key = format!(
        r"{}\{WIN_E_CLSID}\shell\opennewwindow\command",
        paths.classes_prefix
    );
    write_hkcu_sz(&win_e_cmd_key, "", &launch_cmd)?;
    write_hkcu_sz(&win_e_cmd_key, "DelegateExecute", "")?;
    write_hkcu_sz(&win_e_cmd_key, MANAGED_MARKER, "1")?;

    // Notify Windows Shell of association changes immediately (only for real production classes).
    if paths
        .classes_prefix
        .eq_ignore_ascii_case(r"Software\Classes")
    {
        // SAFETY: Standard Win32 shell association change broadcast.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
    Ok(())
}

/// Removes ONLY `OxiPlorer`-managed `Folder`, `Directory`, `Drive`, and `Win+E` HKCU overrides.
pub fn unset_default_explorer(paths: &ShellRegistryPaths) -> Win32Result<()> {
    for class in FOLDER_CLASSES {
        let open_cmd_key = format!(r"{}\{class}\shell\open\command", paths.classes_prefix);
        let is_ours = read_hkcu_sz(&open_cmd_key, MANAGED_MARKER).as_deref() == Some("1")
            || read_hkcu_sz(&open_cmd_key, "").as_deref().is_some_and(|v| {
                let lower = v.to_ascii_lowercase();
                lower.contains("oxiplorer") || lower.contains("rexplorer")
            });
        if is_ours {
            let open_key = format!(r"{}\{class}\shell\open", paths.classes_prefix);
            delete_hkcu_tree(&open_key)?;
        }
        let shell_key = format!(r"{}\{class}\shell", paths.classes_prefix);
        if read_hkcu_sz(&shell_key, MANAGED_MARKER).as_deref() == Some("1") {
            let _ = delete_hkcu_value(&shell_key, "");
            let _ = delete_hkcu_value(&shell_key, MANAGED_MARKER);
        }
    }

    let win_e_cmd_key = format!(
        r"{}\{WIN_E_CLSID}\shell\opennewwindow\command",
        paths.classes_prefix
    );
    let win_e_ours = read_hkcu_sz(&win_e_cmd_key, MANAGED_MARKER).as_deref() == Some("1")
        || read_hkcu_sz(&win_e_cmd_key, "")
            .as_deref()
            .is_some_and(|v| {
                let lower = v.to_ascii_lowercase();
                lower.contains("oxiplorer") || lower.contains("rexplorer")
            });
    if win_e_ours {
        let win_e_root = format!(r"{}\{WIN_E_CLSID}", paths.classes_prefix);
        delete_hkcu_tree(&win_e_root)?;
    }

    if paths
        .classes_prefix
        .eq_ignore_ascii_case(r"Software\Classes")
    {
        // SAFETY: Standard Win32 shell association change broadcast.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
    Ok(())
}

/// Queries current per-user shell and default file explorer status.
pub fn query_shell_status(paths: &ShellRegistryPaths) -> Win32Result<ShellSwitchStatus> {
    let shell_value = read_hkcu_sz(&paths.winlogon_subkey, "Shell");
    let is_rexplorer_shell = shell_value
        .as_deref()
        .is_some_and(|v| v.contains("--shell"));

    let is_default_explorer = FOLDER_CLASSES.iter().all(|class| {
        let open_cmd_key = format!(r"{}\{class}\shell\open\command", paths.classes_prefix);
        read_hkcu_sz(&open_cmd_key, MANAGED_MARKER).as_deref() == Some("1")
            || read_hkcu_sz(&open_cmd_key, "").as_deref().is_some_and(|v| {
                let lower = v.to_ascii_lowercase();
                lower.contains("oxiplorer") || lower.contains("rexplorer")
            })
    });

    Ok(ShellSwitchStatus {
        shell_value,
        is_rexplorer_shell,
        is_default_explorer,
        recovery_bat: paths.recovery_bat_path(),
        recovery_reg: paths.recovery_reg_path(),
    })
}

/// Immediately restores Windows stock `explorer.exe` shell and folder handlers and launches it.
pub fn restore_windows_shell(paths: &ShellRegistryPaths) -> Win32Result<()> {
    uninstall_shell(paths)?;
    unset_default_explorer(paths)?;
    shell_execute(
        HWND::default(),
        Path::new(r"C:\Windows\explorer.exe"),
        None,
        None,
    )
}

fn write_recovery_scripts(paths: &ShellRegistryPaths) -> Win32Result<()> {
    fs::create_dir_all(&paths.recovery_dir)
        .map_err(|e| Win32Error::Core(explorer_core::CoreError::Io(e)))?;

    let winlogon_full = format!(r"HKCU\{}", paths.winlogon_subkey);
    let bat = format!(
        "@echo off\r\n\
         echo Restoring standard Windows Explorer shell...\r\n\
         reg delete \"{winlogon_full}\" /v Shell /f >nul 2>&1\r\n\
         reg delete \"HKCU\\{}\\Folder\\shell\\open\" /f >nul 2>&1\r\n\
         reg delete \"HKCU\\{}\\Folder\\shell\" /ve /f >nul 2>&1\r\n\
         reg delete \"HKCU\\{}\\Directory\\shell\\open\" /f >nul 2>&1\r\n\
         reg delete \"HKCU\\{}\\Directory\\shell\" /ve /f >nul 2>&1\r\n\
         reg delete \"HKCU\\{}\\Drive\\shell\\open\" /f >nul 2>&1\r\n\
         reg delete \"HKCU\\{}\\Drive\\shell\" /ve /f >nul 2>&1\r\n\
         reg delete \"HKCU\\{}\\{WIN_E_CLSID}\" /f >nul 2>&1\r\n\
         start \"\" \"C:\\Windows\\explorer.exe\"\r\n\
         echo Done. Windows Explorer restored.\r\n",
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix
    );

    let reg = format!(
        "Windows Registry Editor Version 5.00\r\n\r\n\
         [HKEY_CURRENT_USER\\{}]\r\n\
         \"Shell\"=-\r\n\r\n\
         [-HKEY_CURRENT_USER\\{}\\Folder\\shell\\open]\r\n\
         [-HKEY_CURRENT_USER\\{}\\Directory\\shell\\open]\r\n\
         [-HKEY_CURRENT_USER\\{}\\Drive\\shell\\open]\r\n\
         [-HKEY_CURRENT_USER\\{}\\{WIN_E_CLSID}]\r\n\
         [HKEY_CURRENT_USER\\{}\\Folder\\shell]\r\n\
         @=-\r\n\
         [HKEY_CURRENT_USER\\{}\\Directory\\shell]\r\n\
         @=-\r\n\
         [HKEY_CURRENT_USER\\{}\\Drive\\shell]\r\n\
         @=-\r\n",
        paths.winlogon_subkey,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix,
        paths.classes_prefix
    );

    fs::write(paths.recovery_bat_path(), bat)
        .map_err(|e| Win32Error::Core(explorer_core::CoreError::Io(e)))?;
    fs::write(paths.recovery_reg_path(), reg)
        .map_err(|e| Win32Error::Core(explorer_core::CoreError::Io(e)))?;
    Ok(())
}

fn strip_verbatim_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\")
        .unwrap_or(raw.as_ref())
        .to_string()
}

fn write_hkcu_sz(subkey: &str, name: &str, value: &str) -> Win32Result<()> {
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
            REG_SZ,
            Some(bytes),
        )
        .ok();
        let _ = RegCloseKey(hkey);
        write_res?;
    }
    Ok(())
}

fn read_hkcu_sz(subkey: &str, name: &str) -> Option<String> {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let mut buf = [0u16; 1024];
    let mut byte_len = (buf.len() * 2) as u32;
    // SAFETY: Read-only HKCU registry string query into stack UTF-16 buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            if name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(nm.as_ptr())
            },
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut byte_len),
        )
    };
    status.is_ok().then(|| from_wide(&buf))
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

fn delete_hkcu_tree(subkey: &str) -> Win32Result<()> {
    let sk = to_wide(subkey);
    // SAFETY: Deletes only our owned HKCU `shell\open` subtree.
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sk.as_ptr())) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    status.ok()?;
    Ok(())
}
