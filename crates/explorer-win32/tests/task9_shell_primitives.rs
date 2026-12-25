use explorer_win32::shell_hooks::{primary_monitor_rect, primary_work_area};
use explorer_win32::uwp::{enumerate_start_menu_shortcuts, enumerate_uwp_apps};
use explorer_win32::window::ComStaGuard;

#[test]
fn test_enumerate_apps_finds_entries() {
    let _com = ComStaGuard::init().expect("COM STA");
    let total = enumerate_start_menu_shortcuts().len() + enumerate_uwp_apps().len();
    assert!(total > 0, "expected Start Menu or UWP apps on Windows");
}

#[test]
fn test_primary_monitor_and_work_area_are_valid() {
    let monitor = primary_monitor_rect();
    let work = primary_work_area();
    assert!(monitor.right > monitor.left && monitor.bottom > monitor.top);
    assert!(work.right > work.left && work.bottom > work.top);
}
