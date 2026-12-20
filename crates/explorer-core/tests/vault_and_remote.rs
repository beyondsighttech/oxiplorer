use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use explorer_core::{
    compress_archive_with_password, extract_archive_with_password, is_vault_path, lock_to_vault,
    unlock_from_vault, ArchiveFormat, CompressionLevel,
};

#[test]
fn test_vault_lock_unlock_file_and_wrong_password_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let secret = dir.path().join("notes.txt");
    fs::write(&secret, b"top secret password-protected content").unwrap();

    let vault_path = lock_to_vault(&secret, "my-strong-pass!42", true).expect("lock file");
    assert!(is_vault_path(&vault_path));
    assert!(vault_path.is_file());
    assert!(
        !secret.exists(),
        "original file should be removed when remove_original=true"
    );

    // Raw vault bytes must not contain plaintext.
    let raw = fs::read(&vault_path).unwrap();
    assert!(!raw.windows(10).any(|w| w == b"top secret"));

    // Wrong password must fail cleanly without creating output.
    let out_dir = dir.path().join("restored");
    let err = unlock_from_vault(&vault_path, "wrong-password", &out_dir, false);
    assert!(err.is_err(), "wrong password must be rejected");

    // Correct password restores exact file contents.
    let restored =
        unlock_from_vault(&vault_path, "my-strong-pass!42", &out_dir, false).expect("unlock file");
    assert_eq!(restored, out_dir.join("notes.txt"));
    assert_eq!(
        fs::read(&restored).unwrap(),
        b"top secret password-protected content"
    );
}

#[test]
fn test_vault_lock_unlock_folder_tree() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = dir.path().join("private_docs");
    fs::create_dir_all(folder.join("nested")).unwrap();
    fs::write(folder.join("a.txt"), b"alpha").unwrap();
    fs::write(folder.join("nested").join("b.bin"), b"\xDE\xAD\xBE\xEF").unwrap();

    let vault_path = lock_to_vault(&folder, "folder-pass-99", true).expect("lock folder");
    assert!(vault_path.is_file());
    assert!(!folder.exists());

    let out_dir = dir.path().join("out");
    let restored =
        unlock_from_vault(&vault_path, "folder-pass-99", &out_dir, true).expect("unlock folder");
    assert_eq!(restored, out_dir.join("private_docs"));
    assert!(
        !vault_path.exists(),
        "vault should be removed when remove_vault=true"
    );
    assert_eq!(fs::read(restored.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(
        fs::read(restored.join("nested").join("b.bin")).unwrap(),
        b"\xDE\xAD\xBE\xEF"
    );
}

#[test]
fn test_encrypted_zip_compress_and_extract_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("secret.txt");
    fs::write(&src, b"aes256-zip-payload").unwrap();

    let zip_path = dir.path().join("locked.zip");
    let cancel = AtomicBool::new(false);
    compress_archive_with_password(
        std::slice::from_ref(&src),
        &zip_path,
        ArchiveFormat::Zip,
        CompressionLevel::Normal,
        Some("zip-secret-123"),
        &cancel,
        &mut |_, _| {},
    )
    .expect("compress encrypted zip");
    assert!(zip_path.is_file());

    // Extracting without password or with wrong password must fail.
    let bad_out = dir.path().join("bad_out");
    assert!(
        extract_archive_with_password(&zip_path, &bad_out, None, &cancel, &mut |_, _| {}).is_err(),
        "encrypted zip without password must fail"
    );
    assert!(
        extract_archive_with_password(
            &zip_path,
            &bad_out,
            Some("wrong-pass"),
            &cancel,
            &mut |_, _| {}
        )
        .is_err(),
        "encrypted zip with wrong password must fail"
    );

    // Extracting with correct password succeeds.
    let ok_out = dir.path().join("ok_out");
    extract_archive_with_password(
        &zip_path,
        &ok_out,
        Some("zip-secret-123"),
        &cancel,
        &mut |_, _| {},
    )
    .expect("extract encrypted zip");
    assert_eq!(
        fs::read(ok_out.join("secret.txt")).unwrap(),
        b"aes256-zip-payload"
    );
    assert!(!is_vault_path(Path::new("locked.zip")));
}

#[test]
fn test_remote_url_parse_and_ftp_webdav_parsers() {
    use explorer_core::{
        parse_ftp_list, parse_remote_url, parse_webdav_propfind_xml, RemoteProtocol,
    };

    let ftp = parse_remote_url("ftp://alice@files.example.com:2121/pub/docs").expect("ftp");
    assert_eq!(ftp.protocol, RemoteProtocol::Ftp);
    assert_eq!(ftp.host, "files.example.com");
    assert_eq!(ftp.port, Some(2121));
    assert_eq!(ftp.username.as_deref(), Some("alice"));
    assert_eq!(ftp.remote_path, "/pub/docs");
    assert_eq!(
        ftp.parent_path().as_deref(),
        Some("/pub"),
        "parent of /pub/docs"
    );

    let sftp = parse_remote_url("sftp://bob@10.0.0.5/home/bob").expect("sftp");
    assert_eq!(sftp.protocol, RemoteProtocol::Sftp);
    assert_eq!(sftp.host, "10.0.0.5");
    assert_eq!(sftp.username.as_deref(), Some("bob"));
    assert_eq!(sftp.remote_path, "/home/bob");

    let dav =
        parse_remote_url("davs://cloud.example.org/remote.php/dav/files/aakash/").expect("davs");
    assert_eq!(dav.protocol, RemoteProtocol::WebDavs);
    assert_eq!(dav.host, "cloud.example.org");
    assert_eq!(dav.remote_path, "/remote.php/dav/files/aakash/");

    // Unix ls -l listing (FTP and SFTP)
    let unix_ls = "\
drwxr-xr-x   2 user group     4096 Jan 10 12:30 Projects
-rw-r--r--   1 user group    12345 Feb 14 08:15 report final.pdf
lrwxrwxrwx   1 user group       11 Mar 01 09:00 latest -> Projects
";
    let entries = parse_ftp_list(unix_ls);
    assert_eq!(entries.len(), 3);
    assert!(entries[0].is_dir && entries[0].name == "Projects");
    assert!(
        !entries[1].is_dir && entries[1].name == "report final.pdf" && entries[1].size == 12345
    );

    // WebDAV PROPFIND XML listing
    let dav_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/docs/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/docs/Sub%20Folder/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/docs/readme.txt</d:href>
    <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>4096</d:getcontentlength></d:prop></d:propstat>
  </d:response>
</d:multistatus>"#;
    let dav_entries = parse_webdav_propfind_xml(dav_xml, "/dav/docs/");
    assert_eq!(
        dav_entries.len(),
        2,
        "must skip self directory: {dav_entries:?}"
    );
    assert!(dav_entries[0].is_dir && dav_entries[0].name == "Sub Folder");
    assert!(
        !dav_entries[1].is_dir
            && dav_entries[1].name == "readme.txt"
            && dav_entries[1].size == 4096
    );
}

#[test]
fn test_config_taskbar_and_desktop_customization_roundtrip() {
    use explorer_core::{AppConfig, TaskbarElements};

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.json");
    let mut cfg = AppConfig::default();
    assert!(cfg.show_desktop);
    assert!(cfg.taskbar_elements.show_clock);
    assert!(cfg.taskbar_elements.show_volume);

    cfg.show_desktop = false;
    cfg.taskbar_elements = TaskbarElements {
        show_run_button: false,
        show_pinned_apps: false,
        show_running_windows: true,
        show_system_tray: true,
        show_volume: false,
        show_network: true,
        show_battery: false,
        show_keyboard: false,
        show_clock: true,
        show_desktop_button: false,
    };
    cfg.save(&cfg_path).expect("save config");
    let loaded = AppConfig::load(&cfg_path);
    assert!(!loaded.show_desktop);
    assert_eq!(loaded.taskbar_elements, cfg.taskbar_elements);
}

#[test]
fn test_vault_unlock_does_not_overwrite_existing_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("notes.txt");
    fs::write(&file, b"vault-original").unwrap();

    let vault = lock_to_vault(&file, "Pass#123", false).expect("lock keep original");
    // Modify the existing file on disk to prove unlock will not clobber it.
    fs::write(&file, b"newer-local-edit").unwrap();

    let restored = unlock_from_vault(&vault, "Pass#123", dir.path(), false).expect("unlock");
    assert_ne!(restored, file, "unlock must auto-rename on collision");
    assert_eq!(fs::read(&file).unwrap(), b"newer-local-edit");
    assert_eq!(fs::read(&restored).unwrap(), b"vault-original");
}

#[test]
fn test_sftp_inline_password_rejected_clearly() {
    let url = explorer_core::parse_remote_url("sftp://alice:secret@127.0.0.1/").expect("parse");
    let err = explorer_core::list_remote_directory(&url).expect_err("must reject inline password");
    assert!(
        err.to_string().contains("SSH key"),
        "expected clear SSH key error, got: {err}"
    );
}
