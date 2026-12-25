use std::path::PathBuf;

use explorer_core::config::AppTarget;
use explorer_core::recycle::{enumerate_recycle_bin_dir, parse_recycle_i_file};
use explorer_core::shell_model::{AppEntry, AppIndex};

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
