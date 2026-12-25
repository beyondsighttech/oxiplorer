//! 1,000,000-entry virtual directory stress suite for `explorer-core`.

use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use explorer_core::{
    format_filetime_utf16, format_size_utf16, format_type_utf16, DirectoryView, EntryStore,
    FilterQuery, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY,
};

const TOTAL_ENTRIES: usize = 1_000_000;
const DIR_COUNT: usize = 1_000;
const FILE_COUNT: usize = TOTAL_ENTRIES - DIR_COUNT;
const EXTENSIONS: [&str; 10] = [
    "txt", "pdf", "rs", "png", "log", "mp4", "docx", "zip", "json", "csv",
];
/// 1970-01-01 00:00:00 UTC in Windows FILETIME (100-ns ticks since 1601-01-01).
const UNIX_EPOCH_FT: u64 = 116_444_736_000_000_000;
const TICKS_PER_SECOND: u64 = 10_000_000;
const FIVE_MIB: u64 = 5 * 1024 * 1024;
const MEMORY_BUDGET_BYTES: usize = 180 * 1024 * 1024;

#[test]
fn stress_1m_virtual() {
    let build_start = Instant::now();
    let mut store = EntryStore::with_capacity(TOTAL_ENTRIES);
    let mut name_scratch = String::with_capacity(32);
    let mut expected_pdf_gt_5mb: usize = 0;

    // Insert 1,000,000 realistic entries in deterministic scrambled order so the parallel
    // natural sort performs genuine full-scale sorting work.
    // gcd(7919, 1_000_000) == 1 guarantees a full bijection over 0..1_000_000.
    for step in 0..TOTAL_ENTRIES {
        let id = (step.wrapping_mul(7_919).wrapping_add(12_345)) % TOTAL_ENTRIES;
        name_scratch.clear();

        let modified_secs = 1_700_000_000u64 + (id as u64 % 50_000_000);
        let modified_ft = UNIX_EPOCH_FT + modified_secs * TICKS_PER_SECOND;
        let created_ft = modified_ft - 86_400 * TICKS_PER_SECOND;

        if id < DIR_COUNT {
            let _ = write!(name_scratch, "folder_{id}");
            store.push(
                &name_scratch,
                0,
                modified_ft,
                created_ft,
                FILE_ATTRIBUTE_DIRECTORY,
            );
        } else {
            let file_id = id - DIR_COUNT;
            let ext = EXTENSIONS[file_id % EXTENSIONS.len()];
            let size = ((file_id as u64).wrapping_mul(17_389)) % (16 * 1024 * 1024);
            let _ = write!(name_scratch, "file_{file_id}.{ext}");
            if ext == "pdf" && size > FIVE_MIB {
                expected_pdf_gt_5mb += 1;
            }
            store.push(
                &name_scratch,
                size,
                modified_ft,
                created_ft,
                FILE_ATTRIBUTE_ARCHIVE,
            );
        }
    }
    let build_elapsed = build_start.elapsed();
    assert_eq!(store.len(), TOTAL_ENTRIES);

    let store = Arc::new(store);

    // 1. Parallel natural sort (Name ascending, folders first) inside DirectoryView::new.
    let sort_start = Instant::now();
    let mut view = DirectoryView::new(Arc::clone(&store));
    let sort_elapsed = sort_start.elapsed();

    assert_eq!(view.visible_len(), TOTAL_ENTRIES);

    // 2. Memory budget assertion (< 180 MB for store + view).
    let store_bytes = store.memory_bytes();
    let view_bytes = view.memory_bytes();
    let total_bytes = store_bytes + view_bytes;
    assert!(
        total_bytes < MEMORY_BUDGET_BYTES,
        "store ({store_bytes} B) + view ({view_bytes} B) = {total_bytes} B exceeded 180 MiB budget ({MEMORY_BUDGET_BYTES} B)"
    );

    // 3. Verify natural sort order (folders first, numeric ordering, first & last entries).
    assert_eq!(view.visible_entry(0).expect("row 0").name, "folder_0");
    assert!(view.visible_entry(0).expect("row 0").is_dir());
    assert_eq!(view.visible_entry(2).expect("row 2").name, "folder_2");
    assert_eq!(view.visible_entry(10).expect("row 10").name, "folder_10");
    assert_eq!(
        view.visible_entry(DIR_COUNT - 1).expect("last dir").name,
        "folder_999"
    );
    assert_eq!(
        view.visible_entry(DIR_COUNT).expect("first file").name,
        "file_0.txt"
    );
    assert!(!view.visible_entry(DIR_COUNT).expect("first file").is_dir());
    assert_eq!(
        view.visible_entry(DIR_COUNT + 2).expect("file_2").name,
        "file_2.rs"
    );
    assert_eq!(
        view.visible_entry(DIR_COUNT + 10).expect("file_10").name,
        "file_10.txt"
    );
    assert_eq!(
        view.visible_entry(TOTAL_ENTRIES - 1)
            .expect("last file")
            .name,
        format!(
            "file_{}.{}",
            FILE_COUNT - 1,
            EXTENSIONS[(FILE_COUNT - 1) % EXTENSIONS.len()]
        )
    );

    // 4. Parallel filter accuracy on 1,000,000 entries: `ext:pdf >5MB`.
    let filter_start = Instant::now();
    view.set_filter(FilterQuery::parse("ext:pdf >5MB"));
    let filter_elapsed = filter_start.elapsed();

    assert!(expected_pdf_gt_5mb > 50_000);
    assert_eq!(view.visible_len(), expected_pdf_gt_5mb);
    for row in 0..view.visible_len() {
        let entry = view.visible_entry(row).expect("filtered row");
        assert!(!entry.is_dir(), "directory should not match >5MB");
        assert_eq!(entry.ext, "pdf");
        assert!(entry.size() > FIVE_MIB);
    }

    // Restore full 1M view for selection, type-ahead, and viewport read benchmarks.
    let restore_start = Instant::now();
    view.set_filter(FilterQuery::default());
    eprintln!(
        "Clear filter and restore all rows: {:?}",
        restore_start.elapsed()
    );
    assert_eq!(view.visible_len(), TOTAL_ENTRIES);

    // 5. Ctrl+A select_all() budget (< 5 ms).
    let select_start = Instant::now();
    view.selection_mut().select_all();
    let select_elapsed = select_start.elapsed();
    assert_eq!(view.selection().selected_count(), TOTAL_ENTRIES);
    assert!(
        select_elapsed < Duration::from_millis(5),
        "select_all() on 1M entries took {select_elapsed:?}, budget is < 5 ms"
    );

    // 6. Type-ahead binary search budget (< 1 ms) and exact hit on "file_500000".
    let expected_row = DIR_COUNT + 500_000;
    let prefix_start = Instant::now();
    let hit = view.find_prefix("file_500000", 0);
    let prefix_elapsed = prefix_start.elapsed();
    assert_eq!(hit, Some(expected_row));
    assert_eq!(
        view.visible_entry(expected_row).expect("hit row").name,
        "file_500000.txt"
    );
    assert!(
        prefix_elapsed < Duration::from_millis(1),
        "find_prefix(\"file_500000\", 0) took {prefix_elapsed:?}, budget is < 1 ms"
    );

    // 7. 10,000 simulated LVN_GETDISPINFOW viewport row reads into reusable UTF-16 buffers (< 20 ms).
    let mut name_buf = Vec::<u16>::with_capacity(128);
    let mut size_buf = Vec::<u16>::with_capacity(64);
    let mut time_buf = Vec::<u16>::with_capacity(64);
    let mut type_buf = Vec::<u16>::with_capacity(64);

    // Warm up once before capturing capacities.
    if let Some(first) = view.visible_entry(DIR_COUNT) {
        name_buf.clear();
        name_buf.extend(first.name.as_bytes().iter().map(|&b| u16::from(b)));
        format_size_utf16(first.size(), first.is_dir(), &mut size_buf);
        format_filetime_utf16(first.modified_ft(), &mut time_buf);
        format_type_utf16(first.ext, first.is_dir(), &mut type_buf);
    }
    let caps_before = (
        name_buf.capacity(),
        size_buf.capacity(),
        time_buf.capacity(),
        type_buf.capacity(),
    );

    let reads_start = Instant::now();
    for i in 0..10_000usize {
        let row = (i * 97) % TOTAL_ENTRIES;
        let entry = view.visible_entry(row).expect("viewport row");
        name_buf.clear();
        if entry.name.is_ascii() {
            name_buf.extend(entry.name.as_bytes().iter().map(|&b| u16::from(b)));
        } else {
            name_buf.extend(entry.name.encode_utf16());
        }
        format_size_utf16(entry.size(), entry.is_dir(), &mut size_buf);
        format_filetime_utf16(entry.modified_ft(), &mut time_buf);
        format_type_utf16(entry.ext, entry.is_dir(), &mut type_buf);
        black_box((&name_buf, &size_buf, &time_buf, &type_buf));
    }
    let reads_elapsed = reads_start.elapsed();

    assert_eq!(
        (
            name_buf.capacity(),
            size_buf.capacity(),
            time_buf.capacity(),
            type_buf.capacity(),
        ),
        caps_before,
        "reusable UTF-16 viewport buffers unexpectedly reallocated"
    );
    assert!(
        reads_elapsed < Duration::from_millis(20),
        "10,000 simulated LVN_GETDISPINFOW reads took {reads_elapsed:?}, budget is < 20 ms"
    );

    println!(
        "stress_1m_virtual OK | store={:.2} MiB view={:.2} MiB total={:.2} MiB | build={:?} sort={:?} filter(ext:pdf >5MB -> {} hits)={:?} select_all={:?} find_prefix={:?} reads_10k={:?}",
        store_bytes as f64 / (1024.0 * 1024.0),
        view_bytes as f64 / (1024.0 * 1024.0),
        total_bytes as f64 / (1024.0 * 1024.0),
        build_elapsed,
        sort_elapsed,
        expected_pdf_gt_5mb,
        filter_elapsed,
        select_elapsed,
        prefix_elapsed,
        reads_elapsed,
    );
}
