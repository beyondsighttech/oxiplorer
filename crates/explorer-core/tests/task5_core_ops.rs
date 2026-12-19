use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use explorer_core::archive::{compress_to_zip, extract_zip};
use explorer_core::cli::{is_virtual_clsid, parse_cli_args, CliCommand};
use explorer_core::config::{
    AppConfig, AppTarget, PinnedApp, StartMenuStyle, TaskbarStyle, ViewMode,
};
use explorer_core::nav::{Location, TabManager};
use explorer_core::ops::{FileOpBackend, StdFsOpBackend, UndoStack};
use explorer_core::{SortColumn, SortDirection, SortSpec};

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
        taskbar_pins: vec![PinnedApp {
            name: "Explorer".to_string(),
            target: AppTarget::Win32Path(PathBuf::from(r"D:\aakash\explorer\rexplorer.exe")),
        }],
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
        taskbar_style: TaskbarStyle::Uncluttered,
    };

    cfg.save(&cfg_path).expect("save config");
    let loaded = AppConfig::load(&cfg_path);
    assert_eq!(loaded, cfg);

    let missing = AppConfig::load(&dir.path().join("missing.json"));
    assert_eq!(missing.view_mode, ViewMode::Details);
    assert_eq!(missing.start_menu_style, StartMenuStyle::Win11);
    assert_eq!(missing.taskbar_style, TaskbarStyle::Standard);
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

    let shell_prev = parse_cli_args(["rexplorer.exe", "--shell", "--preview"].map(String::from));
    assert_eq!(shell_prev, CliCommand::Shell { preview: true });

    let set_def = parse_cli_args(["rexplorer.exe", "set-default-explorer"].map(String::from));
    assert_eq!(set_def, CliCommand::SetDefaultExplorer);

    assert_eq!(
        parse_cli_args(["rexplorer.exe", "--shell-install"].map(String::from)),
        CliCommand::ShellInstall
    );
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
    undo.push(rec);
    assert_eq!(fs::read(dest_dir.join("hello.txt")).unwrap(), b"world");

    let moved_dir = dir.path().join("moved");
    fs::create_dir(&moved_dir).expect("mkdir moved");
    let rec = backend
        .move_items(std::slice::from_ref(&file_a), &moved_dir)
        .expect("move");
    undo.push(rec);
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
