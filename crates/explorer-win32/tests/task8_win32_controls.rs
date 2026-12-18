use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use explorer_win32::clipboard::{clipboard_copy_files, clipboard_read_files, DropEffect};
use explorer_win32::icons::IconCache;
use explorer_win32::listview::VirtualListView;
use explorer_win32::shell_ops::enumerate_drives;
use explorer_win32::theme::detect_theme;
use explorer_win32::window::{
    create_hidden_message_window, destroy_window, init_common_controls, ComStaGuard,
};

static CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn test_clipboard_hdrop_roundtrip() {
    let _guard = CLIPBOARD_LOCK.lock().expect("clipboard lock");
    let _com = ComStaGuard::init().expect("COM STA");
    let owner = create_hidden_message_window("rexplorer_clip_test").expect("hidden hwnd");

    let paths = vec![
        PathBuf::from(r"C:\Windows\notepad.exe"),
        PathBuf::from(r"C:\Windows\explorer.exe"),
    ];

    clipboard_copy_files(owner, &paths, DropEffect::Copy).expect("copy files");
    let (read_paths, effect) = clipboard_read_files(owner)
        .expect("read clipboard")
        .expect("clipboard should have HDROP");
    assert_eq!(read_paths, paths);
    assert_eq!(effect, DropEffect::Copy);

    clipboard_copy_files(owner, &paths, DropEffect::Move).expect("cut files");
    let (read_paths_move, effect_move) = clipboard_read_files(owner)
        .expect("read clipboard move")
        .expect("clipboard should have HDROP");
    assert_eq!(read_paths_move, paths);
    assert_eq!(effect_move, DropEffect::Move);

    destroy_window(owner);
}

#[test]
fn test_enumerate_drives_finds_system_drive() {
    let drives = enumerate_drives();
    assert!(!drives.is_empty(), "expected at least one local drive");
    let has_c = drives
        .iter()
        .any(|d| d.root.to_string_lossy().eq_ignore_ascii_case(r"C:\") && d.total_bytes > 0);
    assert!(has_c, "expected C:\\ with non-zero total_bytes: {drives:?}");
}

#[test]
fn test_virtual_listview_accepts_1m_items_instantly() {
    let _com = ComStaGuard::init().expect("COM STA");
    init_common_controls();
    let parent = create_hidden_message_window("rexplorer_lv_test").expect("hidden parent");
    let theme = detect_theme();
    let icons = IconCache::new(Arc::new(|_| {})).expect("IconCache");

    let lv = VirtualListView::create(parent, 1001, &theme, &icons).expect("VirtualListView");
    let start = Instant::now();
    lv.set_item_count(1_000_000);
    let elapsed = start.elapsed();

    assert_eq!(lv.item_count(), 1_000_000);
    assert!(
        elapsed.as_millis() < 10,
        "LVM_SETITEMCOUNT(1_000_000) took {elapsed:?} (>= 10ms)"
    );

    destroy_window(parent);
}
