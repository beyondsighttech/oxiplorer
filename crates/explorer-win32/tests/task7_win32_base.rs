use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use explorer_win32::icons::IconCache;
use explorer_win32::ipc::{start_ipc_server, try_send_to_existing, IpcMessage};
use explorer_win32::theme::detect_theme;
use explorer_win32::uia::{set_accessible_name, UiaAnnouncer};
use explorer_win32::window::{create_hidden_message_window, destroy_window, ComStaGuard};

#[test]
fn test_detect_theme_returns_valid_palette() {
    let theme = detect_theme();
    assert_ne!(theme.colors.window_bg, theme.colors.window_fg);
    if theme.high_contrast {
        assert!(!theme.use_custom_chrome());
    }
}

#[test]
fn test_icon_cache_extension_lookup() {
    let _com = ComStaGuard::init().expect("COM STA");
    let mut cache = IconCache::new(Arc::new(|_| {})).expect("IconCache::new");
    assert!(!cache.small_image_list().is_invalid());
    assert!(!cache.large_image_list().is_invalid());

    let dir_idx = cache.icon_index("", true, None, 0);
    let txt_idx_1 = cache.icon_index("txt", false, None, 1);
    let txt_idx_2 = cache.icon_index("TXT", false, None, 2);
    assert!(dir_idx >= 0);
    assert!(txt_idx_1 >= 0);
    assert_eq!(txt_idx_1, txt_idx_2);
}

#[test]
fn test_ipc_named_pipe_roundtrip() {
    let pipe_name = format!(r"\\.\pipe\rexplorer-test-{}", std::process::id());
    let (tx, rx) = mpsc::channel();
    let _server = start_ipc_server(
        pipe_name.clone(),
        Arc::new(move |msg| {
            let _ = tx.send(msg);
        }),
    )
    .expect("start_ipc_server");

    let sent = IpcMessage::OpenPath {
        path: Some(PathBuf::from(r"D:\aakash\explorer")),
        select: Some(PathBuf::from(r"D:\aakash\explorer\Cargo.toml")),
        new_window: false,
    };
    assert!(try_send_to_existing(&pipe_name, &sent));

    let received = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("server must receive IPC message");
    assert_eq!(received, sent);
}

#[test]
fn test_uia_announce_on_hidden_hwnd() {
    let _com = ComStaGuard::init().expect("COM STA");
    let hwnd = create_hidden_message_window("rexplorer_uia_test").expect("hidden hwnd");
    let _ = set_accessible_name(hwnd, "Test window");
    UiaAnnouncer::announce(hwnd, "Test announcement");
    destroy_window(hwnd);
}
