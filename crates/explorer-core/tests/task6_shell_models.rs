use std::path::PathBuf;

use explorer_core::config::AppTarget;
use explorer_core::recycle::{enumerate_recycle_bin_dir, parse_recycle_i_file};
use explorer_core::shell_model::{
    decode_shell_tray_data, is_startup_approved, AppBarEdge, AppBarManager, AppEntry, AppIndex,
    ScreenRect, TrayAction, TrayIconKey, TrayRegistry,
};

fn encode_utf16_le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((s.len() + 1) * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn test_recycle_parse_v1_v2_and_malformed() {
    // Version 1 (Vista/Win7): 24-byte header + fixed 520-byte UTF-16 path
    let mut v1 = Vec::new();
    v1.extend_from_slice(&1u64.to_le_bytes());
    v1.extend_from_slice(&4096u64.to_le_bytes());
    v1.extend_from_slice(&133_000_000_000_000_000u64.to_le_bytes());
    let mut path_buf = encode_utf16_le(r"C:\Users\aakash\old.txt");
    path_buf.resize(520, 0);
    v1.extend_from_slice(&path_buf);

    let (p1, sz1, ft1) = parse_recycle_i_file(&v1).expect("parse v1");
    assert_eq!(p1, PathBuf::from(r"C:\Users\aakash\old.txt"));
    assert_eq!(sz1, 4096);
    assert_eq!(ft1, 133_000_000_000_000_000);

    // Version 2 (Win10/11): 24-byte header + u32 char count + UTF-16LE path
    let path_v2 = r"D:\aakash\दस्तावेज़.pdf";
    let wide_v2: Vec<u16> = path_v2.encode_utf16().chain(std::iter::once(0)).collect();
    let mut v2 = Vec::new();
    v2.extend_from_slice(&2u64.to_le_bytes());
    v2.extend_from_slice(&98_765u64.to_le_bytes());
    v2.extend_from_slice(&133_500_000_000_000_000u64.to_le_bytes());
    v2.extend_from_slice(&(wide_v2.len() as u32).to_le_bytes());
    for u in wide_v2 {
        v2.extend_from_slice(&u.to_le_bytes());
    }

    let (p2, sz2, ft2) = parse_recycle_i_file(&v2).expect("parse v2");
    assert_eq!(p2, PathBuf::from(path_v2));
    assert_eq!(sz2, 98_765);
    assert_eq!(ft2, 133_500_000_000_000_000);

    // Malformed inputs must return Err without panic
    assert!(parse_recycle_i_file(&[]).is_err());
    assert!(parse_recycle_i_file(&[0u8; 10]).is_err());
    let mut bad_ver = v2.clone();
    bad_ver[..8].copy_from_slice(&99u64.to_le_bytes());
    assert!(parse_recycle_i_file(&bad_ver).is_err());

    let mut overflow = Vec::new();
    overflow.extend_from_slice(&2u64.to_le_bytes());
    overflow.extend_from_slice(&10u64.to_le_bytes());
    overflow.extend_from_slice(&10u64.to_le_bytes());
    overflow.extend_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse_recycle_i_file(&overflow).is_err());

    // Directory enumeration pairs $I with $R
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("$IABC123.pdf"), &v2).unwrap();
    std::fs::write(dir.path().join("$RABC123.pdf"), b"payload").unwrap();
    std::fs::write(dir.path().join("$IBAD.txt"), b"corrupt").unwrap();
    let items = enumerate_recycle_bin_dir(dir.path());
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].original_path, PathBuf::from(path_v2));
    assert_eq!(items[0].recycle_data_path, dir.path().join("$RABC123.pdf"));
}

#[test]
fn test_tray_decode_truncated_and_v1_v4_payloads() {
    // Build a v4 (cbSize = 956) SHELLTRAYDATA NIM_ADD packet for NVDA
    let mut pkt = vec![0u8; 8 + 956];
    pkt[0..4].copy_from_slice(&0x3475_3423u32.to_le_bytes()); // dwSignature
    pkt[4..8].copy_from_slice(&0u32.to_le_bytes()); // NIM_ADD
    pkt[8..12].copy_from_slice(&956u32.to_le_bytes()); // cbSize
    pkt[12..16].copy_from_slice(&0x0012_3456u32.to_le_bytes()); // hWnd
    pkt[16..20].copy_from_slice(&7u32.to_le_bytes()); // uID
    pkt[20..24].copy_from_slice(&(0x1u32 | 0x2 | 0x4 | 0x8).to_le_bytes()); // uFlags
    pkt[24..28].copy_from_slice(&0x8001u32.to_le_bytes()); // uCallbackMessage
    pkt[28..32].copy_from_slice(&0xABCDu32.to_le_bytes()); // hIcon
    let tip = encode_utf16_le("NVDA");
    pkt[32..32 + tip.len()].copy_from_slice(&tip);
    pkt[8 + 800..8 + 804].copy_from_slice(&4u32.to_le_bytes()); // uVersion

    let action = decode_shell_tray_data(&pkt).expect("decode v4 NIM_ADD");
    let mut reg = TrayRegistry::default();
    match &action {
        TrayAction::Add(state) => {
            assert_eq!(
                state.key,
                TrayIconKey {
                    hwnd: 0x0012_3456,
                    uid: 7
                }
            );
            assert_eq!(state.callback_msg, 0x8001);
            assert_eq!(state.tooltip, "NVDA");
        }
        other => panic!("expected Add, got {other:?}"),
    }
    reg.apply(action);
    assert_eq!(reg.items().len(), 1);

    // Build a v1 (cbSize = 152) NIM_MODIFY updating tooltip
    let mut v1 = vec![0u8; 8 + 152];
    v1[0..4].copy_from_slice(&0x3475_3423u32.to_le_bytes());
    v1[4..8].copy_from_slice(&1u32.to_le_bytes()); // NIM_MODIFY
    v1[8..12].copy_from_slice(&152u32.to_le_bytes());
    v1[12..16].copy_from_slice(&0x0012_3456u32.to_le_bytes());
    v1[16..20].copy_from_slice(&7u32.to_le_bytes());
    v1[20..24].copy_from_slice(&0x4u32.to_le_bytes()); // NIF_TIP only
    let tip2 = encode_utf16_le("NVDA 2026");
    v1[32..32 + tip2.len()].copy_from_slice(&tip2);
    reg.apply(decode_shell_tray_data(&v1).expect("decode v1 NIM_MODIFY"));
    assert_eq!(reg.items()[0].tooltip, "NVDA 2026");
    assert_eq!(reg.items()[0].callback_msg, 0x8001); // preserved on partial modify

    // NIM_DELETE removes entry
    let mut del = vec![0u8; 8 + 152];
    del[0..4].copy_from_slice(&0x3475_3423u32.to_le_bytes());
    del[4..8].copy_from_slice(&2u32.to_le_bytes()); // NIM_DELETE
    del[8..12].copy_from_slice(&152u32.to_le_bytes());
    del[12..16].copy_from_slice(&0x0012_3456u32.to_le_bytes());
    del[16..20].copy_from_slice(&7u32.to_le_bytes());
    reg.apply(decode_shell_tray_data(&del).expect("decode NIM_DELETE"));
    assert!(reg.items().is_empty());

    // Malformed / truncated / bad signature payloads return Err without panic
    assert!(decode_shell_tray_data(&[]).is_err());
    assert!(decode_shell_tray_data(&pkt[..20]).is_err());
    let mut bad_sig = pkt.clone();
    bad_sig[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    assert!(decode_shell_tray_data(&bad_sig).is_err());
}

#[test]
fn test_startup_approved_malformed_blobs() {
    assert!(is_startup_approved(&[
        0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
    ]));
    assert!(!is_startup_approved(&[
        0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
    ]));
    assert!(is_startup_approved(&[0x06, 0, 0, 0]));
    assert!(is_startup_approved(&[]));
    assert!(!is_startup_approved(&[0x01]));
}

#[test]
fn test_appbar_manager_stacking_and_removal() {
    let monitor = ScreenRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let mut mgr = AppBarManager::new(monitor, AppBarEdge::Bottom, 48);
    assert_eq!(
        mgr.taskbar_rect(),
        ScreenRect {
            left: 0,
            top: 1032,
            right: 1920,
            bottom: 1080
        }
    );
    assert_eq!(
        mgr.work_area(),
        ScreenRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032
        }
    );

    // Dock Windows Magnifier 120px at Top
    assert!(mgr.register(0x1001));
    let requested = ScreenRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 120,
    };
    let granted = mgr.set_pos(0x1001, AppBarEdge::Top, requested);
    assert_eq!(granted, requested);
    assert_eq!(
        mgr.work_area(),
        ScreenRect {
            left: 0,
            top: 120,
            right: 1920,
            bottom: 1032
        }
    );

    assert!(mgr.unregister(0x1001));
    assert_eq!(
        mgr.work_area(),
        ScreenRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032
        }
    );
}

#[test]
fn test_app_index_win32_and_uwp_ranking() {
    let index = AppIndex::new(vec![
        AppEntry {
            display_name: "Sticky Notes".to_string(),
            target: AppTarget::UwpAumid(
                "Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App".to_string(),
            ),
            keywords: "memo".to_string(),
            is_uwp: true,
        },
        AppEntry {
            display_name: "Notepad++".to_string(),
            target: AppTarget::Win32Path(PathBuf::from(
                r"C:\Program Files\Notepad++\notepad++.exe",
            )),
            keywords: "editor".to_string(),
            is_uwp: false,
        },
        AppEntry {
            display_name: "Notepad".to_string(),
            target: AppTarget::UwpAumid("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".to_string()),
            keywords: "text".to_string(),
            is_uwp: true,
        },
    ]);

    let results = index.search("note", 10);
    assert_eq!(results.len(), 3);
    assert!(
        results[0].display_name == "Notepad" && results[1].display_name == "Notepad++",
        "prefix matches must outrank substring matches: {results:?}"
    );
    assert_eq!(results[2].display_name, "Sticky Notes");
}
