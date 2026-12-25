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
        let backend = WindowsShellOpBackend::silent();
        backend
            .copy(&[src_clone], &dst_clone)
            .expect("IFileOperation copy on fresh worker thread must succeed");
    })
    .join()
    .expect("worker thread panicked");

    assert!(dst_dir.join("hello.txt").is_file());
}

fn run_on_worker(work: impl FnOnce() + Send + 'static) {
    std::thread::spawn(work)
        .join()
        .expect("worker thread panicked");
}

#[test]
fn copying_into_the_same_folder_makes_a_renamed_duplicate() {
    use explorer_core::{FileOpBackend, UndoRecord};
    use explorer_win32::shell_ops::WindowsShellOpBackend;

    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("notes.txt");
    std::fs::write(&file, b"text").unwrap();
    let folder = tmp.path().to_path_buf();
    run_on_worker(move || {
        let done = WindowsShellOpBackend::silent()
            .copy(std::slice::from_ref(&file), &folder)
            .unwrap();
        assert_eq!((done.completed, done.cancelled), (1, false));
        let Some(UndoRecord::Created(created)) = done.record else {
            panic!("the duplicate must be undoable")
        };
        assert_eq!(created.len(), 1);
        assert_ne!(created[0], file);
        assert_eq!(created[0].extension(), file.extension());
        assert_eq!(std::fs::read(&created[0]).unwrap(), b"text");
        assert!(file.is_file());
    });
}

#[test]
fn moving_a_folder_records_only_the_folder_and_can_be_reverted() {
    use explorer_core::{FileOpBackend, UndoRecord};
    use explorer_win32::shell_ops::WindowsShellOpBackend;

    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("album");
    let dest = tmp.path().join("dest");
    std::fs::create_dir_all(source.join("inner")).unwrap();
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(source.join("inner").join("a.txt"), b"a").unwrap();
    std::fs::write(source.join("b.txt"), b"b").unwrap();
    run_on_worker(move || {
        let backend = WindowsShellOpBackend::silent();
        let done = backend
            .move_items(std::slice::from_ref(&source), &dest)
            .unwrap();
        let record = done.record.unwrap();
        assert_eq!(
            record,
            UndoRecord::Move {
                items: vec![(source.clone(), dest.join("album"))]
            }
        );
        let reverted = record.revert(&backend);
        assert_eq!(reverted.outcome.unwrap(), 1);
        assert!(reverted.inverse.is_some() && reverted.remaining.is_none());
        assert!(source.join("inner").join("a.txt").is_file());
        assert!(!dest.join("album").exists());
    });
}

#[test]
fn copying_a_folder_is_undone_as_one_item() {
    use explorer_core::{FileOpBackend, UndoRecord};
    use explorer_win32::shell_ops::WindowsShellOpBackend;

    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("album");
    let dest = tmp.path().join("dest");
    std::fs::create_dir_all(source.join("inner")).unwrap();
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(source.join("inner").join("a.txt"), b"a").unwrap();
    run_on_worker(move || {
        let done = WindowsShellOpBackend::silent()
            .copy(&[source], &dest)
            .unwrap();
        assert_eq!(
            done.record,
            Some(UndoRecord::Created(vec![dest.join("album")]))
        );
    });
}

#[test]
fn a_cancelled_copy_reports_it_and_leaves_nothing_behind() {
    use explorer_core::{FileOpBackend, FileOpError};
    use explorer_win32::shell_ops::WindowsShellOpBackend;

    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("a.txt");
    let dest = tmp.path().join("dest");
    std::fs::write(&source, b"a").unwrap();
    std::fs::create_dir(&dest).unwrap();
    run_on_worker(move || {
        let backend = WindowsShellOpBackend::silent();
        backend
            .cancel_flag()
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let outcome = backend.copy(std::slice::from_ref(&source), &dest);
        assert!(
            matches!(outcome, Err(FileOpError::Cancelled)),
            "{outcome:?}"
        );
        assert!(!dest.join("a.txt").exists());
    });
}

#[test]
#[ignore = "opens a real Windows dialog, plays sounds and copies a large file"]
fn replacing_still_asks_and_a_long_copy_can_be_stopped_without_a_progress_window() {
    use explorer_core::{FileOpBackend, FileOpError};
    use explorer_win32::shell_ops::WindowsShellOpBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        PostMessageW, WM_CLOSE,
    };

    unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<(isize, String)>) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let (mut class, mut title) = ([0u16; 128], [0u16; 256]);
            let c = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
            let t = unsafe { GetWindowTextW(hwnd, &mut title) } as usize;
            out.push((
                hwnd.0 as isize,
                format!(
                    "{} / {}",
                    String::from_utf16_lossy(&class[..c]),
                    String::from_utf16_lossy(&title[..t])
                ),
            ));
        }
        BOOL(1)
    }

    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let watcher = {
        let (stop, seen) = (Arc::clone(&stop), Arc::clone(&seen));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let mut windows: Vec<(isize, String)> = Vec::new();
                let _ =
                    unsafe { EnumWindows(Some(collect), LPARAM(&mut windows as *mut _ as isize)) };
                for (hwnd, label) in windows {
                    seen.lock().unwrap().push(label);
                    let _ = unsafe {
                        PostMessageW(HWND(hwnd as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0))
                    };
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })
    };

    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("a.txt");
    let dest = tmp.path().join("dest");
    std::fs::write(&source, b"new").unwrap();
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("a.txt"), b"old").unwrap();
    let big = tmp.path().join("big.bin");
    let block = vec![7u8; 1 << 20];
    let mut file = std::fs::File::create(&big).unwrap();
    for _ in 0..3072 {
        std::io::Write::write_all(&mut file, &block).unwrap();
    }
    drop(file);

    let labels = Arc::clone(&seen);
    run_on_worker(move || {
        let backend = WindowsShellOpBackend::default();
        let outcome = backend.copy(std::slice::from_ref(&source), &dest);
        println!(
            "conflict: {outcome:?}, windows: {:?}",
            labels.lock().unwrap()
        );
        assert!(
            matches!(outcome, Err(FileOpError::Cancelled)),
            "{outcome:?}"
        );
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"old");
        assert!(!labels.lock().unwrap().is_empty(), "nothing was asked");
        labels.lock().unwrap().clear();

        let backend = WindowsShellOpBackend::default();
        let cancel = backend.cancel_flag();
        let started = std::time::Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            cancel.store(true, Ordering::Relaxed);
        });
        let outcome = backend.copy(std::slice::from_ref(&big), &dest);
        println!("stopped: {outcome:?} after {:?}", started.elapsed());
        assert!(
            matches!(outcome, Err(FileOpError::Cancelled)),
            "{outcome:?}"
        );
        assert!(!dest.join("big.bin").exists());
        assert!(labels.lock().unwrap().is_empty(), "a window appeared");
    });
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap();
}
