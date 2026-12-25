use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use explorer_core::archive::{compress_to_zip, extract_zip};
use explorer_core::cli::{is_virtual_clsid, parse_cli_args, CliCommand};
use explorer_core::config::{AppConfig, AppTarget, PinnedApp, StartMenuStyle, ViewMode};
use explorer_core::nav::{Location, TabManager};
use explorer_core::ops::{
    FileOpBackend, FileOpOutcome, StdFsOpBackend, Transfer, UndoRecord, UndoStack,
};
use explorer_core::{SortColumn, SortDirection, SortSpec};

#[test]
fn drive_arguments_always_open_the_root_not_the_drive_working_directory() {
    for arg in [
        "d:",
        "d:\"",
        "/root,d:",
        "/e,\"d:\"",
        "/select,d:",
        "/select,D:\"",
    ] {
        assert_eq!(
            parse_cli_args(["oxiplorer.exe", arg].map(String::from)),
            CliCommand::Open {
                location: Some(PathBuf::from(r"D:\")),
                select: None,
                new_window: false,
                synthetic_1m: false,
            },
            "{arg}"
        );
    }
    let CliCommand::Open { location, .. } =
        parse_cli_args(["oxiplorer.exe", "D:relative"].map(String::from))
    else {
        panic!()
    };
    assert_eq!(location, Some(PathBuf::from("D:relative")));
}

#[test]
fn test_tab_manager_history_and_up() {
    let mut tabs = TabManager::new(Location::Path(PathBuf::from(r"C:\a\b")));
    assert_eq!(tabs.tabs().len(), 1);
    assert_eq!(tabs.active_index(), 0);

    assert!(tabs.go_up());
    assert_eq!(
        tabs.active().location,
        Location::Path(PathBuf::from(r"C:\a"))
    );
    assert!(tabs.go_up());
    assert_eq!(
        tabs.active().location,
        Location::Path(PathBuf::from(r"C:\"))
    );
    assert!(tabs.go_up());
    assert_eq!(tabs.active().location, Location::ThisPc);
    assert!(!tabs.go_up());

    assert!(tabs.go_back());
    assert_eq!(
        tabs.active().location,
        Location::Path(PathBuf::from(r"C:\"))
    );
    assert!(tabs.go_forward());
    assert_eq!(tabs.active().location, Location::ThisPc);

    tabs.navigate(Location::Path(PathBuf::from(r"D:\work")));
    assert!(!tabs.go_forward());
    assert!(tabs.go_back());
    assert_eq!(tabs.active().location, Location::ThisPc);

    let t2 = tabs.new_tab(Location::QuickAccess);
    assert_eq!(tabs.tabs().len(), 2);
    assert_eq!(tabs.active().id, t2);
    assert_eq!(tabs.active_index(), 1);

    tabs.prev_tab();
    assert_eq!(tabs.active_index(), 0);
    tabs.next_tab();
    assert_eq!(tabs.active_index(), 1);

    assert!(tabs.switch_to(0));
    assert!(!tabs.switch_to(99));
    assert!(tabs.close_tab(1));
    assert_eq!(tabs.tabs().len(), 1);
    assert!(!tabs.close_tab(0));
}

#[test]
fn test_config_json_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.json");

    let cfg = AppConfig {
        quick_access: vec![PathBuf::from(r"C:\Users\aakash\Downloads")],
        saved_network: vec![r"\\fileserver\shared".to_string()],
        start_pins: vec![
            PinnedApp {
                name: "Notepad".to_string(),
                target: AppTarget::UwpAumid(
                    "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".to_string(),
                ),
            },
            PinnedApp {
                name: "Cmd".to_string(),
                target: AppTarget::Win32Path(PathBuf::from(r"C:\Windows\System32\cmd.exe")),
            },
        ],
        run_mru: vec!["wt".to_string(), "notepad".to_string()],
        show_hidden: true,
        show_extensions: true,
        view_mode: ViewMode::LargeIcons,
        sort: SortSpec {
            column: SortColumn::Modified,
            direction: SortDirection::Descending,
            folders_first: true,
        },
        start_menu_style: StartMenuStyle::ClassicWin7,
        intercept_win_key: false,
        ..AppConfig::default()
    };

    cfg.save(&cfg_path).expect("save config");
    let loaded = AppConfig::load(&cfg_path);
    assert_eq!(loaded, cfg);

    let missing = AppConfig::load(&dir.path().join("missing.json"));
    assert_eq!(missing.view_mode, ViewMode::Details);
    assert_eq!(missing.start_menu_style, StartMenuStyle::Win11);
    assert!(missing.intercept_win_key);
}

#[test]
fn test_cli_parse_select_quotes_commas_and_clsid_delegation() {
    assert!(is_virtual_clsid("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
    assert!(is_virtual_clsid(
        "shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}"
    ));
    assert!(!is_virtual_clsid(r"C:\Windows"));

    let cmd = parse_cli_args(["rexplorer.exe", r#"/select,"C:\a, b\c.txt""#].map(String::from));
    assert_eq!(
        cmd,
        CliCommand::Open {
            location: Some(PathBuf::from(r"C:\a, b")),
            select: Some(PathBuf::from(r"C:\a, b\c.txt")),
            new_window: false,
            synthetic_1m: false,
        }
    );

    let cmd2 = parse_cli_args(["rexplorer.exe", "/select,", r"C:\a, b\c.txt"].map(String::from));
    assert_eq!(cmd2, cmd);

    let cmd_e = parse_cli_args(["rexplorer.exe", "/e,", r"D:\work"].map(String::from));
    assert_eq!(
        cmd_e,
        CliCommand::Open {
            location: Some(PathBuf::from(r"D:\work")),
            select: None,
            new_window: false,
            synthetic_1m: false,
        }
    );

    let clsid1 = parse_cli_args(
        ["rexplorer.exe", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"].map(String::from),
    );
    assert_eq!(
        clsid1,
        CliCommand::DelegateClsid("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string())
    );

    let clsid2 = parse_cli_args(
        [
            "rexplorer.exe",
            "shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}",
        ]
        .map(String::from),
    );
    assert_eq!(
        clsid2,
        CliCommand::DelegateClsid("shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}".to_string())
    );

    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "--start-menu"].map(String::from)),
        CliCommand::StartMenu
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "--stop-start-menu"].map(String::from)),
        CliCommand::StopStartMenu
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "--install-start-menu"].map(String::from)),
        CliCommand::InstallStartMenu
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "--uninstall-start-menu"].map(String::from)),
        CliCommand::UninstallStartMenu
    );

    let set_def = parse_cli_args(["rexplorer.exe", "set-default-explorer"].map(String::from));
    assert_eq!(set_def, CliCommand::SetDefaultExplorer);

    assert_eq!(
        parse_cli_args(["rexplorer.exe", "--shell-uninstall"].map(String::from)),
        CliCommand::ShellUninstall
    );
    assert_eq!(
        parse_cli_args(["rexplorer.exe", "--shell-status"].map(String::from)),
        CliCommand::ShellStatus
    );
    assert_eq!(
        parse_cli_args(["rexplorer.exe", "--set-default-explorer"].map(String::from)),
        CliCommand::SetDefaultExplorer
    );
    assert_eq!(
        parse_cli_args(["rexplorer.exe", "--unset-default-explorer"].map(String::from)),
        CliCommand::UnsetDefaultExplorer
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "--help"].map(String::from)),
        CliCommand::Help
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "-h"].map(String::from)),
        CliCommand::Help
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "--version"].map(String::from)),
        CliCommand::Version
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "--check-update"].map(String::from)),
        CliCommand::CheckUpdate
    );
    // Windows Drive\shell\open\command passes `"D:\"` which CommandLineToArgvW turns into `D:"`,
    // and bare `d:` must resolve to `D:\`.
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "D:\""].map(String::from)),
        CliCommand::Open {
            location: Some(PathBuf::from(r"D:\")),
            select: None,
            new_window: false,
            synthetic_1m: false,
        }
    );
    assert_eq!(
        parse_cli_args(["oxiplorer.exe", "d:"].map(String::from)),
        CliCommand::Open {
            location: Some(PathBuf::from(r"D:\")),
            select: None,
            new_window: false,
            synthetic_1m: false,
        }
    );

    let synth =
        parse_cli_args(["rexplorer.exe", "--new-window", "--synthetic-1m"].map(String::from));
    assert_eq!(
        synth,
        CliCommand::Open {
            location: None,
            select: None,
            new_window: true,
            synthetic_1m: true,
        }
    );
}

#[test]
fn test_ops_and_undo_redo_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = StdFsOpBackend;
    let mut undo = UndoStack::new();

    let sub = dir.path().join("alpha");
    let rec = backend.create_dir(&sub).expect("create dir");
    undo.push(rec);
    assert!(sub.is_dir());

    let renamed = dir.path().join("beta");
    let rec = backend.rename(&sub, "beta").expect("rename");
    undo.push(rec);
    assert!(!sub.exists() && renamed.is_dir());

    let file_a = renamed.join("hello.txt");
    let rec = backend.create_file(&file_a).expect("create file");
    undo.push(rec);
    fs::write(&file_a, b"world").expect("write");

    let dest_dir = dir.path().join("dest");
    fs::create_dir(&dest_dir).expect("mkdir dest");

    let rec = backend
        .copy(std::slice::from_ref(&file_a), &dest_dir)
        .expect("copy");
    undo.push(rec.record.unwrap());
    assert_eq!(fs::read(dest_dir.join("hello.txt")).unwrap(), b"world");

    let moved_dir = dir.path().join("moved");
    fs::create_dir(&moved_dir).expect("mkdir moved");
    let rec = backend
        .move_items(std::slice::from_ref(&file_a), &moved_dir)
        .expect("move");
    undo.push(rec.record.unwrap());
    assert!(!file_a.exists() && moved_dir.join("hello.txt").is_file());

    // Undo move -> file_a back
    assert!(undo.can_undo());
    undo.undo(&backend).expect("undo move");
    assert!(file_a.is_file() && !moved_dir.join("hello.txt").exists());

    // Redo move -> back in moved_dir
    assert!(undo.can_redo());
    undo.redo(&backend).expect("redo move");
    assert!(!file_a.exists() && moved_dir.join("hello.txt").is_file());

    // Undo back through move, copy, create_file, rename, create_dir
    for _ in 0..5 {
        undo.undo(&backend).expect("undo step");
    }
    assert!(!undo.can_undo());
    assert!(!sub.exists() && !renamed.exists() && !dest_dir.join("hello.txt").exists());
}

#[test]
fn test_zip_compress_extract_and_zipslip_guard() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("nested")).unwrap();
    fs::write(src.join("root.txt"), b"root-data").unwrap();
    fs::write(src.join("nested").join("deep.bin"), b"\x00\x01\x02hello").unwrap();

    let archive_path = dir.path().join("pack.zip");
    let cancel = AtomicBool::new(false);
    let mut progress_calls = 0usize;
    let count = compress_to_zip(
        std::slice::from_ref(&src),
        &archive_path,
        &cancel,
        &mut |_done, _total| progress_calls += 1,
    )
    .expect("compress");
    assert!(count >= 2);
    assert!(progress_calls >= 2);

    let out = dir.path().join("out");
    let extracted = extract_zip(&archive_path, &out, &cancel, &mut |_, _| {}).expect("extract");
    assert!(extracted >= 2);
    assert_eq!(
        fs::read(out.join("src").join("root.txt")).unwrap(),
        b"root-data"
    );
    assert_eq!(
        fs::read(out.join("src").join("nested").join("deep.bin")).unwrap(),
        b"\x00\x01\x02hello"
    );

    // Malicious Zip-Slip archive must be rejected cleanly
    let evil_zip = dir.path().join("evil.zip");
    {
        let file = fs::File::create(&evil_zip).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        zw.start_file("../escape.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zw.write_all(b"pwned").unwrap();
        zw.finish().unwrap();
    }
    let evil_out = dir.path().join("evil_out");
    let err = extract_zip(&evil_zip, &evil_out, &cancel, &mut |_, _| {});
    assert!(err.is_err(), "Zip-Slip archive must fail cleanly");
    assert!(!dir.path().join("escape.txt").exists());
}

#[test]
fn test_multi_format_archive_detect_compress_and_extract() {
    use explorer_core::{
        compress_archive, detect_archive_format, extract_archive, is_archive_path, ArchiveFormat,
        CompressionLevel,
    };

    assert_eq!(
        detect_archive_format(std::path::Path::new("a.7z")),
        Some(ArchiveFormat::SevenZip)
    );
    assert_eq!(
        detect_archive_format(std::path::Path::new("a.rar")),
        Some(ArchiveFormat::Rar)
    );
    assert_eq!(
        detect_archive_format(std::path::Path::new("disc.iso")),
        Some(ArchiveFormat::Iso)
    );
    assert_eq!(
        detect_archive_format(std::path::Path::new("pkg.tar.gz")),
        Some(ArchiveFormat::TarGz)
    );
    assert_eq!(
        detect_archive_format(std::path::Path::new("pkg.tar.zst")),
        Some(ArchiveFormat::TarZst)
    );
    assert!(is_archive_path(std::path::Path::new("movie.RAR")));
    assert!(!is_archive_path(std::path::Path::new("notes.txt")));

    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("bundle");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("hello.txt"), b"multi-format-payload").unwrap();
    fs::write(src.join("sub").join("data.bin"), b"0123456789").unwrap();

    let cancel = AtomicBool::new(false);
    for (fmt, ext) in [
        (ArchiveFormat::Zip, "zip"),
        (ArchiveFormat::SevenZip, "7z"),
        (ArchiveFormat::TarGz, "tar.gz"),
        (ArchiveFormat::TarZst, "tar.zst"),
        (ArchiveFormat::Iso, "iso"),
    ] {
        let out_archive = dir.path().join(format!("test_pack.{ext}"));
        compress_archive(
            std::slice::from_ref(&src),
            &out_archive,
            fmt,
            CompressionLevel::Normal,
            &cancel,
            &mut |_, _| {},
        )
        .unwrap_or_else(|e| panic!("compress {fmt:?} failed: {e}"));
        assert!(out_archive.is_file(), "archive missing for {fmt:?}");

        let extract_dir = dir.path().join(format!("out_{ext}"));
        extract_archive(&out_archive, &extract_dir, &cancel, &mut |_, _| {})
            .unwrap_or_else(|e| panic!("extract {fmt:?} failed: {e}"));
        let found_hello = walk_find_ci(&extract_dir, "hello.txt");
        assert!(
            found_hello.is_some(),
            "hello.txt not found after extracting {fmt:?} into {}",
            extract_dir.display()
        );
        assert_eq!(
            fs::read(found_hello.unwrap()).unwrap(),
            b"multi-format-payload"
        );
    }
}

fn walk_find_ci(root: &std::path::Path, target_name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(root).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = walk_find_ci(&p, target_name) {
                return Some(found);
            }
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(target_name))
        {
            return Some(p);
        }
    }
    None
}

#[test]
fn saving_settings_preserves_other_files_in_the_configuration_directory() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("config.json");
    let unrelated = profile.path().join("config.json.tmp");
    fs::write(&unrelated, b"another writer").unwrap();
    AppConfig::default().save(&path).unwrap();
    assert_eq!(fs::read(unrelated).unwrap(), b"another writer");
    let next = AppConfig {
        show_extensions: false,
        ..Default::default()
    };
    next.save(&path).unwrap();
    assert_eq!(AppConfig::load(&path), next);
}

#[test]
fn archive_creation_never_truncates_existing_files_or_publishes_on_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("data.txt");
    let zip = tmp.path().join("data.zip");
    fs::write(&source, b"original").unwrap();
    fs::write(&zip, b"existing archive").unwrap();
    let cancel = AtomicBool::new(false);
    for destination in [&zip, &source] {
        assert!(compress_to_zip(
            std::slice::from_ref(&source),
            destination,
            &cancel,
            &mut |_, _| {}
        )
        .is_err());
    }
    assert_eq!(fs::read(&source).unwrap(), b"original");
    assert_eq!(fs::read(&zip).unwrap(), b"existing archive");
    let cancelled = tmp.path().join("cancelled.zip");
    assert!(
        compress_to_zip(&[source], &cancelled, &cancel, &mut |_, _| {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        })
        .is_err()
    );
    assert!(!cancelled.exists());
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
}

#[test]
fn zip_extract_keeps_existing_files_untouched_and_avoids_partial_results() {
    let tmp = tempfile::tempdir().unwrap();
    let one = tmp.path().join("first.txt");
    let two = tmp.path().join("second.txt");
    let zip = tmp.path().join("files.zip");
    fs::write(&one, b"first").unwrap();
    fs::write(&two, b"second").unwrap();
    let cancel = AtomicBool::new(false);
    compress_to_zip(&[one, two], &zip, &cancel, &mut |_, _| {}).unwrap();
    let dest = tmp.path().join("extracted");
    fs::create_dir(&dest).unwrap();
    let existing = dest.join("second.txt");
    fs::write(&existing, b"keep").unwrap();
    assert!(extract_zip(&zip, &dest, &cancel, &mut |_, _| {}).is_err());
    assert_eq!(fs::read(existing).unwrap(), b"keep");
    assert!(!dest.join("first.txt").exists());
    let empty = tmp.path().join("empty");
    assert!(extract_zip(&zip, &empty, &cancel, &mut |_, _| {
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    })
    .is_err());
    assert!(!empty.join("first.txt").exists());
}

#[derive(Default)]
struct FakeRecycleBin {
    bin: PathBuf,
    next: std::cell::Cell<usize>,
}

impl FileOpBackend for FakeRecycleBin {
    fn copy(&self, sources: &[PathBuf], dest: &std::path::Path) -> FileOpOutcome<Transfer> {
        StdFsOpBackend.copy(sources, dest)
    }
    fn move_items(&self, sources: &[PathBuf], dest: &std::path::Path) -> FileOpOutcome<Transfer> {
        StdFsOpBackend.move_items(sources, dest)
    }
    fn relocate(&self, items: &[(PathBuf, PathBuf)]) -> FileOpOutcome<Transfer> {
        StdFsOpBackend.relocate(items)
    }
    fn rename(&self, source: &std::path::Path, name: &str) -> FileOpOutcome<UndoRecord> {
        StdFsOpBackend.rename(source, name)
    }
    fn delete_to_recycle(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer> {
        let mut items = Vec::new();
        for source in sources {
            let id = self.next.replace(self.next.get() + 1);
            fs::write(self.bin.join(format!("$I{id}")), b"meta")?;
            let target = self.bin.join(format!("$R{id}"));
            fs::rename(source, &target)?;
            items.push((source.clone(), target));
        }
        Ok(Transfer {
            completed: items.len(),
            record: Some(UndoRecord::Recycled { items }),
            cancelled: false,
        })
    }
    fn delete_permanent(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer> {
        StdFsOpBackend.delete_permanent(sources)
    }
    fn create_dir(&self, path: &std::path::Path) -> FileOpOutcome<UndoRecord> {
        StdFsOpBackend.create_dir(path)
    }
    fn create_file(&self, path: &std::path::Path) -> FileOpOutcome<UndoRecord> {
        StdFsOpBackend.create_file(path)
    }
}

fn fake_recycle_bin(root: &std::path::Path) -> FakeRecycleBin {
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    FakeRecycleBin {
        bin,
        ..FakeRecycleBin::default()
    }
}

#[test]
fn deleting_many_items_is_one_undo_step_that_survives_repeated_undo_and_redo() {
    let dir = tempfile::tempdir().unwrap();
    let backend = fake_recycle_bin(dir.path());
    let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
        .iter()
        .map(|name| dir.path().join(name))
        .collect();
    for file in &files {
        fs::write(file, b"data").unwrap();
    }
    let mut stack = UndoStack::new();
    let deleted = backend.delete_to_recycle(&files).unwrap();
    stack.push(deleted.record.unwrap());
    for _ in 0..3 {
        stack.undo(&backend).unwrap();
        assert!(files.iter().all(|file| file.is_file()));
        assert_eq!(fs::read_dir(&backend.bin).unwrap().count(), 0);
        stack.redo(&backend).unwrap();
        assert!(files.iter().all(|file| !file.exists()));
    }
}

#[test]
fn undoing_a_new_file_keeps_what_was_written_into_it() {
    let dir = tempfile::tempdir().unwrap();
    let backend = fake_recycle_bin(dir.path());
    let file = dir.path().join("notes.txt");
    let mut stack = UndoStack::new();
    stack.push(backend.create_file(&file).unwrap());
    fs::write(&file, b"a day of work").unwrap();
    stack.undo(&backend).unwrap();
    assert!(!file.exists());
    stack.redo(&backend).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"a day of work");
}

#[test]
fn undoing_a_copy_never_removes_a_folder_that_was_already_there() {
    let dir = tempfile::tempdir().unwrap();
    let backend = fake_recycle_bin(dir.path());
    let source = dir.path().join("photos");
    let dest = dir.path().join("dest");
    fs::create_dir_all(dest.join("photos")).unwrap();
    fs::create_dir(&source).unwrap();
    fs::write(source.join("new.jpg"), b"new").unwrap();
    fs::write(dest.join("photos").join("old.jpg"), b"old").unwrap();
    let mut stack = UndoStack::new();
    stack.push(backend.copy(&[source], &dest).unwrap().record.unwrap());
    assert!(!stack.can_undo());
    assert!(dest.join("photos").join("old.jpg").is_file());
}

#[test]
fn an_undo_whose_files_disappeared_does_not_block_older_steps() {
    let dir = tempfile::tempdir().unwrap();
    let backend = fake_recycle_bin(dir.path());
    let first = dir.path().join("first.txt");
    let second = dir.path().join("second.txt");
    let mut stack = UndoStack::new();
    stack.push(backend.create_file(&first).unwrap());
    stack.push(backend.create_file(&second).unwrap());
    fs::remove_file(&second).unwrap();
    assert!(stack.undo(&backend).is_err());
    stack.undo(&backend).unwrap();
    assert!(!first.exists());
}

#[test]
fn archives_keep_unicode_names_and_original_dates() {
    use explorer_core::{compress_archive, extract_archive, ArchiveFormat, CompressionLevel};
    use std::time::{Duration, SystemTime};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("dosar șțăî");
    let names = [
        "ș.txt",
        "日本.txt",
        "😀.txt",
        "é.txt",
        "@types.txt",
        "-x.txt",
    ];
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_752_580_800);
    fs::create_dir_all(root.join("gol ț")).unwrap();
    for name in names {
        let path = root.join(name);
        fs::write(&path, name).unwrap();
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
    }
    let cancel = AtomicBool::new(false);
    for format in ArchiveFormat::creatable_formats() {
        for level in CompressionLevel::all() {
            let ext = format.extension();
            let archive = dir.path().join(format!("arhivă {level:?}.{ext}"));
            let created = compress_archive(
                std::slice::from_ref(&root),
                &archive,
                *format,
                *level,
                &cancel,
                &mut |_, _| {},
            );
            if *format == ArchiveFormat::Iso {
                assert!(created.is_ok() == archive.exists());
                continue;
            }
            created.unwrap_or_else(|err| panic!("{format:?} {level:?}: {err}"));
            let out = dir.path().join(format!("out {ext} {level:?}"));
            extract_archive(&archive, &out, &cancel, &mut |_, _| {})
                .unwrap_or_else(|err| panic!("{format:?} {level:?}: {err}"));
            let restored = out.join("dosar șțăî");
            assert!(restored.join("gol ț").is_dir(), "{format:?}");
            for name in names {
                let path = restored.join(name);
                assert_eq!(fs::read(&path).unwrap(), name.as_bytes(), "{format:?}");
                assert_eq!(
                    fs::metadata(&path).unwrap().modified().unwrap(),
                    modified,
                    "{format:?}"
                );
            }
        }
    }
}

fn tar_header(name: &[u8], kind: u8, link: &[u8], size: usize) -> Vec<u8> {
    let mut block = vec![0u8; 512];
    block[..name.len()].copy_from_slice(name);
    block[100..107].copy_from_slice(b"0000644");
    block[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    block[136..147].copy_from_slice(b"00000000001");
    block[156] = kind;
    block[157..157 + link.len()].copy_from_slice(link);
    block[257..265].copy_from_slice(b"ustar\x0000");
    block[148..156].fill(b' ');
    let sum: u32 = block.iter().map(|b| u32::from(*b)).sum();
    block[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    block
}

#[test]
fn tar_links_and_escaping_names_are_rejected_and_raw_utf8_names_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let build = |headers: Vec<Vec<u8>>| {
        let archive = dir.path().join("test.tar");
        let mut bytes = headers.concat();
        bytes.resize(bytes.len() + 1024, 0);
        fs::write(&archive, bytes).unwrap();
        archive
    };
    let cases: [(&[u8], u8, &[u8]); 5] = [
        (b"link", b'2', b"C:\\Windows"),
        (b"hard", b'1', b"other"),
        (b"../escape.txt", b'0', b""),
        (b"/rooted.txt", b'0', b""),
        (b"file.txt:stream", b'0', b""),
    ];
    for (name, kind, link) in cases {
        let archive = build(vec![
            tar_header(b"fine.txt", b'0', b"", 0),
            tar_header(name, kind, link, 0),
        ]);
        let out = dir.path().join("rejected");
        let result = explorer_core::extract_archive(&archive, &out, &cancel, &mut |_, _| {});
        assert!(result.is_err(), "{}", String::from_utf8_lossy(name));
        assert!(!out.join("fine.txt").exists());
    }
    assert!(!dir.path().join("escape.txt").exists());
    let archive = build(vec![tar_header("poză ș.txt".as_bytes(), b'0', b"", 0)]);
    let out = dir.path().join("accepted");
    explorer_core::extract_archive(&archive, &out, &cancel, &mut |_, _| {}).unwrap();
    assert!(out.join("poză ș.txt").is_file());
}

#[test]
fn unreadable_settings_are_backed_up_before_defaults_replace_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, b"{ broken").unwrap();
    assert_eq!(AppConfig::load(&path), AppConfig::default());
    AppConfig::default().save(&path).unwrap();
    let backup = dir.path().join("config.backup.json");
    assert_eq!(fs::read(backup).unwrap(), b"{ broken");
}
