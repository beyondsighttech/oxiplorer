use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use explorer_core::{
    compress_archive_with_password, extract_archive_with_password, is_vault_path, lock_to_vault,
    unlock_from_vault, ArchiveFormat, CompressionLevel,
};

#[test]
fn locking_again_never_overwrites_a_vault_or_deletes_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("notes.txt");
    let vault = dir.path().join("notes.txt.oxivault");
    fs::write(&source, b"new notes").unwrap();
    fs::write(&vault, b"original vault").unwrap();
    assert!(lock_to_vault(&source, "a new password", true).is_err());
    assert!(
        explorer_core::lock_to_vault_with_wrapped_key(&source, &[1; 32], &[2; 16], true).is_err()
    );
    assert_eq!(fs::read(vault).unwrap(), b"original vault");
    assert_eq!(fs::read(source).unwrap(), b"new notes");
}

#[test]
fn wrapped_key_reader_rejects_incomplete_vaults_before_unlock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("truncated.oxivault");
    for bytes in [
        b"OXIVAULT\x01\x02\x00\x00\x00\x00".as_slice(),
        b"OXIVAULT\x01\x02\x01\x00\x00\x00k",
    ] {
        let mut data = bytes.to_vec();
        data.extend([0; 12]); // nonce only, no payload
        fs::write(&path, data).unwrap();
        assert!(explorer_core::read_vault_wrapped_key(&path).is_err());
    }
}

#[test]
fn missing_wrapped_key_keeps_the_original_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("notes.txt");
    fs::write(&source, b"notes").unwrap();
    assert!(explorer_core::lock_to_vault_with_wrapped_key(&source, &[1; 32], &[], true).is_err());
    assert_eq!(fs::read(source).unwrap(), b"notes");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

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
fn test_config_loads_legacy_shell_fields_and_defaults_win_key() {
    use explorer_core::{AppConfig, StartMenuStyle};

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.json");
    fs::write(
        &cfg_path,
        r#"{
            "start_menu_style": "ClassicWin7",
            "taskbar_style": "Uncluttered",
            "show_desktop": false,
            "taskbar_elements": { "show_clock": true }
        }"#,
    )
    .expect("write legacy config");

    let loaded = AppConfig::load(&cfg_path);
    assert_eq!(loaded.start_menu_style, StartMenuStyle::ClassicWin7);
    assert!(loaded.intercept_win_key);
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

#[test]
fn remote_ipv6_xml_entities_and_input_validation() {
    let ipv6 = explorer_core::parse_remote_url("ftp://[::1]:2121/files").expect("parse ipv6");
    assert_eq!(ipv6.display_url(), "ftp://[::1]:2121/files");

    let xml = r#"<D:multistatus xmlns:D="DAV:">
        <D:response><D:href>/dav/</D:href></D:response>
        <D:response>
            <D:href>/dav/R&amp;D%20Notes%20%26%20Specs.pdf</D:href>
            <D:propstat><D:prop><D:getcontentlength>42</D:getcontentlength></D:prop></D:propstat>
        </D:response>
    </D:multistatus>"#;
    let parsed = explorer_core::parse_webdav_propfind_xml(xml, "/dav/");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "R&D Notes & Specs.pdf");
    assert_eq!(parsed[0].size, 42);

    let mut bad_host = ipv6.clone();
    bad_host.host = "-oProxyCommand=bad".to_string();
    assert!(explorer_core::list_remote_directory(&bad_host).is_err());

    let mut bad_pass = ipv6;
    bad_pass.username = Some("alice".to_string());
    bad_pass.password = Some("pw\nurl = https://example.invalid".to_string());
    assert!(explorer_core::list_remote_directory(&bad_pass).is_err());
}

#[test]
fn remote_addresses_decode_escapes_and_survive_a_round_trip() {
    let url =
        explorer_core::parse_remote_url("ftp://ana%40firma:p%3Aw@host/My%20Docs/100%25").unwrap();
    assert_eq!(url.username.as_deref(), Some("ana@firma"));
    assert_eq!(url.password.as_deref(), Some("p:w"));
    assert_eq!(url.remote_path, "/My Docs/100%");
    let mut again = explorer_core::parse_remote_url(&url.display_url()).unwrap();
    assert!(again.password.is_none());
    again.password = url.password.clone();
    assert_eq!(again, url);
}

#[test]
fn names_sent_by_a_server_cannot_leave_the_download_folder() {
    let folder = Path::new(r"C:\Downloads");
    for name in [
        r"..\..\evil.exe",
        r"C:\Windows\evil.exe",
        r"\\server\share\x",
        "../evil",
        "..",
        "a:b",
        ".. ",
        "",
    ] {
        let target = folder.join(explorer_core::local_file_name(name));
        assert_eq!(target.parent(), Some(folder), "{name}");
        assert_eq!(target.components().count(), 4, "{name}");
    }
    assert_eq!(explorer_core::local_file_name("poză ș.jpg"), "poză ș.jpg");
}
