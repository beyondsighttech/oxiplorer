use std::time::{SystemTime, UNIX_EPOCH};

use explorer_win32::logon::collect_startup_items_from_subkey;
use explorer_win32::sensors::SystemSensors;
use explorer_win32::uwp::{enumerate_start_menu_shortcuts, enumerate_uwp_apps};
use explorer_win32::wallpaper::enumerate_monitors;
use explorer_win32::window::{to_wide, ComStaGuard};
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_WRITE, REG_BINARY, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ,
};

struct RegCleanupGuard {
    root_subkey: String,
}

impl Drop for RegCleanupGuard {
    fn drop(&mut self) {
        let wide = to_wide(&self.root_subkey);
        // SAFETY: Deletes only our isolated test subkey under `HKCU\Software\rust-explorer-test`.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
    }
}

fn write_reg_string(
    subkey: &str,
    name: &str,
    value: &str,
    val_type: windows::Win32::System::Registry::REG_VALUE_TYPE,
) {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let val = to_wide(value);
    // SAFETY: `val` is a valid UTF-16 Vec<u16>; viewing its byte representation is sound.
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(val.as_ptr().cast::<u8>(), val.len() * 2) };
    let mut hkey = HKEY::default();
    // SAFETY: Creates/opens isolated test subkey and writes string value, closing handle below.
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
        RegSetValueExW(hkey, PCWSTR(nm.as_ptr()), 0, val_type, Some(bytes))
            .ok()
            .expect("RegSetValueExW");
        let _ = RegCloseKey(hkey);
    }
}

fn write_reg_sz(subkey: &str, name: &str, value: &str) {
    write_reg_string(subkey, name, value, REG_SZ);
}

fn write_reg_binary(subkey: &str, name: &str, data: &[u8]) {
    let sk = to_wide(subkey);
    let nm = to_wide(name);
    let mut hkey = HKEY::default();
    // SAFETY: Creates/opens isolated test subkey and writes REG_BINARY value, closing handle below.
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
        RegSetValueExW(hkey, PCWSTR(nm.as_ptr()), 0, REG_BINARY, Some(data))
            .ok()
            .expect("RegSetValueExW");
        let _ = RegCloseKey(hkey);
    }
}

#[test]
fn test_enumerate_apps_finds_entries() {
    let _com = ComStaGuard::init().expect("COM STA");
    let total = enumerate_start_menu_shortcuts().len() + enumerate_uwp_apps().len();
    assert!(total > 0, "expected Start Menu or UWP apps on Windows");
}

#[test]
fn test_system_sensors_snapshot_non_empty_layout() {
    let _com = ComStaGuard::init().expect("COM STA");
    let sensors = SystemSensors::new();
    let snap = sensors.snapshot();
    assert!(
        !snap.keyboard_layout.is_empty(),
        "expected non-empty keyboard layout"
    );
}

#[test]
fn test_enumerate_monitors_has_primary() {
    let monitors = enumerate_monitors();
    assert!(!monitors.is_empty(), "expected at least one monitor");
    assert!(
        monitors.iter().any(|m| m.is_primary),
        "expected a primary monitor in {monitors:?}"
    );
}

#[test]
fn test_collect_startup_items_respects_startup_approved() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = format!(
        r"Software\rust-explorer-test\task9-{}-{nanos}",
        std::process::id()
    );
    let _cleanup = RegCleanupGuard {
        root_subkey: base.clone(),
    };

    let run_key = format!(r"{base}\Run");
    let approved_key = format!(r"{base}\StartupApproved");

    write_reg_sz(&run_key, "EnabledApp", r"C:\Windows\notepad.exe");
    write_reg_sz(&run_key, "DisabledApp", r"C:\Windows\calc.exe");
    write_reg_string(
        &run_key,
        "ExpandedApp",
        r"%SystemRoot%\notepad.exe",
        REG_EXPAND_SZ,
    );

    let mut approved_bytes = [0u8; 12];
    approved_bytes[0] = 0x02; // Enabled
    write_reg_binary(&approved_key, "EnabledApp", &approved_bytes);

    let mut disabled_bytes = [0u8; 12];
    disabled_bytes[0] = 0x03; // Disabled
    write_reg_binary(&approved_key, "DisabledApp", &disabled_bytes);

    let items = collect_startup_items_from_subkey(true, &run_key, &approved_key);
    assert_eq!(items.len(), 2, "expected 2 approved items: {items:?}");
    let enabled = items
        .iter()
        .find(|i| i.name == "EnabledApp")
        .expect("EnabledApp");
    assert_eq!(enabled.command, r"C:\Windows\notepad.exe");
    let expanded = items
        .iter()
        .find(|i| i.name == "ExpandedApp")
        .expect("ExpandedApp");
    assert!(
        !expanded.command.contains("%SystemRoot%")
            && expanded
                .command
                .to_ascii_lowercase()
                .ends_with("notepad.exe"),
        "expected REG_EXPAND_SZ to expand %SystemRoot%, got {:?}",
        expanded.command
    );
}
