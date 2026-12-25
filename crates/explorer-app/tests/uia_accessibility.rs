//! Live Windows UI Automation (`IUIAutomation`) accessibility, keyboard-traversal,
//! empty-folder, 1,000,000-row virtual list, and `--shell --preview` smoke tests.

#![cfg(windows)]

use std::fs;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationGridPattern,
    TreeScope_Children, UIA_ButtonControlTypeId, UIA_EditControlTypeId, UIA_GridPatternId,
    UIA_IsGridPatternAvailablePropertyId, UIA_IsSelectionPatternAvailablePropertyId,
    UIA_ListControlTypeId, UIA_StatusBarControlTypeId, UIA_TabControlTypeId, UIA_TreeControlTypeId,
    UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_F4, VK_HOME, VK_RETURN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F6, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetMenu, GetMenuItemCount, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_CLOSE, WM_KEYDOWN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetGUIThreadInfo, GetMenuStringW, GetSubMenu, GetWindowTextW, IsWindow, SendMessageW,
    GUITHREADINFO, MF_BYPOSITION, WM_COMMAND, WM_HOTKEY, WM_INITMENUPOPUP, WM_SETTEXT,
};

static UIA_TEST_LOCK: Mutex<()> = Mutex::new(());

struct ComGuard;
impl ComGuard {
    fn init() -> Self {
        // SAFETY: Initializes STA COM for UI Automation client calls on this test thread.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: Matches `CoInitializeEx` on this test thread.
        unsafe { CoUninitialize() };
    }
}

struct ChildGuard(Option<Child>, TempDir);
impl ChildGuard {
    fn spawn(cmd: &mut Command) -> Self {
        // Keep tests independent of the real user's settings and MRU.
        let profile = TempDir::new().expect("temporary app data");
        let child = cmd
            .env("APPDATA", profile.path())
            .spawn()
            .expect("spawn oxiplorer.exe");
        Self(Some(child), profile)
    }

    fn id(&self) -> u32 {
        self.0.as_ref().expect("child live").id()
    }

    fn close_and_wait_exit_zero(&mut self, hwnd: HWND, timeout: Duration) {
        // SAFETY: Requests clean shutdown via `WM_CLOSE`.
        let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        let deadline = Instant::now() + timeout;
        let child = self.0.as_mut().expect("child live");
        loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                assert!(
                    status.success(),
                    "rexplorer.exe exited with non-zero status: {status:?}"
                );
                self.0 = None;
                return;
            }
            assert!(
                Instant::now() < deadline,
                "rexplorer.exe did not exit cleanly within {timeout:?} after WM_CLOSE"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn find_window_for_pid_opt_vis(
    pid: u32,
    expected_class: &str,
    require_visible: bool,
    timeout: Duration,
) -> HWND {
    struct Search {
        pid: u32,
        class_name: String,
        require_visible: bool,
        found: Option<HWND>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: Valid pointer to stack-allocated `Search`.
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut wpid = 0u32;
        // SAFETY: Queries window owning process ID.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut wpid)) };
        if wpid != s.pid || (s.require_visible && !unsafe { IsWindowVisible(hwnd) }.as_bool()) {
            return BOOL(1);
        }
        let mut buf = [0u16; 128];
        // SAFETY: Reads window class name.
        let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        let cls = String::from_utf16_lossy(&buf[..len]);
        if cls == s.class_name {
            s.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let mut s = Search {
            pid,
            class_name: expected_class.to_string(),
            require_visible,
            found: None,
        };
        // SAFETY: Enumerates top-level windows with stack `Search` pointer.
        let _ = unsafe { EnumWindows(Some(enum_cb), LPARAM(&mut s as *mut Search as isize)) };
        if let Some(hwnd) = s.found {
            return hwnd;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out finding window class '{expected_class}' for PID {pid}");
}

fn find_window_for_pid(pid: u32, expected_class: &str, timeout: Duration) -> HWND {
    find_window_for_pid_opt_vis(pid, expected_class, true, timeout)
}

fn create_uia() -> IUIAutomation {
    // SAFETY: Standard Windows `CUIAutomation` COM creation.
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
        .expect("CoCreateInstance(CUIAutomation)")
}

fn direct_children_info(
    uia: &IUIAutomation,
    root: &IUIAutomationElement,
) -> Vec<(UIA_CONTROLTYPE_ID, String, IUIAutomationElement)> {
    // SAFETY: Queries direct UIA children (safe O(1) even when ListView has 1,000,000 virtual rows).
    let cond = unsafe { uia.CreateTrueCondition() }.expect("CreateTrueCondition");
    let arr = unsafe { root.FindAll(TreeScope_Children, &cond) }.expect("FindAll children");
    let len = unsafe { arr.Length() }.expect("arr.Length");
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        let el = unsafe { arr.GetElement(i) }.expect("GetElement");
        let ct = unsafe { el.CurrentControlType() }.unwrap_or(UIA_CONTROLTYPE_ID(0));
        let name = unsafe { el.CurrentName() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        out.push((ct, name, el));
    }
    out
}

fn wait_grid_row_count(
    list_el: &IUIAutomationElement,
    expected: i32,
    timeout: Duration,
) -> IUIAutomationGridPattern {
    let deadline = Instant::now() + timeout;
    loop {
        // SAFETY: Queries standard `IUIAutomationGridPattern` on `SysListView32`.
        let diag = match unsafe {
            list_el.GetCurrentPatternAs::<IUIAutomationGridPattern>(UIA_GridPatternId)
        } {
            Ok(grid) => match unsafe { grid.CurrentRowCount() } {
                Ok(rows) if rows == expected => return grid,
                Ok(rows) => format!("GridPattern RowCount={rows}"),
                Err(e) => format!("CurrentRowCount err={e:?}"),
            },
            Err(e) => {
                // SAFETY: Diagnostic UIA property queries on live `list_el`.
                let nat = unsafe { list_el.CurrentNativeWindowHandle() }
                    .map(|h| h.0 as usize)
                    .unwrap_or(0);
                // SAFETY: Read-only UIA pattern availability query.
                let g = unsafe {
                    list_el.GetCurrentPropertyValue(UIA_IsGridPatternAvailablePropertyId)
                };
                // SAFETY: Read-only UIA pattern availability query.
                let s = unsafe {
                    list_el.GetCurrentPropertyValue(UIA_IsSelectionPatternAvailablePropertyId)
                };
                format!("GetCurrentPatternAs(Grid) err={e:?}, hwnd=0x{nat:x}, grid={g:?} sel={s:?}")
            }
        };
        assert!(
            Instant::now() < deadline,
            "timed out waiting for File list IGridProvider RowCount == {expected} (last: {diag})"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn test_uia_explorer_controls_and_keyboard_traversal() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();

    let tmp = TempDir::new().expect("tempdir");
    fs::write(tmp.path().join("alpha.txt"), b"hello").unwrap();
    fs::write(tmp.path().join("beta.rs"), b"fn main() {}").unwrap();
    fs::write(tmp.path().join("gamma.pdf"), b"%PDF").unwrap();
    fs::create_dir(tmp.path().join("folder_a")).unwrap();
    fs::write(tmp.path().join("दस्तावेज़.txt"), b"unicode").unwrap();

    let exe = env!("CARGO_BIN_EXE_oxiplorer");
    let mut child = ChildGuard::spawn(
        Command::new(exe)
            .arg("--new-window")
            .arg(tmp.path().as_os_str()),
    );
    let hwnd = find_window_for_pid(child.id(), "OxiPlorerMainWindow", Duration::from_secs(10));

    let uia = create_uia();
    // SAFETY: Wraps live top-level HWND in a UIA element.
    let root = unsafe { uia.ElementFromHandle(hwnd) }.expect("ElementFromHandle");
    let children = direct_children_info(&uia, &root);

    let find_ctrl = |ct: UIA_CONTROLTYPE_ID, expected_name: &str| -> IUIAutomationElement {
        children
            .iter()
            .find(|(c, n, _)| *c == ct && n == expected_name)
            .map(|(_, _, el)| el.clone())
            .unwrap_or_else(|| {
                let dump: Vec<String> = children
                    .iter()
                    .map(|(c, n, _)| format!("({:?}, {:?})", c.0, n))
                    .collect();
                panic!(
                    "missing UIA control ({:?}, {:?}); found direct children: [{}]",
                    ct.0,
                    expected_name,
                    dump.join(", ")
                );
            })
    };

    let _tabs = find_ctrl(UIA_TabControlTypeId, "Tabs");
    let _new_tab = find_ctrl(UIA_ButtonControlTypeId, "New tab");
    let _close_tab = find_ctrl(UIA_ButtonControlTypeId, "Close tab");
    let _back = find_ctrl(UIA_ButtonControlTypeId, "Back");
    let _fwd = find_ctrl(UIA_ButtonControlTypeId, "Forward");
    let _up = find_ctrl(UIA_ButtonControlTypeId, "Up");
    let _refresh = find_ctrl(UIA_ButtonControlTypeId, "Refresh");
    let _addr = find_ctrl(UIA_EditControlTypeId, "Address bar");
    let _search = find_ctrl(UIA_EditControlTypeId, "Search current folder");
    let _nav = find_ctrl(UIA_TreeControlTypeId, "Navigation pane");
    let list_el = find_ctrl(UIA_ListControlTypeId, "File list");
    let _status = find_ctrl(UIA_StatusBarControlTypeId, "Status bar");

    // Verify native Win32 menu bar (File, Edit, View, Go, Tools, Help) is attached.
    // SAFETY: Read-only query of menu bar handle and top-level item count on live window.
    let menu_count = unsafe {
        let hmenu = GetMenu(hwnd);
        assert!(
            !hmenu.0.is_null(),
            "Explorer window must expose native menu bar"
        );
        GetMenuItemCount(hmenu)
    };
    assert_eq!(
        menu_count, 6,
        "expected 6 top-level menus (File/Edit/View/Go/Tools/Help)"
    );

    // Verify every direct named control reports a non-empty CurrentName.
    for (ct, name, _) in &children {
        if *ct == UIA_TabControlTypeId
            || *ct == UIA_EditControlTypeId
            || *ct == UIA_TreeControlTypeId
            || *ct == UIA_ListControlTypeId
            || *ct == UIA_StatusBarControlTypeId
        {
            assert!(
                !name.trim().is_empty(),
                "control type {:?} had empty UIA name",
                ct.0
            );
        }
    }

    // Verify 5 items loaded and folder_a is first (folders-first natural sort).
    let grid = wait_grid_row_count(&list_el, 5, Duration::from_secs(5));
    // SAFETY: Fetches row 0 cell 0 from virtual ListView GridPattern.
    let row0 = unsafe { grid.GetItem(0, 0) }.expect("GridPattern::GetItem(0, 0)");
    let row0_name = unsafe { row0.CurrentName() }
        .expect("row0 CurrentName")
        .to_string();
    assert_eq!(row0_name, "folder_a", "folders must sort before files");

    // Send F6 and Tab keystrokes and confirm window stays responsive without focus trapping.
    // SAFETY: Posts keydown messages and verifies window responds promptly via `SendMessageTimeoutW`.
    unsafe {
        let _ = PostMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_F6.0 as usize), LPARAM(0));
        let _ = PostMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_TAB.0 as usize), LPARAM(0));
        let mut res = 0usize;
        let ok = SendMessageTimeoutW(
            hwnd,
            0,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            2_000,
            Some(&mut res as *mut usize),
        );
        assert_ne!(ok.0, 0, "Explorer window hung during keyboard traversal");
    }

    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn test_uia_empty_folder_and_1m_virtual_rows_no_hang() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let exe = env!("CARGO_BIN_EXE_oxiplorer");
    let uia = create_uia();

    // 1) Empty folder -> RowCount == 0 and clean close.
    let empty_dir = TempDir::new().expect("empty tempdir");
    let mut empty_child = ChildGuard::spawn(
        Command::new(exe)
            .arg("--new-window")
            .arg(empty_dir.path().as_os_str()),
    );
    let empty_hwnd = find_window_for_pid(
        empty_child.id(),
        "OxiPlorerMainWindow",
        Duration::from_secs(10),
    );
    // SAFETY: Wraps live empty-folder Explorer HWND in a UIA element.
    let empty_root = unsafe { uia.ElementFromHandle(empty_hwnd) }.expect("ElementFromHandle");
    let empty_list = direct_children_info(&uia, &empty_root)
        .into_iter()
        .find(|(ct, n, _)| *ct == UIA_ListControlTypeId && n == "File list")
        .expect("File list in empty folder")
        .2;
    let _ = wait_grid_row_count(&empty_list, 0, Duration::from_secs(5));
    empty_child.close_and_wait_exit_zero(empty_hwnd, Duration::from_secs(5));

    // 2) 1,000,000 synthetic virtual rows -> RowCount == 1_000_000 in < 2 s and GetItem(500_000, 0) works without hang.
    let start = Instant::now();
    let mut big_child =
        ChildGuard::spawn(Command::new(exe).arg("--new-window").arg("--synthetic-1m"));
    let big_hwnd = find_window_for_pid(
        big_child.id(),
        "OxiPlorerMainWindow",
        Duration::from_secs(10),
    );
    // SAFETY: Wraps live 1M-row Explorer HWND in a UIA element.
    let big_root = unsafe { uia.ElementFromHandle(big_hwnd) }.expect("ElementFromHandle 1M");
    let big_list = direct_children_info(&uia, &big_root)
        .into_iter()
        .find(|(ct, n, _)| *ct == UIA_ListControlTypeId && n == "File list")
        .expect("File list in 1M window")
        .2;

    let grid = wait_grid_row_count(&big_list, 1_000_000, Duration::from_secs(8));
    let ready_elapsed = start.elapsed();
    let max_ready = if cfg!(debug_assertions) {
        Duration::from_secs(8)
    } else {
        Duration::from_secs(4)
    };
    assert!(
        ready_elapsed < max_ready,
        "1M synthetic window took too long to expose 1,000,000 UIA rows: {ready_elapsed:?}"
    );

    // Query row 500,000 directly via IGridProvider and verify instant non-empty accessible name.
    let q_start = Instant::now();
    // SAFETY: Queries virtual row 500,000 via `IUIAutomationGridPattern`.
    let mid_item = unsafe { grid.GetItem(500_000, 0) }.expect("GetItem(500_000, 0)");
    let mid_name = unsafe { mid_item.CurrentName() }
        .expect("mid_item CurrentName")
        .to_string();
    let q_elapsed = q_start.elapsed();
    assert!(
        !mid_name.trim().is_empty(),
        "row 500,000 returned empty accessible name"
    );
    assert!(
        q_elapsed < Duration::from_secs(2),
        "GetItem(500_000, 0) hung or was slow: {q_elapsed:?}"
    );
    eprintln!(
        "[uia 1M] 1,000,000 virtual rows ready in {:.1} ms; GetItem(500_000, 0) = {:?} in {:.1} ms",
        ready_elapsed.as_secs_f64() * 1000.0,
        mid_name,
        q_elapsed.as_secs_f64() * 1000.0
    );

    // The message handler must schedule the expensive work instead of blocking typing.
    let search = control_hwnd(&child_control(&uia, big_hwnd, "Search current folder"));
    let mut slowest = Duration::ZERO;
    for text in ["file_", "file_1", "", "file_99999"] {
        let started = Instant::now();
        set_text(search, text);
        slowest = slowest.max(started.elapsed());
    }
    eprintln!("[uia 1M] slowest filter input returned in {slowest:?}");
    assert!(
        slowest < Duration::from_millis(250),
        "typing blocked on filtering for {slowest:?}"
    );
    let filtered = wait_grid_row_count(&big_list, 10, Duration::from_secs(15));
    send_command(big_hwnd, 2429);
    wait_until("descending result names", || {
        unsafe { filtered.GetItem(0, 0).and_then(|el| el.CurrentName()) }
            .is_ok_and(|name| name.to_string().contains("file_999999"))
    });
    set_text(search, "");
    let _grid = wait_grid_row_count(&big_list, 1_000_000, Duration::from_secs(12));
    big_child.close_and_wait_exit_zero(big_hwnd, Duration::from_secs(5));
}

fn start_companion(config: explorer_core::AppConfig) -> (ChildGuard, HWND) {
    let profile = TempDir::new().unwrap();
    config
        .save(&profile.path().join("oxiplorer/config.json"))
        .unwrap();
    let process = Command::new(env!("CARGO_BIN_EXE_oxiplorer"))
        .arg("--start-menu")
        .env("APPDATA", profile.path())
        .spawn()
        .unwrap();
    let child = ChildGuard(Some(process), profile);
    let host = find_window_for_pid_opt_vis(
        child.id(),
        "OxiPlorerStartHost",
        false,
        Duration::from_secs(10),
    );
    (child, host)
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(35));
    }
}

fn child_control(uia: &IUIAutomation, hwnd: HWND, name: &str) -> IUIAutomationElement {
    // SAFETY: These tests own the child process and query a live window.
    let root = unsafe { uia.ElementFromHandle(hwnd) }.unwrap();
    let children = direct_children_info(uia, &root);
    children
        .iter()
        .find(|(_, n, _)| n == name)
        .map(|(_, _, el)| el.clone())
        .unwrap_or_else(|| {
            panic!(
                "Missing {name}, found {:?}",
                children.iter().map(|(_, n, _)| n).collect::<Vec<_>>()
            )
        })
}

fn control_hwnd(el: &IUIAutomationElement) -> HWND {
    // SAFETY: These are native controls on our child window.
    let hwnd = unsafe { el.CurrentNativeWindowHandle() }.unwrap();
    assert!(!hwnd.0.is_null());
    hwnd
}

fn focused_control(hwnd: HWND) -> HWND {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Read only the test window's UI thread, independent of the foreground app.
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        assert_ne!(tid, 0);
        GetGUIThreadInfo(tid, &mut info).expect("GetGUIThreadInfo");
    }
    info.hwndFocus
}

fn press(hwnd: HWND, key: VIRTUAL_KEY) {
    // SAFETY: Target only our test window. No global input injection.
    unsafe { PostMessageW(hwnd, WM_KEYDOWN, WPARAM(key.0 as usize), LPARAM(1)) }.unwrap();
}

fn send_command(hwnd: HWND, id: usize) {
    // SAFETY: Native menu commands have no pointer parameters.
    unsafe { PostMessageW(hwnd, WM_COMMAND, WPARAM(id), LPARAM(0)) }.unwrap();
}

fn set_text(hwnd: HWND, value: &str) {
    let wide = explorer_win32::window::to_wide(value);
    // SAFETY: WM_SETTEXT is marshalled synchronously by USER32.
    assert_ne!(
        unsafe { SendMessageW(hwnd, WM_SETTEXT, WPARAM(0), LPARAM(wide.as_ptr() as isize)) }.0,
        0
    );
}

fn open_folder(
    uia: &IUIAutomation,
    folder: &std::path::Path,
    count: i32,
) -> (ChildGuard, HWND, HWND) {
    let child = ChildGuard::spawn(
        Command::new(env!("CARGO_BIN_EXE_oxiplorer"))
            .arg("--new-window")
            .arg(folder),
    );
    let hwnd = find_window_for_pid(child.id(), "OxiPlorerMainWindow", Duration::from_secs(10));
    let list = child_control(uia, hwnd, "File list");
    let _grid = wait_grid_row_count(&list, count, Duration::from_secs(8));
    let list = control_hwnd(&list);
    wait_until("initial file list focus", || focused_control(hwnd) == list);
    (child, hwnd, list)
}

#[test]
fn keyboard_address_bar_opens_drive_root_and_returns_focus() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 0);
    let address = control_hwnd(&child_control(&uia, hwnd, "Address bar"));
    press(list, VK_F4);
    wait_until("F4 address focus", || focused_control(hwnd) == address);
    let drive = if std::path::Path::new(r"D:\").is_dir() {
        "d:"
    } else {
        "c:"
    };
    set_text(address, drive);
    press(address, VK_RETURN);
    wait_until("Enter restores file list focus", || {
        focused_control(hwnd) == list
    });
    let list_el = child_control(&uia, hwnd, "File list");
    // SAFETY: Check that the actual root is populated, without inspecting the user's file names.
    let grid =
        unsafe { list_el.GetCurrentPatternAs::<IUIAutomationGridPattern>(UIA_GridPatternId) }
            .unwrap();
    wait_until("nonempty drive root", || {
        unsafe { grid.CurrentRowCount() }.unwrap_or(0) > 0
    });
    assert!(!child.1.path().join("oxiplorer/config.json").exists());
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

fn menu_labels(hwnd: HWND, index: i32) -> Vec<String> {
    // SAFETY: Read the native menu of this test process after updating its popup state.
    unsafe {
        let menu = GetSubMenu(GetMenu(hwnd), index);
        assert!(!menu.0.is_null());
        SendMessageW(
            hwnd,
            WM_INITMENUPOPUP,
            WPARAM(menu.0 as usize),
            LPARAM(index as isize),
        );
        (0..GetMenuItemCount(menu))
            .filter_map(|i| {
                let mut text = [0u16; 256];
                let len = GetMenuStringW(menu, i as u32, Some(&mut text), MF_BYPOSITION);
                (len > 0).then(|| String::from_utf16_lossy(&text[..len as usize]).replace('&', ""))
            })
            .collect()
    }
}

#[test]
fn ordinary_files_have_no_protection_actions_but_zip_keeps_its_optional_password() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("notes.txt"), b"notes").unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 1);
    let tools = menu_labels(hwnd, 4);
    assert!(
        !tools
            .iter()
            .any(|s| s.contains("Protect") || s.contains("Vault")),
        "{tools:?}"
    );
    send_command(hwnd, 2210);
    let dlg = find_window_for_pid(
        child.id(),
        "OxiPlorerCompressDialog",
        Duration::from_secs(5),
    );
    let password = child_control(&uia, dlg, "Optional password for AES-256 ZIP encryption");
    // SAFETY: UIA must expose a masked field to assistive technology.
    assert!(unsafe { password.CurrentIsPassword() }.unwrap().as_bool());
    assert!(unsafe { password.CurrentIsEnabled() }.unwrap().as_bool());
    let name = control_hwnd(&child_control(&uia, dlg, "Archive file name"));
    wait_until("archive name focus", || focused_control(dlg) == name);
    let format = control_hwnd(&child_control(&uia, dlg, "Archive format"));
    press(name, VK_TAB);
    wait_until("archive format focus", || focused_control(dlg) == format);
    press(format, VK_DOWN);
    wait_until("password disabled for non-ZIP", || {
        !unsafe { password.CurrentIsEnabled() }.unwrap().as_bool()
    });
    press(format, VK_HOME);
    wait_until("password enabled on ZIP", || {
        unsafe { password.CurrentIsEnabled() }.unwrap().as_bool()
    });
    press(format, VK_ESCAPE);
    wait_until("list focus after Cancel", || focused_control(hwnd) == list);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn view_and_tools_menus_name_the_next_action() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, _) = open_folder(&uia, tmp.path(), 0);
    for (index, id, first, next) in [
        (2, 2430, "Show hidden files", "Hide hidden files"),
        (4, 2451, "Switch to Classic", "Switch to Windows 11"),
    ] {
        let before = menu_labels(hwnd, index);
        assert_eq!(
            before.iter().filter(|s| s.starts_with(first)).count(),
            1,
            "{before:?}"
        );
        send_command(hwnd, id);
        wait_until(next, || {
            menu_labels(hwnd, index).iter().any(|s| s.starts_with(next))
        });
        let after = menu_labels(hwnd, index);
        assert!(!after.iter().any(|s| s.starts_with(first)), "{after:?}");
    }
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn arrow_navigation_and_refresh_preserve_the_selected_file() {
    use windows::Win32::UI::Controls::{LVM_GETNEXTITEM, LVNI_FOCUSED};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F5;
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
        fs::write(tmp.path().join(name), b"notes").unwrap();
    }
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 3);
    let row = || unsafe { SendMessageW(list, LVM_GETNEXTITEM, WPARAM(usize::MAX), LPARAM(LVNI_FOCUSED as isize)) }.0;
    press(list, VK_DOWN);
    wait_until("beta selected", || row() == 1);
    fs::write(tmp.path().join("a.txt"), b"inserted before alpha").unwrap();
    press(list, VK_F5);
    let _grid = wait_grid_row_count(
        &child_control(&uia, hwnd, "File list"),
        4,
        Duration::from_secs(5),
    );
    wait_until("beta still has focus after F5", || row() == 2);
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn inline_rename_starts_with_the_real_filename_and_keeps_the_extension() {
    use windows::Win32::UI::Accessibility::{IUIAutomationValuePattern, UIA_ValuePatternId};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F2;
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let original = tmp.path().join("simple.txt");
    fs::write(&original, b"notes").unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 1);
    press(list, VK_F2);
    wait_until("rename edit", || focused_control(hwnd) != list);
    let edit = focused_control(hwnd);
    let el = unsafe { uia.ElementFromHandle(edit) }.unwrap();
    assert_eq!(
        unsafe { el.CurrentName() }.unwrap().to_string(),
        "Rename item"
    );
    let text =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }.unwrap();
    assert_eq!(
        unsafe { text.CurrentValue() }.unwrap().to_string(),
        "simple.txt"
    );
    set_text(edit, "नया.txt");
    press(edit, VK_RETURN);
    let new_path = tmp.path().join("नया.txt");
    wait_until("inline rename completed", || new_path.exists());
    assert_eq!(fs::read(&new_path).unwrap(), b"notes");
    assert!(!original.exists());
    wait_until("list regains focus after rename", || {
        focused_control(hwnd) == list
    });
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

#[test]
fn classic_start_menu_run_dialog_cancel_and_open_folder_with_spaces() {
    use explorer_core::{AppConfig, StartMenuStyle};
    use windows::Win32::UI::WindowsAndMessaging::BM_CLICK;

    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let (mut child, host) = start_companion(AppConfig {
        start_menu_style: StartMenuStyle::ClassicWin7,
        intercept_win_key: false,
        ..AppConfig::default()
    });

    // Open Classic Start Menu -> Run... -> Tab to Cancel -> Enter cancels cleanly.
    unsafe { PostMessageW(host, WM_HOTKEY, WPARAM(201), LPARAM(0)) }.unwrap();
    let sm = find_window_for_pid(child.id(), "OxiPlorerStartMenu", Duration::from_secs(5));
    let run_btn = control_hwnd(&child_control(&uia, sm, "Run..."));
    unsafe { PostMessageW(run_btn, BM_CLICK, WPARAM(0), LPARAM(0)) }.unwrap();
    let dlg = find_window_for_pid(child.id(), "OxiPlorerRunDialog", Duration::from_secs(5));
    let cancel = control_hwnd(&child_control(&uia, dlg, "Cancel"));
    let first = focused_control(dlg);
    press(first, VK_TAB);
    wait_until("Run as admin checkbox focus", || {
        focused_control(dlg) != first
    });
    let check = focused_control(dlg);
    press(check, VK_TAB);
    wait_until("OK button focus", || focused_control(dlg) != check);
    press(focused_control(dlg), VK_TAB);
    wait_until("Cancel button focus", || focused_control(dlg) == cancel);
    press(cancel, VK_RETURN);
    wait_until("Cancel closes Run without launching anything", || {
        !unsafe { IsWindow(dlg) }.as_bool()
    });

    // Open Run... again and launch a folder with spaces and Unicode inside OxiPlorer.
    let folder = child.1.path().join("नया folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("sample.txt"), b"sample").unwrap();
    unsafe { PostMessageW(host, WM_HOTKEY, WPARAM(201), LPARAM(0)) }.unwrap();
    let sm2 = find_window_for_pid(child.id(), "OxiPlorerStartMenu", Duration::from_secs(5));
    let run_btn2 = control_hwnd(&child_control(&uia, sm2, "Run..."));
    unsafe { PostMessageW(run_btn2, BM_CLICK, WPARAM(0), LPARAM(0)) }.unwrap();
    let dlg2 = find_window_for_pid(child.id(), "OxiPlorerRunDialog", Duration::from_secs(5));
    let combo = control_hwnd(&child_control(&uia, dlg2, "Open command"));
    set_text(combo, folder.to_str().unwrap());
    press(combo, VK_RETURN);
    let hwnd = find_window_for_pid(child.id(), "OxiPlorerMainWindow", Duration::from_secs(5));
    wait_until("Run opens the requested folder", || {
        window_text(hwnd).starts_with("नया folder")
    });
    let list = child_control(&uia, hwnd, "File list");
    let _grid = wait_grid_row_count(&list, 1, Duration::from_secs(5));
    assert_eq!(control_hwnd(&list), focused_control(hwnd));
    child.close_and_wait_exit_zero(host, Duration::from_secs(5));
}

#[test]
fn go_menu_reopens_closed_tabs_and_pins_current_folder_once() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, _) = open_folder(&uia, tmp.path(), 0);
    assert!(menu_labels(hwnd, 3)
        .iter()
        .any(|s| s.starts_with("Pin current folder")));
    send_command(hwnd, 2446);
    wait_until("unpin command", || {
        menu_labels(hwnd, 3)
            .iter()
            .any(|s| s.starts_with("Unpin current folder"))
    });
    let cfg = child.1.path().join("oxiplorer/config.json");
    wait_until("one Quick Access pin", || {
        explorer_core::AppConfig::load(&cfg).quick_access == [tmp.path()]
    });
    send_command(hwnd, 2002);
    send_command(hwnd, 2440);
    wait_until("This PC tab", || window_text(hwnd).starts_with("This PC"));
    send_command(hwnd, 2003);
    wait_until("previous tab", || !window_text(hwnd).starts_with("This PC"));
    send_command(hwnd, 2405);
    wait_until("reopened This PC tab", || {
        window_text(hwnd).starts_with("This PC")
    });
    send_command(hwnd, 2101);
    wait_until("history restored", || {
        window_text(hwnd).starts_with(
            &tmp.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string(),
        )
    });
    send_command(hwnd, 2446);
    wait_until("removed Quick Access pin", || {
        explorer_core::AppConfig::load(&cfg).quick_access.is_empty()
    });
    assert!(tmp.path().is_dir());
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn command_search_filters_and_executes_one_native_command() {
    use windows::Win32::UI::WindowsAndMessaging::LB_GETCOUNT;
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, _) = open_folder(&uia, tmp.path(), 0);
    assert!(menu_labels(hwnd, 4)
        .iter()
        .any(|s| s.starts_with("Find a command")));
    send_command(hwnd, 2459);
    let dlg = find_window_for_pid(child.id(), "OxiPlorerCommandSearch", Duration::from_secs(5));
    let query = control_hwnd(&child_control(&uia, dlg, "Find a command"));
    let results = control_hwnd(&child_control(&uia, dlg, "Matching commands"));
    let count = || unsafe { SendMessageW(results, LB_GETCOUNT, WPARAM(0), LPARAM(0)) }.0;
    wait_until("search ready", || {
        focused_control(dlg) == query && count() > 12
    });
    set_text(query, "xyz-no-command");
    wait_until("empty results", || count() == 0);
    press(query, VK_RETURN);
    // WM_SETTEXT can overtake a posted key. Wait for the next posted key to be handled first.
    press(query, VK_DOWN);
    wait_until("no command executed", || focused_control(dlg) == results);
    press(results, windows::Win32::UI::Input::KeyboardAndMouse::VK_UP);
    wait_until("return to query", || focused_control(dlg) == query);
    set_text(query, "pc this");
    wait_until("one matching command", || count() == 1);
    press(query, VK_DOWN);
    wait_until("command list focus", || focused_control(dlg) == results);
    press(results, VK_RETURN);
    wait_until("command executed", || {
        window_text(hwnd).starts_with("This PC")
    });
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn recursive_search_focuses_the_first_result_and_escape_returns_to_the_folder() {
    use windows::Win32::UI::Controls::{LVM_GETNEXTITEM, LVNI_FOCUSED};
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join("sub")).unwrap();
    fs::write(tmp.path().join("sub").join("needle.txt"), b"target").unwrap();
    fs::write(tmp.path().join("other.txt"), b"other").unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 2);
    let search = control_hwnd(&child_control(&uia, hwnd, "Search current folder"));
    send_command(hwnd, 2445);
    wait_until("search edit focus", || focused_control(hwnd) == search);
    set_text(search, "needle");
    press(search, VK_RETURN);
    let _grid = wait_grid_row_count(
        &child_control(&uia, hwnd, "File list"),
        1,
        Duration::from_secs(5),
    );
    wait_until("search list focus", || focused_control(hwnd) == list);
    assert_eq!(
        unsafe {
            SendMessageW(
                list,
                LVM_GETNEXTITEM,
                WPARAM(usize::MAX),
                LPARAM(LVNI_FOCUSED as isize),
            )
        }
        .0,
        0
    );
    press(list, VK_ESCAPE);
    let _grid = wait_grid_row_count(
        &child_control(&uia, hwnd, "File list"),
        2,
        Duration::from_secs(5),
    );
    assert_eq!(focused_control(hwnd), list);
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn encrypted_zip_roundtrip_opens_new_tab_and_selects_the_restored_file() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("notes.txt"), b"unique payload").unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 1);
    send_command(hwnd, 2210);
    let dlg = find_window_for_pid(
        child.id(),
        "OxiPlorerCompressDialog",
        Duration::from_secs(5),
    );
    let password = control_hwnd(&child_control(
        &uia,
        dlg,
        "Optional password for AES-256 ZIP encryption",
    ));
    let name = control_hwnd(&child_control(&uia, dlg, "Archive file name"));
    wait_until("name focus", || focused_control(dlg) == name);
    set_text(name, "test archive.zip");
    set_text(password, "zip only 123");
    press(name, VK_RETURN);
    let zip = tmp.path().join("test archive.zip");
    let _grid = wait_grid_row_count(
        &child_control(&uia, hwnd, "File list"),
        2,
        Duration::from_secs(8),
    );
    wait_until("ZIP file exists", || zip.is_file());
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let other = TempDir::new().unwrap();
    assert!(
        explorer_core::archive::extract_zip(&zip, other.path(), &cancel, &mut |_, _| {}).is_err()
    );
    assert!(!other.path().join("notes.txt").exists());
    press(list, windows::Win32::UI::Input::KeyboardAndMouse::VK_END);
    send_command(hwnd, 2211);
    let dlg = find_window_for_pid(child.id(), "OxiPlorerExtractDialog", Duration::from_secs(5));
    let dest = control_hwnd(&child_control(&uia, dlg, "Extract destination folder"));
    let password = child_control(&uia, dlg, "Archive password if encrypted");
    assert!(unsafe { password.CurrentIsPassword() }.unwrap().as_bool());
    wait_until("destination focus", || focused_control(dlg) == dest);
    set_text(control_hwnd(&password), "zip only 123");
    press(dest, VK_RETURN);
    let restored = tmp.path().join("test archive/notes.txt");
    wait_until("restored bytes", || {
        fs::read(&restored).is_ok_and(|b| b == b"unique payload")
    });
    wait_until("open extracted folder", || {
        window_text(hwnd).starts_with("test archive")
    });
    let _grid = wait_grid_row_count(
        &child_control(&uia, hwnd, "File list"),
        1,
        Duration::from_secs(5),
    );
    assert_eq!(focused_control(hwnd), list);
    send_command(hwnd, 2003);
    wait_until("original tab", || {
        !window_text(hwnd).starts_with("test archive")
    });
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn new_window_works_recursively_and_accepts_another_folder_after_first_window_closes() {
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let sub = tmp.path().join("opened by ipc");
    fs::create_dir(&sub).unwrap();
    let exe = env!("CARGO_BIN_EXE_oxiplorer");
    // Isolate the app's named pipe from other running instances.
    let test_user = format!("oxiplorer_test_{}", std::process::id());
    let mut child = ChildGuard::spawn(
        Command::new(exe)
            .arg("--new-window")
            .arg(tmp.path())
            .env("USERNAME", &test_user),
    );
    let first = find_window_for_pid(child.id(), "OxiPlorerMainWindow", Duration::from_secs(10));
    let new_window = |hwnd| {
        send_command(hwnd, 2401);
        let mut next = HWND::default();
        wait_until("another Explorer window", || {
            next = unsafe { GetAncestor(focused_control(hwnd), GA_ROOT) };
            next != hwnd && !next.0.is_null() && window_text(next) == window_text(hwnd)
        });
        let list = control_hwnd(&child_control(&uia, next, "File list"));
        wait_until("new window focuses File list", || {
            focused_control(next) == list
        });
        next
    };
    let second = new_window(first);
    let third = new_window(second);
    for hwnd in [first, second] {
        unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
        wait_until("window closed", || !unsafe { IsWindow(hwnd) }.as_bool());
    }
    let process = Command::new(exe)
        .arg(&sub)
        .env("USERNAME", &test_user)
        .env("APPDATA", child.1.path())
        .spawn()
        .unwrap();
    let mut sender = ChildGuard(Some(process), TempDir::new().unwrap());
    wait_until("folder forwarded", || {
        sender
            .0
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_some_and(|s| s.success())
    });
    wait_until("third window received request", || {
        window_text(third).starts_with("opened by ipc")
    });
    assert_eq!(
        focused_control(third),
        control_hwnd(&child_control(&uia, third, "File list"))
    );
    child.close_and_wait_exit_zero(third, Duration::from_secs(5));
}

#[test]
fn f6_cycles_panes_and_enter_activates_a_focused_toolbar_button() {
    use windows::Win32::UI::Controls::TCM_GETITEMCOUNT;
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 0);
    let tabs = control_hwnd(&child_control(&uia, hwnd, "Tabs"));
    let new_tab = control_hwnd(&child_control(&uia, hwnd, "New tab"));
    let mut current = list;
    for name in [
        "Status bar",
        "Tabs",
        "Address bar",
        "Search current folder",
        "Navigation pane",
        "File list",
        "Status bar",
        "Tabs",
    ] {
        let target = control_hwnd(&child_control(&uia, hwnd, name));
        press(current, VK_F6);
        wait_until(name, || focused_control(hwnd) == target);
        current = target;
    }
    press(tabs, VK_TAB);
    wait_until("New tab button", || focused_control(hwnd) == new_tab);
    press(new_tab, VK_RETURN);
    wait_until(
        "two tabs",
        || unsafe { SendMessageW(tabs, TCM_GETITEMCOUNT, WPARAM(0), LPARAM(0)) }.0 == 2,
    );
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn settings_dropdown_closes_before_the_dialog_and_update_checks_are_opt_in() {
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_CLICK, BM_GETCHECK, CB_GETDROPPEDSTATE, CB_SHOWDROPDOWN,
    };
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 0);
    send_command(hwnd, 2456);
    let dlg = find_window_for_pid(
        child.id(),
        "OxiPlorerSettingsDialog",
        Duration::from_secs(5),
    );
    let style = control_hwnd(&child_control(&uia, dlg, "Start menu style"));
    wait_until("start style focus", || focused_control(dlg) == style);
    for key in [VK_ESCAPE, VK_RETURN] {
        unsafe {
            SendMessageW(style, CB_SHOWDROPDOWN, WPARAM(1), LPARAM(0));
        }
        let expanded =
            || unsafe { SendMessageW(style, CB_GETDROPPEDSTATE, WPARAM(0), LPARAM(0)) }.0 != 0;
        wait_until("expanded dropdown", expanded);
        press(style, key);
        wait_until("closed dropdown", || !expanded());
        assert!(
            unsafe { IsWindow(dlg) }.as_bool(),
            "closed the whole dialog"
        );
    }
    let updates = control_hwnd(&child_control(
        &uia,
        dlg,
        "Check GitHub for updates on startup (once a day)",
    ));
    let save = control_hwnd(&child_control(&uia, dlg, "Save settings"));
    assert_eq!(
        unsafe { SendMessageW(updates, BM_GETCHECK, WPARAM(0), LPARAM(0)) }.0,
        0
    );
    unsafe {
        SendMessageW(updates, BM_CLICK, WPARAM(0), LPARAM(0));
        PostMessageW(save, BM_CLICK, WPARAM(0), LPARAM(0)).unwrap();
    }
    wait_until("Settings saved", || focused_control(hwnd) == list);
    let cfg = child.1.path().join("oxiplorer/config.json");
    wait_until("opt-in persisted", || {
        fs::read_to_string(&cfg).is_ok_and(|json| json.contains("\"check_updates_on_start\": true"))
    });
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn enter_on_settings_checkbox_commits_dialog_without_toggling_it() {
    use windows::Win32::UI::WindowsAndMessaging::BM_GETCHECK;
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 0);
    send_command(hwnd, 2456);
    let dlg = find_window_for_pid(
        child.id(),
        "OxiPlorerSettingsDialog",
        Duration::from_secs(5),
    );
    let updates = control_hwnd(&child_control(
        &uia,
        dlg,
        "Check GitHub for updates on startup (once a day)",
    ));
    let mut current = focused_control(dlg);
    for _ in 0..20 {
        if current == updates {
            break;
        }
        press(current, VK_TAB);
        wait_until("tab advances focus", || focused_control(dlg) != current);
        current = focused_control(dlg);
    }
    assert_eq!(current, updates);
    assert_eq!(
        unsafe { SendMessageW(updates, BM_GETCHECK, WPARAM(0), LPARAM(0)) }.0,
        0
    );
    press(updates, VK_RETURN);
    wait_until("Enter commits Settings dialog", || {
        !unsafe { IsWindow(dlg) }.as_bool() && focused_control(hwnd) == list
    });
    let cfg = child.1.path().join("oxiplorer/config.json");
    wait_until("checkbox remained unchecked after Enter", || {
        fs::read_to_string(&cfg)
            .is_ok_and(|json| json.contains("\"check_updates_on_start\": false"))
    });
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn start_menu_populates_switches_to_classic_win7_and_persists() {
    use explorer_core::{AppConfig, StartMenuStyle};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_UP;
    use windows::Win32::UI::WindowsAndMessaging::{BM_CLICK, LB_GETCOUNT};

    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();

    let (mut child, host) = start_companion(AppConfig {
        start_menu_style: StartMenuStyle::Win11,
        intercept_win_key: false,
        ..AppConfig::default()
    });

    // Open Start Menu via companion hotkey (Alt+Shift+S -> WM_HOTKEY 201).
    unsafe { PostMessageW(host, WM_HOTKEY, WPARAM(201), LPARAM(0)) }.unwrap();
    let sm = find_window_for_pid(child.id(), "OxiPlorerStartMenu", Duration::from_secs(5));
    let search = control_hwnd(&child_control(&uia, sm, "Search apps"));
    let app_list = control_hwnd(&child_control(&uia, sm, "App list"));
    wait_until("Search apps focused on open", || {
        focused_control(sm) == search
    });
    wait_until("App list populated by background indexer", || {
        unsafe { SendMessageW(app_list, LB_GETCOUNT, WPARAM(0), LPARAM(0)) }.0 > 0
    });

    // Keyboard navigation: Down moves Search -> App list, Up at row 0 moves App list -> Search.
    press(search, VK_DOWN);
    wait_until("Down moves focus to App list", || {
        focused_control(sm) == app_list
    });
    press(app_list, VK_UP);
    wait_until("Up at row 0 returns focus to Search apps", || {
        focused_control(sm) == search
    });

    // Live switch to Classic Windows 7 two-column Start Menu.
    let to_classic = control_hwnd(&child_control(
        &uia,
        sm,
        "Switch to Classic Windows 7 Start menu",
    ));
    unsafe { PostMessageW(to_classic, BM_CLICK, WPARAM(0), LPARAM(0)) }.unwrap();
    wait_until("Win 11 Start Menu closed on style switch", || {
        !unsafe { IsWindow(sm) }.as_bool()
    });
    let classic = find_window_for_pid(child.id(), "OxiPlorerStartMenu", Duration::from_secs(5));
    assert_ne!(classic, sm);

    // Every Classic Win 7 control must be exposed with a screen-reader accessible name.
    for name in [
        "Search apps",
        "App list",
        "Documents",
        "Downloads",
        "Pictures",
        "Music",
        "Computer",
        "Control Panel",
        "Settings",
        "Run...",
        "Switch to Windows 11 Start menu",
        "Shut down Windows",
        "More power options",
    ] {
        let _ = child_control(&uia, classic, name);
    }

    let cfg = child.1.path().join("oxiplorer/config.json");
    wait_until("ClassicWin7 persisted to config.json", || {
        fs::read_to_string(&cfg)
            .is_ok_and(|json| json.contains("\"start_menu_style\": \"ClassicWin7\""))
    });

    let classic_search = control_hwnd(&child_control(&uia, classic, "Search apps"));
    wait_until("Classic Search apps focused", || {
        focused_control(classic) == classic_search
    });
    press(classic_search, VK_ESCAPE);
    wait_until("Classic Start Menu closed on Escape", || {
        !unsafe { IsWindow(classic) }.as_bool()
    });

    // Reopen immediately via hotkey (verifies Escape never blocks immediate reopen), switch back.
    unsafe { PostMessageW(host, WM_HOTKEY, WPARAM(201), LPARAM(0)) }.unwrap();
    let classic_reopened =
        find_window_for_pid(child.id(), "OxiPlorerStartMenu", Duration::from_secs(5));
    let to_win11 = control_hwnd(&child_control(
        &uia,
        classic_reopened,
        "Switch to Windows 11 Start menu",
    ));
    unsafe { PostMessageW(to_win11, BM_CLICK, WPARAM(0), LPARAM(0)) }.unwrap();
    wait_until("Classic Start Menu closed on switch back", || {
        !unsafe { IsWindow(classic_reopened) }.as_bool()
    });
    let win11_again = find_window_for_pid(child.id(), "OxiPlorerStartMenu", Duration::from_secs(5));
    let _ = child_control(&uia, win11_again, "Switch to Classic Windows 7 Start menu");
    wait_until("Win11 persisted to config.json", || {
        fs::read_to_string(&cfg).is_ok_and(|json| json.contains("\"start_menu_style\": \"Win11\""))
    });

    let win11_search = control_hwnd(&child_control(&uia, win11_again, "Search apps"));
    wait_until("Win11 Search apps focused", || {
        focused_control(win11_again) == win11_search
    });
    press(win11_search, VK_ESCAPE);
    wait_until("Win11 Start Menu closed on Escape", || {
        !unsafe { IsWindow(win11_again) }.as_bool()
    });

    child.close_and_wait_exit_zero(host, Duration::from_secs(5));
}

#[test]
fn outside_changes_keep_the_selection_and_undo_brings_back_every_deleted_file() {
    use windows::Win32::UI::Controls::{
        LVM_GETITEMCOUNT, LVM_GETNEXTITEM, LVM_GETSELECTEDCOUNT, LVNI_FOCUSED,
    };
    const DELETE: usize = 2207;
    const UNDO: usize = 2410;
    const SELECT_ALL: usize = 2413;
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let names = ["alpha.txt", "beta.txt", "gamma.txt"];
    for name in names {
        fs::write(tmp.path().join(name), name).unwrap();
    }
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 3);
    let ask = |message: u32| unsafe { SendMessageW(list, message, WPARAM(0), LPARAM(0)) }.0;
    let count = || ask(LVM_GETITEMCOUNT);
    let selected = || ask(LVM_GETSELECTEDCOUNT);
    let focused = || {
        unsafe {
            SendMessageW(
                list,
                LVM_GETNEXTITEM,
                WPARAM(usize::MAX),
                LPARAM(LVNI_FOCUSED as isize),
            )
        }
        .0
    };

    send_command(hwnd, SELECT_ALL);
    wait_until("three selected files", || selected() == 3);
    fs::write(tmp.path().join("aaa.txt"), b"new").unwrap();
    wait_until("the new file in the list", || count() == 4);
    wait_until("the old selection and focus", || {
        selected() == 3 && focused() == 1
    });

    send_command(hwnd, DELETE);
    wait_until("the deleted files to leave the list", || count() == 1);
    assert!(names.iter().all(|name| !tmp.path().join(name).exists()));
    wait_until("focus without selection", || {
        selected() == 0 && focused() == 0
    });
    send_command(hwnd, DELETE);
    std::thread::sleep(Duration::from_millis(500));
    assert!(tmp.path().join("aaa.txt").exists());

    send_command(hwnd, UNDO);
    wait_until("one undo restoring everything", || count() == 4);
    for name in names {
        assert_eq!(fs::read_to_string(tmp.path().join(name)).unwrap(), name);
    }
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn moving_through_the_tree_opens_a_folder_only_on_enter() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    let (mut child, hwnd, list) = open_folder(&uia, tmp.path(), 0);
    let tree = control_hwnd(&child_control(&uia, hwnd, "Navigation pane"));
    let title = window_text(hwnd);
    let mut previous = list;
    while previous != tree {
        press(previous, VK_F6);
        wait_until("F6 moving the focus", || focused_control(hwnd) != previous);
        previous = focused_control(hwnd);
    }
    press(tree, VK_HOME);
    press(tree, VK_DOWN);
    press(tree, VK_HOME);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(window_text(hwnd), title);
    press(tree, VK_RETURN);
    wait_until("Enter opening the first node", || {
        window_text(hwnd).starts_with("Quick Access")
    });
    assert_eq!(focused_control(hwnd), tree);
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}

#[test]
fn alt_letter_presses_the_matching_dialog_button() {
    use windows::Win32::UI::WindowsAndMessaging::WM_SYSCHAR;
    const COMPRESS: usize = 2210;
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let uia = create_uia();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("alpha.txt"), b"notes").unwrap();
    let (mut child, hwnd, _list) = open_folder(&uia, tmp.path(), 1);
    send_command(hwnd, COMPRESS);
    let dialog = find_window_for_pid(
        child.id(),
        "OxiPlorerCompressDialog",
        Duration::from_secs(5),
    );
    wait_until("dialog focus", || {
        !focused_control(dialog).0.is_null() && focused_control(dialog) != dialog
    });
    let start = focused_control(dialog);
    unsafe { PostMessageW(start, WM_SYSCHAR, WPARAM('f' as usize), LPARAM(0x2000_0001)) }.unwrap();
    wait_until("Alt+F reaching the format list", || {
        focused_control(dialog) != start
    });
    press(focused_control(dialog), VK_ESCAPE);
    wait_until("dialog closing", || !unsafe { IsWindow(dialog) }.as_bool());
    child.close_and_wait_exit_zero(hwnd, Duration::from_secs(5));
}
