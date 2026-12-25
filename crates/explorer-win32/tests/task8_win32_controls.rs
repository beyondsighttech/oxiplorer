use std::sync::Arc;
use std::time::Instant;

use explorer_win32::clipboard::{clipboard_copy_files, clipboard_read_files, DropEffect};
use explorer_win32::icons::IconCache;
use explorer_win32::listview::VirtualListView;
use explorer_win32::shell_ops::enumerate_drives;
use explorer_win32::theme::detect_theme;
use explorer_win32::window::{
    create_hidden_message_window, destroy_window, init_common_controls, ComStaGuard,
};

#[test]
#[ignore = "uses the real Windows clipboard, run only on a disposable CI desktop"]
fn test_clipboard_hdrop_roundtrip() {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let _com = ComStaGuard::init().expect("COM STA");
    let owner = create_hidden_message_window("rexplorer_clip_test").expect("hidden hwnd");

    let tmp = tempfile::tempdir().unwrap();
    let paths = vec![
        tmp.path().join("report notes.txt"),
        tmp.path().join("नया.txt"),
    ];
    for path in &paths {
        std::fs::write(path, b"clipboard roundtrip").unwrap();
    }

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

    let mut sel = explorer_core::SelectionSet::new(1_000_000);
    sel.select_all();
    lv.sync_selection_from_set(&sel);
    let count_start = Instant::now();
    let count = lv.selected_count();
    let count_elapsed = count_start.elapsed();
    assert_eq!(count, 1_000_000);
    assert!(
        count_elapsed.as_millis() < 10,
        "selected_count() at 1M rows took {count_elapsed:?} (>= 10ms)"
    );

    destroy_window(parent);
}

#[test]
fn test_windows_shell_op_copy_on_fresh_worker_thread() {
    use explorer_core::FileOpBackend;
    use explorer_win32::shell_ops::WindowsShellOpBackend;
    use windows::Win32::Foundation::HWND;

    let tmp = tempfile::tempdir().expect("tempdir");
    let src_dir = tmp.path().join("src");
    let dst_dir = tmp.path().join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    let src_file = src_dir.join("hello.txt");
    std::fs::write(&src_file, b"hello worker com").unwrap();

    let dst_clone = dst_dir.clone();
    let src_clone = src_file.clone();
    std::thread::spawn(move || {
        // Fresh thread with NO outer ComStaGuard — reproduces ExplorerWindow::spawn_file_op.
        let backend = WindowsShellOpBackend::new(HWND::default());
        backend
            .copy(&[src_clone], &dst_clone)
            .expect("IFileOperation copy on fresh worker thread must succeed");
    })
    .join()
    .expect("worker thread panicked");

    assert!(dst_dir.join("hello.txt").is_file());
}
