//! Keep open file managers, shell and preview in sync across processes.
//! Broadcast only an invalidation. Each process reads its own local configuration.

use explorer_core::AppConfig;
use explorer_win32::uia::UiaAnnouncer;
use std::sync::OnceLock;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, RegisterWindowMessageW, HWND_BROADCAST,
};

fn change_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: This static message name is shared by every OxiPlorer window.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("OxiPlorer.SettingsChanged.v1")) })
}

pub fn changed(msg: u32) -> bool {
    msg >= 0xc000 && msg == change_message()
}

pub fn save(owner: HWND, cfg: &AppConfig) -> bool {
    if let Err(err) = cfg.save(&AppConfig::default_config_path()) {
        UiaAnnouncer::announce(owner, &format!("Could not save settings. {err}"));
        return false;
    }
    let msg = change_message();
    if msg != 0 {
        // SAFETY: A registered, asynchronous notification with no payload or pointers.
        let _ = unsafe { PostMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0)) };
    }
    true
}

/// A separate timestamp avoids overwriting settings that changed during the network check.
pub fn reserve_daily_update_check(config_path: &std::path::Path) -> bool {
    let marker = config_path.with_file_name("last-update-check");
    let recent = marker
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age.as_secs() < 86_400);
    !recent && std::fs::write(marker, []).is_ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn background_check_is_throttled_and_does_not_modify_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "untouched").unwrap();
        assert!(super::reserve_daily_update_check(&path));
        assert!(!super::reserve_daily_update_check(&path));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "untouched");
    }
}
