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
    assert!(bat_text.contains("Winlogon"));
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
