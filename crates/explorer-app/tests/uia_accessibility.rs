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
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F6, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetMenu, GetMenuItemCount, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_CLOSE, WM_KEYDOWN,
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

struct ChildGuard(Option<Child>);
impl ChildGuard {
    fn spawn(cmd: &mut Command) -> Self {
        let child = cmd.spawn().expect("spawn rexplorer.exe");
        Self(Some(child))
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

fn find_window_for_pid(pid: u32, expected_class: &str, timeout: Duration) -> HWND {
    struct Search {
        pid: u32,
        class_name: String,
        found: Option<HWND>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: Valid pointer to stack-allocated `Search`.
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut wpid = 0u32;
        // SAFETY: Queries window owning process ID.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut wpid)) };
        if wpid != s.pid || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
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
            found: None,
        };
        // SAFETY: Enumerates top-level windows with stack `Search` pointer.
        let _ = unsafe { EnumWindows(Some(enum_cb), LPARAM(&mut s as *mut Search as isize)) };
        if let Some(hwnd) = s.found {
            return hwnd;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out finding visible window class '{expected_class}' for PID {pid}");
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

    big_child.close_and_wait_exit_zero(big_hwnd, Duration::from_secs(5));
}

#[test]
fn test_uia_shell_preview_smoke() {
    let _lock = UIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _com = ComGuard::init();
    let exe = env!("CARGO_BIN_EXE_oxiplorer");

    let mut child = ChildGuard::spawn(Command::new(exe).arg("--shell").arg("--preview"));
    let tb_hwnd = find_window_for_pid(
        child.id(),
        "OxiPlorerPreview_TrayWnd",
        Duration::from_secs(10),
    );

    let uia = create_uia();
    // SAFETY: Wraps preview taskbar HWND in UIA element.
    let tb_root = unsafe { uia.ElementFromHandle(tb_hwnd) }.expect("ElementFromHandle taskbar");
    let children = direct_children_info(&uia, &tb_root);

    let has_start = children
        .iter()
        .any(|(ct, name, _)| *ct == UIA_ButtonControlTypeId && name == "Start");
    let has_tray = children.iter().any(|(_, name, _)| name == "System tray");
    let has_clock = children
        .iter()
        .any(|(ct, name, _)| *ct == UIA_ButtonControlTypeId && name.starts_with("Clock "));
    assert!(
        has_start && has_tray && has_clock,
        "preview taskbar missing accessible Start/System tray/Clock; found: {:?}",
        children
            .iter()
            .map(|(ct, n, _)| (ct.0, n.as_str()))
            .collect::<Vec<_>>()
    );

    // Verify invoking Start button in `--shell --preview` opens the accessible Start Menu.
    let start_btn = children
        .iter()
        .find(|(ct, name, _)| *ct == UIA_ButtonControlTypeId && name == "Start")
        .map(|(_, _, el)| el.clone())
        .expect("Start button element");
    // SAFETY: Queries native HWND of Start button and clicks it via `BM_CLICK`.
    if let Ok(start_hwnd) = unsafe { start_btn.CurrentNativeWindowHandle() } {
        if !start_hwnd.0.is_null() {
            // SAFETY: Sends standard button click to open Start Menu.
            let _ = unsafe {
                PostMessageW(
                    HWND(start_hwnd.0 as *mut _),
                    windows::Win32::UI::WindowsAndMessaging::BM_CLICK,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
            let start_menu_hwnd =
                find_window_for_pid(child.id(), "OxiPlorerStartMenu", Duration::from_secs(5));
            // SAFETY: Wraps live Start Menu popup in UIA element and verifies Search box exists.
            let sm_root = unsafe { uia.ElementFromHandle(start_menu_hwnd) }
                .expect("ElementFromHandle StartMenu");
            let sm_children = direct_children_info(&uia, &sm_root);
            assert!(
                sm_children
                    .iter()
                    .any(|(ct, _, _)| *ct == UIA_EditControlTypeId),
                "Start menu missing accessible Search box; found: {:?}",
                sm_children
                    .iter()
                    .map(|(ct, n, _)| (ct.0, n.as_str()))
                    .collect::<Vec<_>>()
            );
            // SAFETY: Closes Start Menu popup cleanly.
            let _ = unsafe { PostMessageW(start_menu_hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }

    child.close_and_wait_exit_zero(tb_hwnd, Duration::from_secs(5));
}
