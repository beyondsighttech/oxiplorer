//! Integration and disk stress tests for `fs_enum`, `watcher`, and `search`.

use std::collections::HashSet;
use std::fs::{self, File};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded};
use explorer_core::fs_enum::{
    spawn_directory_enum, to_extended_path, EnumEntry, EnumEvent, GenerationCounter,
};
use explorer_core::search::{spawn_recursive_search, SearchEvent, SearchHit};
use explorer_core::watcher::{DirectoryWatcher, WatchEvent};
use explorer_core::{FilterQuery, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN};
use rayon::prelude::*;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_FLAGS_AND_ATTRIBUTES};

/// Helper to set Win32 attributes (e.g. `FILE_ATTRIBUTE_HIDDEN`) on a test file.
fn set_file_attributes(path: &Path, attrs: u32) {
    let wide = to_extended_path(path);
    // SAFETY: `wide` is a NUL-terminated UTF-16 path allocated in `Vec<u16>`.
    unsafe {
        SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs))
            .expect("SetFileAttributesW should succeed on test file");
    }
}

/// Converts a NUL-terminated `Vec<u16>` returned by `to_extended_path` into a Rust `PathBuf`.
fn wide_to_path_buf(wide: &[u16]) -> PathBuf {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    PathBuf::from(std::ffi::OsString::from_wide(&wide[..end]))
}

#[test]
fn test_enum_unicode_and_long_paths() {
    // Direct unit checks on `to_extended_path` normalization rules.
    assert_eq!(
        wide_to_path_buf(&to_extended_path(Path::new(r"C:\Users\test\file.txt"))),
        PathBuf::from(r"\\?\C:\Users\test\file.txt")
    );
    assert_eq!(
        wide_to_path_buf(&to_extended_path(Path::new("C:/Users/test/file.txt"))),
        PathBuf::from(r"\\?\C:\Users\test\file.txt")
    );
    assert_eq!(
        wide_to_path_buf(&to_extended_path(Path::new(r"\\?\C:\already\extended"))),
        PathBuf::from(r"\\?\C:\already\extended")
    );
    assert_eq!(
        wide_to_path_buf(&to_extended_path(Path::new(r"\\server\share\sub\dir"))),
        PathBuf::from(r"\\?\UNC\server\share\sub\dir")
    );
    assert_eq!(
        wide_to_path_buf(&to_extended_path(Path::new("//server/share/sub/dir"))),
        PathBuf::from(r"\\?\UNC\server\share\sub\dir")
    );
    assert_eq!(
        wide_to_path_buf(&to_extended_path(Path::new(r"\\?\UNC\server\share\sub"))),
        PathBuf::from(r"\\?\UNC\server\share\sub")
    );
    let rel_wide = to_extended_path(Path::new("relative_dir/file.txt"));
    assert_eq!(rel_wide.last(), Some(&0));
    let rel_str = wide_to_path_buf(&rel_wide).to_string_lossy().into_owned();
    assert!(
        rel_str.starts_with(r"\\?\") && rel_str.ends_with(r"\relative_dir\file.txt"),
        "unexpected extended relative path: {rel_str}"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    // Create Unicode, dotfile, and hidden entries in root.
    let devanagari = "दस्तावेज़.txt";
    let emoji = "🚀report_日本語.md";
    let dotfile = ".gitignore";
    let hidden = "secret_hidden.dat";

    fs::write(root.join(devanagari), b"namaste").expect("create devanagari file");
    fs::write(root.join(emoji), b"rocket").expect("create emoji file");
    fs::write(root.join(dotfile), b"target/\n").expect("create .gitignore");
    let hidden_path = root.join(hidden);
    fs::write(&hidden_path, b"hidden").expect("create hidden file");
    set_file_attributes(&hidden_path, FILE_ATTRIBUTE_HIDDEN);

    // Create a deeply nested directory whose full path exceeds 280 characters.
    let mut deep_dir = root.to_path_buf();
    for i in 0..6 {
        deep_dir.push(format!("segment_{i:02}_{}", "a".repeat(40)));
    }
    let deep_dir_len = deep_dir.as_os_str().to_string_lossy().chars().count();
    assert!(
        deep_dir_len > 280,
        "expected deep_dir length > 280 chars, got {deep_dir_len}"
    );

    let ext_deep_dir = wide_to_path_buf(&to_extended_path(&deep_dir));
    fs::create_dir_all(&ext_deep_dir).expect("create >280-char nested directory");
    let deep_file_name = "long_दस्तावेज़_🚀.txt";
    fs::write(ext_deep_dir.join(deep_file_name), b"deep payload")
        .expect("create file inside >280-char directory");

    // 1. Enumerate root directory.
    let counter = GenerationCounter::new();
    let gen = counter.next();
    let (tx, rx) = unbounded();
    let notify_hits = Arc::new(AtomicUsize::new(0));
    let notify_clone = Arc::clone(&notify_hits);

    spawn_directory_enum(
        root.to_path_buf(),
        gen,
        counter.clone(),
        tx,
        Some(Arc::new(move || {
            notify_clone.fetch_add(1, Ordering::Relaxed);
        })),
    );

    let mut entries: Vec<EnumEntry> = Vec::new();
    let mut finished_total = None;
    for event in rx {
        match event {
            EnumEvent::Batch { gen: g, entries: b } => {
                assert_eq!(g, gen);
                entries.extend(b);
            }
            EnumEvent::Finished { gen: g, total } => {
                assert_eq!(g, gen);
                finished_total = Some(total);
            }
            EnumEvent::Error { message, .. } => panic!("unexpected enum error: {message}"),
        }
    }

    assert!(notify_hits.load(Ordering::Relaxed) >= 1);
    assert_eq!(finished_total, Some(entries.len()));

    let names: HashSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(!names.contains("."), "'.' must be excluded");
    assert!(!names.contains(".."), "'..' must be excluded");
    assert!(names.contains(devanagari), "missing Devanagari file");
    assert!(names.contains(emoji), "missing emoji file");
    assert!(names.contains(dotfile), "missing .gitignore");
    assert!(names.contains(hidden), "missing hidden file");

    let hidden_entry = entries
        .iter()
        .find(|e| e.name == hidden)
        .expect("hidden entry present");
    assert_ne!(
        hidden_entry.attributes & FILE_ATTRIBUTE_HIDDEN,
        0,
        "hidden file must report FILE_ATTRIBUTE_HIDDEN"
    );
    assert_eq!(hidden_entry.size, 6);

    let first_seg = format!("segment_00_{}", "a".repeat(40));
    let dir_entry = entries
        .iter()
        .find(|e| e.name == first_seg)
        .expect("nested root segment present");
    assert_ne!(dir_entry.attributes & FILE_ATTRIBUTE_DIRECTORY, 0);

    // 2. Enumerate the >280-char nested directory directly using its plain PathBuf.
    let gen_deep = counter.next();
    let (tx_deep, rx_deep) = unbounded();
    spawn_directory_enum(deep_dir.clone(), gen_deep, counter, tx_deep, None);

    let mut deep_entries = Vec::new();
    let mut deep_finished = None;
    for event in rx_deep {
        match event {
            EnumEvent::Batch { gen: g, entries: b } => {
                assert_eq!(g, gen_deep);
                deep_entries.extend(b);
            }
            EnumEvent::Finished { gen: g, total } => {
                assert_eq!(g, gen_deep);
                deep_finished = Some(total);
            }
            EnumEvent::Error { message, .. } => {
                panic!("unexpected error enumerating >280-char directory: {message}");
            }
        }
    }

    assert_eq!(deep_finished, Some(1));
    assert_eq!(deep_entries.len(), 1);
    assert_eq!(deep_entries[0].name, deep_file_name);
    assert_eq!(deep_entries[0].size, 12);

    // Explicitly clean up the deep directory via extended path so TempDir drop always succeeds.
    let _ = fs::remove_dir_all(wide_to_path_buf(&to_extended_path(root)));
}

#[test]
fn test_enum_generation_cancellation_drops_stale_batches() {
    const FILE_COUNT: usize = 2_000;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    (0..FILE_COUNT).into_par_iter().for_each(|i| {
        let path = root.join(format!("item_{i:04}.txt"));
        File::create(path).expect("create temp file");
    });

    let counter = GenerationCounter::new();

    // Case 1: Start scan at gen 1 and immediately bump counter to gen 2.
    let gen1 = counter.next();
    assert_eq!(gen1, 1);
    let (tx, rx) = unbounded();
    spawn_directory_enum(root.clone(), gen1, counter.clone(), tx, None);

    let gen2 = counter.next();
    assert_eq!(gen2, 2);

    let mut accepted_entries = 0usize;
    let mut raw_gen1_entries = 0usize;
    let mut raw_gen1_finished = false;

    for event in rx {
        let ev_gen = match &event {
            EnumEvent::Batch { gen, entries } => {
                raw_gen1_entries += entries.len();
                *gen
            }
            EnumEvent::Finished { gen, .. } => {
                raw_gen1_finished = true;
                *gen
            }
            EnumEvent::Error { gen, message } => {
                panic!("unexpected error during cancellation test: {message} (gen {gen})");
            }
        };

        if ev_gen == counter.current() {
            if let EnumEvent::Batch { entries, .. } = event {
                accepted_entries += entries.len();
            }
        }
    }

    assert_eq!(
        accepted_entries, 0,
        "caller filtering on gen == counter.current() must reject all gen 1 events"
    );
    assert!(
        !raw_gen1_finished && raw_gen1_entries < FILE_COUNT,
        "cancelled gen 1 scan should terminate early (finished={raw_gen1_finished}, raw_entries={raw_gen1_entries})"
    );

    // Case 2: Mid-stream cancellation via rendezvous bounded(0) channel — bumping generation
    // before accepting batch 1 means the worker either aborts before batch 1 (channel closes)
    // or is blocked inside `send(Batch(512))` and aborts at the next check (<= 768 entries).
    let gen_mid = counter.next();
    let (tx_mid, rx_mid) = bounded(0);
    spawn_directory_enum(root.clone(), gen_mid, counter.clone(), tx_mid, None);

    let _gen_bump = counter.next();
    let mut mid_total = 0usize;
    let mut mid_finished = false;
    for ev in rx_mid {
        match ev {
            EnumEvent::Batch { gen, entries } => {
                assert_eq!(gen, gen_mid);
                mid_total += entries.len();
            }
            EnumEvent::Finished { .. } => mid_finished = true,
            EnumEvent::Error { message, .. } => panic!("unexpected error: {message}"),
        }
    }
    assert!(
        !mid_finished && mid_total < FILE_COUNT,
        "mid-stream cancelled scan should stop before completing (finished={mid_finished}, total={mid_total})"
    );

    // Empty path must return an error instead of enumerating `\*` (current drive root).
    let (tx_empty, rx_empty) = unbounded();
    let gen_empty = counter.next();
    spawn_directory_enum(PathBuf::new(), gen_empty, counter.clone(), tx_empty, None);
    let empty_ev = rx_empty
        .recv_timeout(Duration::from_secs(5))
        .expect("empty path should emit error event");
    assert!(
        matches!(empty_ev, EnumEvent::Error { gen, .. } if gen == gen_empty),
        "empty path must produce EnumEvent::Error, got {empty_ev:?}"
    );
    let gen_final = counter.next();

    // Run final active generation and verify all 2,000 files arrive cleanly.
    let (tx_ok, rx_ok) = unbounded();
    spawn_directory_enum(root, gen_final, counter.clone(), tx_ok, None);
    let mut final_count = 0usize;
    let mut final_done = None;
    for ev in rx_ok {
        match ev {
            EnumEvent::Batch { gen, entries } if gen == counter.current() => {
                final_count += entries.len();
            }
            EnumEvent::Finished { gen, total } if gen == counter.current() => {
                final_done = Some(total);
            }
            EnumEvent::Error { message, .. } => panic!("unexpected error: {message}"),
            _ => {}
        }
    }
    assert_eq!(final_count, FILE_COUNT);
    assert_eq!(final_done, Some(FILE_COUNT));
}

#[test]
fn test_watcher_detects_create_rename_delete() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let (tx, rx) = unbounded();
    let notify_hits = Arc::new(AtomicUsize::new(0));
    let notify_clone = Arc::clone(&notify_hits);

    let watcher = DirectoryWatcher::start(
        root.clone(),
        50,
        tx,
        Some(Arc::new(move || {
            notify_clone.fetch_add(1, Ordering::Release);
        })),
    )
    .expect("DirectoryWatcher::start should succeed");

    // 1. Create file.
    let created = root.join("alpha.txt");
    fs::write(&created, b"hello watcher").expect("create file");
    let ev_create = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("create WatchEvent should arrive within 1s");
    match ev_create {
        WatchEvent::Changed(paths) => {
            assert!(
                paths.iter().any(|p| p.file_name() == created.file_name()),
                "create event should include alpha.txt, got {paths:?}"
            );
        }
        WatchEvent::RescanRequired => {}
    }

    // Drain any trailing metadata update before rename.
    while rx.recv_timeout(Duration::from_millis(80)).is_ok() {}

    // 2. Rename file.
    let renamed = root.join("beta.txt");
    fs::rename(&created, &renamed).expect("rename file");
    let ev_rename = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("rename WatchEvent should arrive within 1s");
    match ev_rename {
        WatchEvent::Changed(paths) => {
            assert!(
                paths.iter().any(|p| p.file_name() == created.file_name()
                    || p.file_name() == renamed.file_name()),
                "rename event should reference alpha.txt or beta.txt, got {paths:?}"
            );
        }
        WatchEvent::RescanRequired => {}
    }

    while rx.recv_timeout(Duration::from_millis(80)).is_ok() {}

    // 3. Delete file.
    fs::remove_file(&renamed).expect("delete file");
    let ev_delete = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("delete WatchEvent should arrive within 1s");
    match ev_delete {
        WatchEvent::Changed(paths) => {
            assert!(
                paths.iter().any(|p| p.file_name() == renamed.file_name()),
                "delete event should include beta.txt, got {paths:?}"
            );
        }
        WatchEvent::RescanRequired => {}
    }

    // 4. Stop watcher cleanly without hanging (joins worker after final `on_notify`).
    let stop_start = Instant::now();
    watcher.stop();
    let stop_elapsed = stop_start.elapsed();
    assert!(
        stop_elapsed < Duration::from_secs(1),
        "DirectoryWatcher::stop took too long: {stop_elapsed:?}"
    );
    assert!(
        notify_hits.load(Ordering::Acquire) >= 3,
        "expected at least 3 watcher notify callbacks"
    );
}

#[test]
fn test_recursive_search_finds_nested_and_skips_reparse_loops() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    fs::create_dir_all(root.join("a").join("b")).expect("create a/b");
    fs::create_dir_all(root.join("c")).expect("create c");

    fs::write(root.join("root.log"), b"root log").expect("write root.log");
    fs::write(root.join("a").join("b").join("deep.log"), b"deep log").expect("write deep.log");
    fs::write(root.join("a").join("b").join("ignore.txt"), b"txt").expect("write ignore.txt");
    fs::write(root.join("c").join("nested.LOG"), b"upper ext").expect("write nested.LOG");

    let hidden_log = root.join("a").join("secret.log");
    fs::write(&hidden_log, b"hidden log").expect("write hidden log");
    set_file_attributes(&hidden_log, FILE_ATTRIBUTE_HIDDEN);

    // Create a real Windows NTFS directory junction pointing back to `root` to test cycle protection.
    let junction = root.join("a").join("loop_back");
    let output = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&root)
        .output()
        .expect("invoke mklink /J");
    assert!(
        output.status.success(),
        "mklink /J failed to create directory junction for reparse loop test: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let counter = GenerationCounter::new();
    let gen = counter.next();
    let (tx, rx) = unbounded();
    let notify_hits = Arc::new(AtomicUsize::new(0));
    let notify_clone = Arc::clone(&notify_hits);

    spawn_recursive_search(
        root.clone(),
        FilterQuery::parse("ext:log"),
        false,
        gen,
        counter.clone(),
        tx,
        Some(Arc::new(move || {
            notify_clone.fetch_add(1, Ordering::Release);
        })),
    );

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut finished_total = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(SearchEvent::Hits { gen: g, hits: h }) => {
                assert_eq!(g, gen);
                hits.extend(h);
            }
            Ok(SearchEvent::Finished { gen: g, total }) => {
                assert_eq!(g, gen);
                finished_total = Some(total);
            }
            Err(_) => break,
        }
    }

    assert_eq!(
        finished_total,
        Some(3),
        "recursive search must complete promptly without looping into junction; got hits={hits:?}"
    );
    assert!(notify_hits.load(Ordering::Acquire) >= 1);

    let rel_paths: HashSet<String> = hits.iter().map(|h| h.rel_path.clone()).collect();
    let expected: HashSet<String> = [
        "root.log".to_string(),
        r"a\b\deep.log".to_string(),
        r"c\nested.LOG".to_string(),
    ]
    .into_iter()
    .collect();
    assert_eq!(rel_paths, expected);
    for hit in &hits {
        assert_eq!(hit.full_path, root.join(&hit.rel_path));
        assert!(hit.size > 0);
    }

    // With `show_hidden = true`, the hidden log file is also included (still skipping junction!).
    let gen2 = counter.next();
    let (tx2, rx2) = unbounded();
    spawn_recursive_search(
        root.clone(),
        FilterQuery::parse("ext:log"),
        true,
        gen2,
        counter.clone(),
        tx2,
        None,
    );
    let mut hits_hidden = Vec::new();
    let mut total_hidden = None;
    for ev in rx2 {
        match ev {
            SearchEvent::Hits { gen: g, hits: h } => {
                assert_eq!(g, gen2);
                hits_hidden.extend(h);
            }
            SearchEvent::Finished { gen: g, total } => {
                assert_eq!(g, gen2);
                total_hidden = Some(total);
            }
        }
    }
    assert_eq!(total_hidden, Some(4));
    assert!(hits_hidden.iter().any(|h| h.rel_path == r"a\secret.log"));

    // Combined FilterQuery (`deep ext:log >4B`) verifies basename + extension + size matching.
    let gen3 = counter.next();
    let (tx3, rx3) = unbounded();
    spawn_recursive_search(
        root.clone(),
        FilterQuery::parse("deep ext:log >4B"),
        false,
        gen3,
        counter.clone(),
        tx3,
        None,
    );
    let mut combined_hits = Vec::new();
    let mut combined_total = None;
    for ev in rx3 {
        match ev {
            SearchEvent::Hits { gen: g, hits: h } => {
                assert_eq!(g, gen3);
                combined_hits.extend(h);
            }
            SearchEvent::Finished { gen: g, total } => {
                assert_eq!(g, gen3);
                combined_total = Some(total);
            }
        }
    }
    assert_eq!(combined_total, Some(1));
    assert_eq!(combined_hits.len(), 1);
    assert_eq!(combined_hits[0].rel_path, r"a\b\deep.log");

    // Pre-cancelled generation stops search immediately without emitting `Finished`.
    let stale_gen = counter.next();
    let _active_gen = counter.next();
    let (tx_cancel, rx_cancel) = unbounded();
    spawn_recursive_search(
        root.clone(),
        FilterQuery::parse("ext:log"),
        true,
        stale_gen,
        counter,
        tx_cancel,
        None,
    );
    let stale_events: Vec<SearchEvent> = rx_cancel.into_iter().collect();
    assert!(
        stale_events.is_empty(),
        "stale search generation must exit immediately without emitting events, got {stale_events:?}"
    );

    // Remove junction explicitly before TempDir drops.
    fs::remove_dir(&junction).expect("remove junction");
}

#[test]
fn test_enum_empty_nonexistent_and_watcher_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let empty_dir = tmp.path().join("empty_sub");
    fs::create_dir(&empty_dir).expect("create empty dir");

    let counter = GenerationCounter::new();

    // Empty directory emits Finished { total: 0 } and zero batches.
    let gen_empty = counter.next();
    let (tx_e, rx_e) = unbounded();
    spawn_directory_enum(empty_dir, gen_empty, counter.clone(), tx_e, None);
    let empty_events: Vec<EnumEvent> = rx_e.into_iter().collect();
    assert_eq!(
        empty_events,
        vec![EnumEvent::Finished {
            gen: gen_empty,
            total: 0,
        }]
    );

    // Nonexistent directory emits EnumEvent::Error.
    let missing_dir = tmp.path().join("does_not_exist_dir");
    let gen_err = counter.next();
    let (tx_err, rx_err) = unbounded();
    spawn_directory_enum(missing_dir.clone(), gen_err, counter, tx_err, None);
    let err_events: Vec<EnumEvent> = rx_err.into_iter().collect();
    assert_eq!(err_events.len(), 1);
    assert!(matches!(
        &err_events[0],
        EnumEvent::Error { gen, message } if *gen == gen_err && !message.is_empty()
    ));

    // DirectoryWatcher::start fails synchronously on a nonexistent directory.
    let (w_tx, _w_rx) = unbounded();
    assert!(
        DirectoryWatcher::start(missing_dir, 50, w_tx, None).is_err(),
        "DirectoryWatcher::start on nonexistent path must fail"
    );

    // Dropping a DirectoryWatcher without calling `.stop()` must also shut down cleanly.
    let (w_tx2, _w_rx2) = unbounded();
    let drop_start = Instant::now();
    {
        let _watcher = DirectoryWatcher::start(tmp.path().to_path_buf(), 50, w_tx2, None)
            .expect("watcher should start on valid temp dir");
    }
    assert!(
        drop_start.elapsed() < Duration::from_secs(1),
        "DirectoryWatcher Drop should cancel pending I/O and join promptly"
    );
}

#[test]
fn stress_real_disk_10k() {
    const TOTAL: usize = 10_000;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let create_start = Instant::now();
    (0..TOTAL).into_par_iter().for_each(|i| {
        File::create(root.join(format!("file_{i:05}.tmp"))).expect("create stress file");
    });
    let create_elapsed = create_start.elapsed();

    let counter = GenerationCounter::new();
    let gen = counter.next();
    let (tx, rx) = unbounded();

    let scan_start = Instant::now();
    spawn_directory_enum(root, gen, counter, tx, None);

    let mut first_batch_elapsed = None;
    let mut first_batch_len = 0usize;
    let mut received = 0usize;
    let mut finished_total = None;

    for ev in rx {
        match ev {
            EnumEvent::Batch { gen: g, entries } => {
                assert_eq!(g, gen);
                if first_batch_elapsed.is_none() {
                    first_batch_elapsed = Some(scan_start.elapsed());
                    first_batch_len = entries.len();
                }
                received += entries.len();
            }
            EnumEvent::Finished { gen: g, total } => {
                assert_eq!(g, gen);
                finished_total = Some(total);
            }
            EnumEvent::Error { message, .. } => panic!("unexpected enum error: {message}"),
        }
    }
    let total_scan_elapsed = scan_start.elapsed();

    let first_elapsed = first_batch_elapsed.expect("must receive at least one batch");
    assert!(
        first_batch_len > 0 && first_batch_len <= 512,
        "first batch length must be in 1..=512, got {first_batch_len}"
    );
    assert!(
        first_elapsed < Duration::from_millis(100),
        "first batch arrived in {first_elapsed:?}, budget is < 100 ms"
    );
    assert_eq!(received, TOTAL);
    assert_eq!(finished_total, Some(TOTAL));

    println!(
        "stress_real_disk_10k OK | files={TOTAL} create={create_elapsed:?} first_batch({first_batch_len})={first_elapsed:?} total_scan={total_scan_elapsed:?}"
    );
}

#[test]
#[ignore = "opt-in 1,000,000 real NTFS file benchmark; run via `cargo test -- --ignored`"]
fn stress_real_disk_1m() {
    const TOTAL: usize = 1_000_000;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let create_start = Instant::now();
    (0..TOTAL).into_par_iter().for_each(|i| {
        File::create(root.join(format!("f_{i:07}.dat"))).expect("create 1M stress file");
    });
    let create_elapsed = create_start.elapsed();

    let counter = GenerationCounter::new();
    let gen = counter.next();
    let (tx, rx) = unbounded();

    let scan_start = Instant::now();
    spawn_directory_enum(root, gen, counter, tx, None);

    let mut first_batch_elapsed = None;
    let mut first_batch_len = 0usize;
    let mut received = 0usize;
    let mut finished_total = None;

    for ev in rx {
        match ev {
            EnumEvent::Batch { gen: g, entries } => {
                assert_eq!(g, gen);
                if first_batch_elapsed.is_none() {
                    first_batch_elapsed = Some(scan_start.elapsed());
                    first_batch_len = entries.len();
                }
                received += entries.len();
            }
            EnumEvent::Finished { gen: g, total } => {
                assert_eq!(g, gen);
                finished_total = Some(total);
            }
            EnumEvent::Error { message, .. } => panic!("unexpected enum error: {message}"),
        }
    }
    let total_scan_elapsed = scan_start.elapsed();

    let first_elapsed = first_batch_elapsed.expect("must receive at least one batch");
    assert!(first_batch_len > 0 && first_batch_len <= 512);
    assert!(
        first_elapsed < Duration::from_millis(100),
        "first batch arrived in {first_elapsed:?}, budget is < 100 ms"
    );
    assert_eq!(received, TOTAL);
    assert_eq!(finished_total, Some(TOTAL));

    println!(
        "stress_real_disk_1m OK | files={TOTAL} create={create_elapsed:?} first_batch({first_batch_len})={first_elapsed:?} total_scan={total_scan_elapsed:?}"
    );
}
