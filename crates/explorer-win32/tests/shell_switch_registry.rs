use std::ffi::c_void;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use explorer_win32::shell_switch::{
    install_shell, query_shell_status, set_default_explorer, uninstall_shell,
    unset_default_explorer, ShellRegistryPaths,
};
use explorer_win32::window::{from_wide, to_wide};
use tempfile::tempdir;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};

struct RegCleanupGuard {
    root_subkey: String,
}

impl Drop for RegCleanupGuard {
    fn drop(&mut self) {
        let wide = to_wide(&self.root_subkey);
        // SAFETY: Removes only our isolated test tree under `HKCU\Software\rust-explorer-test`.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
    }
}

fn write_sz(subkey: &str, name: &str, value: &str) {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let val = to_wide(value);
    // SAFETY: `val` is a valid UTF-16 slice; viewing its byte representation is sound.
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(val.as_ptr().cast::<u8>(), val.len() * 2) };
    let mut hkey = HKEY::default();
    // SAFETY: Writes a REG_SZ value to isolated test registry key and closes handle.
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .expect("RegCreateKeyExW");
        RegSetValueExW(hkey, PCWSTR(nm.as_ptr()), 0, REG_SZ, Some(bytes))
            .ok()
            .expect("RegSetValueExW");
        let _ = RegCloseKey(hkey);
    }
}

fn read_sz(subkey: &str, name: &str) -> Option<String> {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let mut buf = [0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: Read-only HKCU registry query into stack buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            PCWSTR(nm.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut len),
        )
    };
    status.is_ok().then(|| from_wide(&buf))
}

#[test]
fn test_shell_switcher_isolated_registry_roundtrip_and_rollback() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = format!(
        r"Software\rust-explorer-test\task10-{}-{nanos}",
        std::process::id()
    );
    let _cleanup = RegCleanupGuard {
        root_subkey: root.clone(),
    };

    let tmp_recovery = tempdir().expect("temp recovery dir");
    let paths = ShellRegistryPaths {
        winlogon_subkey: format!(r"{root}\Winlogon"),
        classes_prefix: format!(r"{root}\Classes"),
        recovery_dir: tmp_recovery.path().to_path_buf(),
    };

    // Pre-seed unrelated Winlogon value to ensure rollback never wipes sibling keys/values.
    write_sz(&paths.winlogon_subkey, "KeepMe", "1");

    // Non-existent exe must be rejected without mutating registry or writing scripts.
    let missing_exe = tmp_recovery.path().join("does-not-exist-rexplorer.exe");
    assert!(install_shell(&paths, &missing_exe).is_err());
    let status_before = query_shell_status(&paths).expect("query before");
    assert!(!status_before.is_rexplorer_shell);
    assert!(!status_before.is_default_explorer);

    // Valid exe installs HKCU Shell + generates recovery scripts.
    let current_exe = std::env::current_exe().expect("current_exe");
    let installed = install_shell(&paths, &current_exe).expect("install_shell");
    assert!(installed.is_rexplorer_shell);
    assert!(!installed.is_default_explorer);
    assert!(installed.recovery_bat.is_file());
    assert!(installed.recovery_reg.is_file());

    let bat_text = fs::read_to_string(&installed.recovery_bat).expect("read .bat");
    let reg_text = fs::read_to_string(&installed.recovery_reg).expect("read .reg");
    assert!(bat_text.contains(r#"reg.exe" import "%~dp0restore-windows-explorer.reg""#));
    assert!(bat_text.contains("explorer.exe"));
    assert!(reg_text.contains("Winlogon"));
    assert!(reg_text.contains(r#""Shell"=-"#));

    let queried = query_shell_status(&paths).expect("query installed");
    assert!(queried.is_rexplorer_shell);
    assert!(queried
        .shell_value
        .as_deref()
        .is_some_and(|v| v.contains("--shell")));

    // Opt-in default explorer folder/directory/drive + Win+E CLSID registration.
    set_default_explorer(&paths, &current_exe).expect("set_default_explorer");
    let with_default = query_shell_status(&paths).expect("query with default");
    assert!(with_default.is_default_explorer);
    assert_eq!(
        read_sz(
            &format!(r"{}\Folder\shell\open\command", paths.classes_prefix),
            "DelegateExecute"
        )
        .as_deref(),
        Some(""),
        "Folder\\shell\\open\\command must clear DelegateExecute to shadow HKLM"
    );
    assert_eq!(
        read_sz(
            &format!(
                r"{}\CLSID\{{52205fd8-5dfb-447d-801a-d0b52f2e83e1}}\shell\opennewwindow\command",
                paths.classes_prefix
            ),
            "DelegateExecute"
        )
        .as_deref(),
        Some(""),
        "Win+E CLSID handler must clear DelegateExecute"
    );

    // Also test non-existent exe refusal for set_default_explorer.
    assert!(set_default_explorer(&paths, Path::new(r"Z:\nonexistent\rexplorer.exe")).is_err());

    // Clean rollback must clear both overrides AND leave unrelated "KeepMe" untouched.
    uninstall_shell(&paths).expect("uninstall_shell");
    unset_default_explorer(&paths).expect("unset_default_explorer");
    let after = query_shell_status(&paths).expect("query after rollback");
    assert!(!after.is_rexplorer_shell);
    assert!(!after.is_default_explorer);
    assert_eq!(
        read_sz(
            &format!(
                r"{}\CLSID\{{52205fd8-5dfb-447d-801a-d0b52f2e83e1}}\shell\opennewwindow\command",
                paths.classes_prefix
            ),
            "DelegateExecute"
        ),
        None,
        "Win+E CLSID override must be removed on rollback"
    );
    assert_eq!(after.shell_value, None);
    assert_eq!(
        read_sz(&paths.winlogon_subkey, "KeepMe").as_deref(),
        Some("1"),
        "unrelated Winlogon value must survive uninstall_shell"
    );
}

#[test]
fn rollback_preserves_other_shells_sibling_verbs_and_later_handler_changes() {
    let root = format!(
        r"Software\rust-explorer-test\managed-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let _cleanup = RegCleanupGuard {
        root_subkey: root.clone(),
    };
    let tmp = tempdir().unwrap();
    let paths = ShellRegistryPaths {
        winlogon_subkey: format!(r"{root}\Winlogon"),
        classes_prefix: format!(r"{root}\Classes"),
        recovery_dir: tmp.path().to_path_buf(),
    };
    let before = r#""C:\Other Manager\other.exe" --shell"#;
    let prior = r#""C:\Other Manager\other.exe" "%1""#;
    let dir = format!(r"{}\Directory\shell", paths.classes_prefix);
    let key = format!(r"{dir}\open\command");
    let sibling = format!(r"{dir}\open\custom");
    let after = r#""C:\Changed\later.exe" "%1""#;
    let folder_key = format!(r"{}\Folder\shell\open\command", paths.classes_prefix);
    let exe = std::env::current_exe().unwrap();

    write_sz(&paths.winlogon_subkey, "Shell", before);
    write_sz(&dir, "", "browse");
    write_sz(&key, "", prior);
    write_sz(&key, "DelegateExecute", "delegate");
    write_sz(&sibling, "", "unrelated");
    write_sz(&key, "KeepMe", "keep");
    assert!(!query_shell_status(&paths).unwrap().is_rexplorer_shell);
    uninstall_shell(&paths).unwrap();
    unset_default_explorer(&paths).unwrap();
    assert_eq!(
        read_sz(&paths.winlogon_subkey, "Shell").as_deref(),
        Some(before)
    );
    for _ in 0..2 {
        install_shell(&paths, &exe).unwrap();
        set_default_explorer(&paths, &exe).unwrap();
    }
    let reg = fs::read_to_string(paths.recovery_reg_path()).unwrap();
    let bat = fs::read_to_string(paths.recovery_bat_path()).unwrap();
    assert!(!reg.contains("[-HKEY_CURRENT_USER"));
    assert!(!bat.contains("reg delete"));
    write_sz(&folder_key, "", after);
    assert!(!query_shell_status(&paths).unwrap().is_default_explorer);
    for _ in 0..2 {
        uninstall_shell(&paths).unwrap();
        unset_default_explorer(&paths).unwrap();
    }
    assert_eq!(
        read_sz(&paths.winlogon_subkey, "Shell").as_deref(),
        Some(before)
    );
    assert_eq!(read_sz(&dir, "").as_deref(), Some("browse"));
    assert_eq!(read_sz(&key, "").as_deref(), Some(prior));
    assert_eq!(
        read_sz(&key, "DelegateExecute").as_deref(),
        Some("delegate")
    );
    assert_eq!(read_sz(&key, "KeepMe").as_deref(), Some("keep"));
    assert_eq!(read_sz(&sibling, "").as_deref(), Some("unrelated"));
    assert_eq!(read_sz(&folder_key, "").as_deref(), Some(after));
    install_shell(&paths, &exe).unwrap();
    write_sz(&paths.winlogon_subkey, "Shell", "later.exe");
    uninstall_shell(&paths).unwrap();
    assert_eq!(
        read_sz(&paths.winlogon_subkey, "Shell").as_deref(),
        Some("later.exe")
    );
}

#[test]
fn legacy_rollback_targets_exact_executable_names_and_only_known_values() {
    let root = format!(
        r"Software\rust-explorer-test\legacy-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let _cleanup = RegCleanupGuard {
        root_subkey: root.clone(),
    };
    let tmp = tempdir().unwrap();
    let paths = ShellRegistryPaths {
        winlogon_subkey: format!(r"{root}\Winlogon"),
        classes_prefix: format!(r"{root}\Classes"),
        recovery_dir: tmp.path().to_path_buf(),
    };
    let cmd = format!(r"{}\Drive\shell\open\command", paths.classes_prefix);
    let other = format!(r"{}\Folder\shell\open\command", paths.classes_prefix);
    write_sz(
        &paths.winlogon_subkey,
        "Shell",
        r#""C:\Apps\OxiPlorer.exe" --shell"#,
    );
    write_sz(&cmd, "", r#""C:\Apps\OxiPlorer.exe" "%1""#);
    write_sz(&cmd, "OxiPlorerManaged", "1");
    write_sz(&cmd, "DelegateExecute", "");
    write_sz(&cmd, "KeepMe", "custom");
    let changed = r#""C:\oxiplorer\Other.exe" "%1""#;
    write_sz(&other, "", changed);
    write_sz(&other, "OxiPlorerManaged", "1");
    write_sz(&other, "DelegateExecute", "other");
    uninstall_shell(&paths).unwrap();
    unset_default_explorer(&paths).unwrap();
    assert_eq!(read_sz(&paths.winlogon_subkey, "Shell"), None);
    assert_eq!(read_sz(&cmd, ""), None);
    assert_eq!(read_sz(&cmd, "DelegateExecute"), None);
    assert_eq!(read_sz(&cmd, "KeepMe").as_deref(), Some("custom"));
    assert_eq!(read_sz(&other, "").as_deref(), Some(changed));
    assert_eq!(read_sz(&other, "DelegateExecute").as_deref(), Some("other"));
}
