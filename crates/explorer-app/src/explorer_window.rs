//! Win 11 + Classic tabbed File Explorer window wiring `explorer-core` (1M-row engine,
//! async streaming enumeration, live watcher, parallel search, Undo/Redo, ZIP, Recycle Bin)
//! and `explorer-win32` (virtual `SysListView32`, `SysTreeView32`, classic `IContextMenu`,
//! UIA live announcements, High Contrast / Dark / Mica theme, clipboard, and OLE Drag & Drop).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, Sender, TryRecvError};
use explorer_core::cli::normalize_drive_input;
use explorer_core::format::format_size_utf16;
use explorer_core::ops::{FileOpError, FileOpOutcome, Reverted, Transfer};
use explorer_core::recycle::remove_orphaned_metadata;
use explorer_core::{
    check_github_update, compress_archive_with_password, detect_vault_mode, download_remote_file,
    download_update_installer, enumerate_recycle_bin_dir, extract_archive_with_password,
    is_archive_path, is_vault_path, list_remote_directory, local_file_name, parse_remote_url,
    read_vault_wrapped_key, resolve_update_repo, spawn_directory_enum, spawn_recursive_search,
    unlock_from_vault, unlock_from_vault_with_key, upload_remote_file, AppConfig, ArchiveFormat,
    CompressionLevel, DirectoryView, DirectoryWatcher, EntryStore, EnumEvent, FileOpBackend,
    FilterQuery, GenerationCounter, Location, RecycleItem, ReleaseInfo, RemoteEntry, RemoteUrl,
    SearchEvent, SearchHit, SortColumn, SortDirection, SortSpec, StartMenuStyle, TabManager,
    UndoRecord, UndoStack, UpdateStatus, VaultMode, ViewMode, WatchEvent, FILE_ATTRIBUTE_DIRECTORY,
};
use explorer_win32::clipboard::{
    clear_clipboard_if_unchanged, clipboard_copy_files, clipboard_copy_text, clipboard_read_files,
    clipboard_version, DropEffect,
};
use explorer_win32::context_menu::{
    show_classic_context_menu, ContextMenuResult, ContextMenuTarget, CustomMenuAction,
};
use explorer_win32::dnd::{register_drop_target, revoke_drop_target};
use explorer_win32::icons::IconCache;
use explorer_win32::listview::VirtualListView;
use explorer_win32::shell_ops::{
    connect_network_share_interactive, enumerate_drives, enumerate_mapped_network_drives,
    shell_execute, show_properties_dialog, WindowsShellOpBackend,
};
use explorer_win32::theme::{
    apply_control_theme, apply_window_theme, detect_theme, init_app_dark_mode_menus, ThemeState,
};
use explorer_win32::treeview::{NavTreeView, TreeNodeKind};
use explorer_win32::uia::{set_accessible_name, UiaAnnouncer};
use explorer_win32::win_auth::{dpapi_unprotect, verify_windows_pin};
use explorer_win32::window::{
    create_ui_font, current_hinstance, delete_font, from_wide, init_common_controls,
    register_window_class, scale_dpi, to_wide, window_dpi,
};
use explorer_win32::Win32Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, InvalidateRect, UpdateWindow, HFONT,
};
use windows::Win32::UI::Controls::{
    LVIF_TEXT, LVM_CANCELEDITLABEL, LVM_GETEDITCONTROL, LVM_GETITEMRECT, LVN_BEGINLABELEDITW,
    LVN_COLUMNCLICK, LVN_ENDLABELEDITW, LVN_GETDISPINFOW, LVN_ITEMCHANGED, LVN_ODFINDITEMW, NMHDR,
    NMITEMACTIVATE, NMLISTVIEW, NMLVDISPINFOW, NMLVFINDITEMW, NMTREEVIEWW, NM_CLICK, NM_DBLCLK,
    NM_RCLICK, SB_SETTEXTW, TCN_SELCHANGE, TVC_BYMOUSE, TVN_ITEMEXPANDINGW, TVN_SELCHANGEDW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_APPS, VK_BACK, VK_CONTROL, VK_DELETE,
    VK_ESCAPE, VK_F10, VK_F2, VK_F4, VK_F5, VK_F6, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuRadioItem, CreateMenu, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, EnableMenuItem, GetClientRect, GetCursorPos,
    GetNextDlgTabItem, GetWindowLongPtrW, IsChild, IsWindow, KillTimer, MessageBoxW, ModifyMenuW,
    MoveWindow, MsgWaitForMultipleObjects, PeekMessageW, PostMessageW, PostQuitMessage,
    SendMessageW, SetMenu, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TranslateMessage, CW_USEDEFAULT, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, EN_CHANGE,
    GWLP_USERDATA, HMENU, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MF_BYCOMMAND, MF_ENABLED,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, QS_ALLINPUT, SW_SHOWNORMAL,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_DEVICECHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_INITMENUPOPUP, WM_KEYDOWN, WM_NCDESTROY,
    WM_NOTIFY, WM_QUIT, WM_SETFOCUS, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_SYSKEYDOWN,
    WM_TIMER, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};
use zeroize::Zeroizing;

use crate::address_bar::{
    AddressBar, ID_BTN_BACK, ID_BTN_FORWARD, ID_BTN_REFRESH, ID_BTN_UP, ID_EDIT_SEARCH,
};
use crate::dialogs::{
    confirm_destructive_action, pick_file_dialog, pick_folder_dialog, show_compress_dialog,
    show_extract_dialog, show_password_prompt_dialog, show_remote_connect_dialog,
};
use crate::settings_dialog::{show_settings_dialog, start_style_action};
use crate::start_companion::StartCompanion;
use crate::tab_bar::{TabBar, ID_BTN_CLOSE_TAB, ID_BTN_NEW_TAB, ID_TAB_CONTROL};

pub const EXPLORER_WINDOW_CLASS: &str = "OxiPlorerMainWindow";

const ID_CMD_NEW_FOLDER: usize = 2201;
const ID_CMD_NEW_FILE: usize = 2202;
const ID_CMD_CUT: usize = 2203;
const ID_CMD_COPY: usize = 2204;
const ID_CMD_PASTE: usize = 2205;
const ID_CMD_RENAME: usize = 2206;
const ID_CMD_DELETE: usize = 2207;
const ID_CMD_ZIP: usize = 2210;
const ID_CMD_UNZIP: usize = 2211;
const ID_CMD_RECYCLE_RESTORE: usize = 2212;

const ID_TREE_NAV: usize = 2301;
const ID_LIST_FILES: usize = 2302;
const ID_STATUS_BAR: usize = 2303;

// Native menu bar command IDs (Alt+F, Alt+E, Alt+V, Alt+G, Alt+T, Alt+H)
const ID_MENU_NEW_WINDOW: usize = 2401;
const ID_MENU_OPEN_ITEM: usize = 2402;
const ID_MENU_PROPERTIES: usize = 2403;
const ID_MENU_EXIT: usize = 2404;
const ID_MENU_REOPEN_TAB: usize = 2405;
const ID_MENU_UNDO: usize = 2410;
const ID_MENU_REDO: usize = 2411;
const ID_MENU_COPY_PATH: usize = 2412;
const ID_MENU_SELECT_ALL: usize = 2413;
const ID_MENU_PERM_DELETE: usize = 2414;
const ID_MENU_VIEW_DETAILS: usize = 2420;
const ID_MENU_VIEW_LIST: usize = 2421;
const ID_MENU_VIEW_SMALL: usize = 2422;
const ID_MENU_VIEW_LARGE: usize = 2423;
const ID_MENU_SORT_NAME: usize = 2424;
const ID_MENU_SORT_MODIFIED: usize = 2425;
const ID_MENU_SORT_TYPE: usize = 2426;
const ID_MENU_SORT_SIZE: usize = 2427;
const ID_MENU_SORT_ASC: usize = 2428;
const ID_MENU_SORT_DESC: usize = 2429;
const ID_MENU_TOGGLE_HIDDEN: usize = 2430;
const ID_MENU_GO_THIS_PC: usize = 2440;
const ID_MENU_GO_QUICK_ACCESS: usize = 2441;
const ID_MENU_GO_RECYCLE_BIN: usize = 2442;
const ID_MENU_GO_NETWORK: usize = 2443;
const ID_MENU_FOCUS_ADDRESS: usize = 2444;
const ID_MENU_FOCUS_SEARCH: usize = 2445;
const ID_MENU_PIN_FOLDER: usize = 2446;
const ID_MENU_MAP_DRIVE: usize = 2450;
const ID_MENU_TOGGLE_START_STYLE: usize = 2451;
const ID_MENU_CONNECT_REMOTE: usize = 2455;
const ID_MENU_SETTINGS: usize = 2456;
const ID_MENU_UPLOAD_REMOTE: usize = 2457;
const ID_MENU_START_COMPANION: usize = 2458;
const ID_MENU_FIND_COMMAND: usize = 2459;
const ID_MENU_HELP_SHORTCUTS: usize = 2460;
const ID_MENU_HELP_CHECK_UPDATE: usize = 2461;
const ID_MENU_HELP_ABOUT: usize = 2462;

const WM_APP_ENUM_BATCH: u32 = WM_APP + 1;
const WM_APP_WATCH_EVENT: u32 = WM_APP + 2;
const WM_APP_SEARCH_BATCH: u32 = WM_APP + 3;
const WM_APP_ICON_READY: u32 = WM_APP + 4;
const WM_APP_OP_DONE: u32 = WM_APP + 5;
const WM_APP_OPEN_TAB: u32 = WM_APP + 6;
const WM_APP_DROP_FILES: u32 = WM_APP + 7;
const WM_APP_SORT_DONE: u32 = WM_APP + 8;
const WM_APP_REMOTE_DONE: u32 = WM_APP + 9;
const WM_APP_UPDATE_DONE: u32 = WM_APP + 10;

struct RemoteListCompletion {
    gen: u64,
    result: Result<Vec<RemoteEntry>, String>,
}

struct SortCompletion {
    gen: u64,
    pass: u64,
    view: DirectoryView,
}

const ASYNC_VIEW_THRESHOLD: usize = 16_384;
const REFRESH_TIMER: usize = 1;
const RETRY_TIMER: usize = 2;
const RETRY_DELAY_MS: u32 = 100;
const MAX_REFRESH_DELAY: Duration = Duration::from_secs(10);
#[derive(Clone, Copy)]
enum ViewChange {
    Load,
    Filter,
    Sort,
    Hidden,
}

/// Focus and selection remembered by item, so they survive a reload or a new order.
struct SavedRows {
    selected: HashSet<String>,
    focused: Option<String>,
    next: Option<String>,
    row: usize,
}

/// Counts as running work until dropped, even when the worker panics.
struct OpTicket(Arc<AtomicUsize>);

impl OpTicket {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(counter))
    }
}

impl Drop for OpTicket {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct PendingUpload {
    local_file: PathBuf,
    target: RemoteUrl,
    name: String,
    question: String,
}

enum DeferredExplorerAction {
    ContextMenu(POINT),
    OpenFiles(Vec<PathBuf>),
    ConfirmStop(Vec<Weak<AtomicBool>>),
    Rename(usize),
    CommitRename(PathBuf, String),
    FindCommand,
    ConfirmPermanentDelete(Vec<PathBuf>),
    CompressDialog(Vec<PathBuf>, PathBuf),
    ExtractDialog(PathBuf),
    VaultUnlock(PathBuf),
    RemoteConnectDialog,
    RemoteDownload(RemoteUrl, String),
    RemoteUpload(RemoteUrl),
    ConfirmUpload(PendingUpload),
    SettingsDialog,
    HelpShortcuts,
    HelpAbout,
    UpdatePrompt(Result<UpdateStatus, String>),
    LaunchInstaller(PathBuf),
}

const CUSTOM_OPEN_NEW_TAB: u32 = 1;
const CUSTOM_COPY_FULL_PATH: u32 = 2;
const CUSTOM_COMPRESS_ARCHIVE: u32 = 3;
const CUSTOM_EXTRACT_ARCHIVE: u32 = 4;
const CUSTOM_RESTORE: u32 = 5;
const CUSTOM_REFRESH: u32 = 6;
const CUSTOM_OPEN: u32 = 7;
const CUSTOM_UPLOAD: u32 = 8;

type PendingTabMap = HashMap<isize, Vec<(Location, Option<String>)>>;

thread_local! {
    static OPEN_EXPLORER_HWNDS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static QUIT_ON_LAST_CLOSE: RefCell<bool> = const { RefCell::new(true) };
    static PENDING_TAB_REQUESTS: RefCell<PendingTabMap> = RefCell::new(HashMap::new());
}

/// Configures whether closing the last Explorer window posts `WM_QUIT` (true in standalone mode,
/// false when hosted inside a persistent `--shell` session).
pub fn set_quit_on_last_close(quit: bool) {
    QUIT_ON_LAST_CLOSE.with(|cell| *cell.borrow_mut() = quit);
}

/// Returns the most recently opened live Explorer window HWND, if any.
#[must_use]
pub fn active_explorer_hwnd() -> Option<HWND> {
    OPEN_EXPLORER_HWNDS.with(|list| list.borrow().last().copied())
}

fn count_running_operations(hwnd: HWND) -> usize {
    clone_explorer_state(hwnd)
        .and_then(|state| {
            state
                .try_borrow()
                .ok()
                .map(|w| w.running_ops.load(Ordering::SeqCst))
        })
        .unwrap_or(0)
}

fn confirm_abandoning(owner: HWND, running: usize) -> bool {
    running == 0
        || confirm_destructive_action(
            owner,
            "Operations still running",
            &format!(
                "{running} file operation(s) are still running. Closing now can leave them \
                 unfinished. Close anyway?"
            ),
        )
}

/// Asks before the whole process stops while any window still copies, moves or archives files.
pub fn confirm_closing_all(owner: HWND) -> bool {
    let windows = OPEN_EXPLORER_HWNDS.with(|list| list.borrow().clone());
    let running = windows.into_iter().map(count_running_operations).sum();
    confirm_abandoning(owner, running)
}

/// Posts a request to open a new tab inside an existing `ExplorerWindow`.
pub fn open_tab_in_window(hwnd: HWND, location: Location, select_item: Option<String>) {
    PENDING_TAB_REQUESTS.with(|map| {
        map.borrow_mut()
            .entry(hwnd.0 as isize)
            .or_default()
            .push((location, select_item));
    });
    // SAFETY: Asynchronous `WM_APP_OPEN_TAB` notification to valid Explorer window.
    let _ = unsafe { PostMessageW(hwnd, WM_APP_OPEN_TAB, WPARAM(0), LPARAM(0)) };
}

enum OpCompletion {
    UpdateDownloaded(Result<PathBuf, String>),
    Created {
        output: PathBuf,
        announcement: String,
    },
    Extracted {
        destination: PathBuf,
        open_after: bool,
        count: usize,
    },
    Success {
        announcement: String,
        undo: Option<UndoRecord>,
        pasted: Option<u32>,
    },
    Reverted {
        redo: bool,
        reverted: Reverted,
    },
    ConfirmUpload(PendingUpload),
    Cancelled,
    Error(String),
}

impl OpCompletion {
    fn finished(announcement: String) -> Self {
        Self::Success {
            announcement,
            undo: None,
            pasted: None,
        }
    }

    fn from_transfer(
        outcome: FileOpOutcome<Transfer>,
        verb: &str,
        suffix: &str,
        total: usize,
        pasted: Option<u32>,
    ) -> Self {
        match outcome {
            Ok(done) => {
                let whole = !done.cancelled && done.completed >= total;
                let announcement = if whole {
                    format!("{verb} {total} item(s){suffix}")
                } else if done.cancelled {
                    format!(
                        "Cancelled. {verb} {} of {total} item(s){suffix}",
                        done.completed
                    )
                } else {
                    format!("{verb} {} of {total} item(s){suffix}", done.completed)
                };
                Self::Success {
                    announcement,
                    undo: done.record,
                    pasted: pasted.filter(|_| whole),
                }
            }
            Err(err) => err.into(),
        }
    }
}

impl From<FileOpError> for OpCompletion {
    fn from(err: FileOpError) -> Self {
        match err {
            FileOpError::Cancelled => Self::Cancelled,
            other => Self::Error(other.to_string()),
        }
    }
}

struct DropPayload {
    paths: Vec<PathBuf>,
    is_move: bool,
    done: Option<Sender<()>>,
}

fn is_temporary(path: &Path) -> bool {
    match (path.canonicalize(), std::env::temp_dir().canonicalize()) {
        (Ok(path), Ok(temp)) => path.starts_with(temp),
        _ => false,
    }
}

/// Keeps this window responsive until the other side of `done` is dropped.
fn wait_while_pumping(done: &Receiver<()>) {
    let mut msg = MSG::default();
    while matches!(done.try_recv(), Err(TryRecvError::Empty)) {
        unsafe {
            MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Live state owned by a single `ExplorerWindow` HWND.
pub struct ExplorerWindow {
    hwnd: HWND,
    dpi: u32,
    font: HFONT,
    theme: ThemeState,
    config: Rc<RefCell<AppConfig>>,

    tab_bar: TabBar,
    address_bar: AddressBar,
    tree: NavTreeView,
    list: VirtualListView,
    status_hwnd: HWND,
    icons: IconCache,

    tabs: TabManager,
    store: EntryStore,
    view: DirectoryView,
    view_mode: ViewMode,
    displayed_pins: Vec<PathBuf>,
    undo: UndoStack,

    // Backing lists for virtual non-filesystem locations.
    recycle_items: Vec<RecycleItem>,
    search_hits: Vec<SearchHit>,
    virtual_paths: Vec<PathBuf>,
    remote_entries: Vec<RemoteEntry>,

    // Async worker plumbing.
    gen_counter: GenerationCounter,
    active_gen: u64,
    enum_tx: Sender<EnumEvent>,
    enum_rx: Receiver<EnumEvent>,
    watch_rx: Receiver<WatchEvent>,
    watcher_tx: Sender<(u64, DirectoryWatcher)>,
    watcher_rx: Receiver<(u64, DirectoryWatcher)>,
    watcher: Option<DirectoryWatcher>,
    search_tx: Sender<SearchEvent>,
    search_rx: Receiver<SearchEvent>,
    op_tx: Sender<OpCompletion>,
    op_rx: Receiver<OpCompletion>,
    drop_rx: Receiver<DropPayload>,
    accepts_drops: Rc<Cell<bool>>,
    running_ops: Arc<AtomicUsize>,
    cancel_flags: RefCell<Vec<Weak<AtomicBool>>>,
    reverting: bool,
    projection: Option<ViewChange>,
    projection_pass: u64,
    sort_tx: Sender<SortCompletion>,
    sort_rx: Receiver<SortCompletion>,
    remote_tx: Sender<RemoteListCompletion>,
    remote_rx: Receiver<RemoteListCompletion>,
    update_busy: bool,
    checking_on_start: bool,
    update_tx: Sender<Result<UpdateStatus, String>>,
    update_rx: Receiver<Result<UpdateStatus, String>>,
    pending_action: Option<DeferredExplorerAction>,

    is_loading: bool,
    // The old list stays on screen while the same folder is read again.
    refreshing: bool,
    shown: bool,
    quiet: bool,
    refresh_pending: bool,
    refresh_timer: bool,
    load_started: Instant,
    last_load: Duration,
    saved_rows: Option<SavedRows>,
    rename_target: Option<PathBuf>,
    connect_first: bool,
    suppress_search_change: bool,
    editing_label: bool,
    pending_rename: bool,
    pending_announcement: Option<String>,
    last_focused: HWND,
}

impl ExplorerWindow {
    /// Creates and shows a native Win 11 + Classic File Explorer window.
    pub fn create(
        initial_location: Location,
        select_item: Option<String>,
        synthetic_1m: bool,
        config: Rc<RefCell<AppConfig>>,
    ) -> Win32Result<HWND> {
        init_common_controls();
        register_window_class(EXPLORER_WINDOW_CLASS, Some(explorer_wnd_proc))?;

        let theme = detect_theme();
        init_app_dark_mode_menus(theme.dark_mode);

        let cls = to_wide(EXPLORER_WINDOW_CLASS);
        let title = to_wide(&format!("{} - OxiPlorer", initial_location.display_title()));

        // SAFETY: Registered class name and NUL-terminated UTF-16 title.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1180,
                760,
                HWND::default(),
                HMENU::default(),
                current_hinstance(),
                None,
            )
        }?;

        let dpi = window_dpi(hwnd);
        let font = create_ui_font(dpi, 9, false);
        apply_window_theme(hwnd, &theme, true);
        if let Some(menu_bar) = create_explorer_menu_bar(&config.borrow()) {
            // SAFETY: Attaches owned Win32 menu bar to `hwnd`; Windows destroys it with `hwnd`.
            let _ = unsafe { SetMenu(hwnd, menu_bar) };
        }

        let hwnd_raw = hwnd.0 as usize;
        let icon_notify: Arc<dyn Fn(u32) + Send + Sync> = Arc::new(move |row| {
            // SAFETY: Posts row hint back to owning UI thread.
            let _ = unsafe {
                PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_APP_ICON_READY,
                    WPARAM(row as usize),
                    LPARAM(0),
                )
            };
        });
        let mut icons = IconCache::new(icon_notify)?;

        let tab_bar = TabBar::create(hwnd, &theme, font)?;
        let address_bar = AddressBar::create(hwnd, &theme, font)?;
        let mut tree = NavTreeView::create(hwnd, ID_TREE_NAV, &theme, &icons)?;
        let list = VirtualListView::create(hwnd, ID_LIST_FILES, &theme, &icons)?;
        let list_hwnd_init = list.hwnd();

        let sb_cls = to_wide("msctls_statusbar32");
        let sb_txt = to_wide("Ready");
        // SAFETY: Creates standard ComCtl32 status bar child control.
        let status_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(sb_cls.as_ptr()),
                PCWSTR(sb_txt.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
                0,
                0,
                0,
                0,
                hwnd,
                HMENU(ID_STATUS_BAR as *mut _),
                current_hinstance(),
                None,
            )
        }?;
        apply_control_theme(status_hwnd, &theme);
        let _ = set_accessible_name(status_hwnd, "Status bar");

        // Configure virtual ListView columns (Name, Date modified, Type, Size, Attributes).
        list.set_columns(&[
            ("Name", scale_dpi(320, dpi), false),
            ("Date modified", scale_dpi(140, dpi), false),
            ("Type", scale_dpi(120, dpi), false),
            ("Size", scale_dpi(100, dpi), true),
            ("Attributes", scale_dpi(80, dpi), false),
        ]);

        // Populate navigation tree from config.
        {
            let cfg = config.borrow();
            tree.populate_root(&cfg.quick_access, &cfg.saved_network, &mut icons);
        }

        let displayed_pins = config.borrow().quick_access.clone();
        let mut tabs = TabManager::new(initial_location.clone());
        let (show_hidden, view_mode, default_sort) = {
            let cfg = config.borrow();
            (cfg.show_hidden, cfg.view_mode, cfg.sort)
        };
        tabs.set_default_sort(default_sort);
        tabs.active_mut().sort = default_sort;
        tabs.active_mut().pending_select = select_item;
        list.set_view_mode(view_mode);

        let mut view = DirectoryView::new(Arc::new(EntryStore::new()));
        view.set_show_hidden(show_hidden);
        view.set_sort(default_sort);

        let (enum_tx, enum_rx) = unbounded();
        let (_, watch_rx) = unbounded();
        let (watcher_tx, watcher_rx) = unbounded();
        let (search_tx, search_rx) = unbounded();
        let (op_tx, op_rx) = unbounded();
        let (drop_sender, drop_rx) = unbounded();
        let (sort_tx, sort_rx) = unbounded();
        let (remote_tx, remote_rx) = unbounded();
        let (update_tx, update_rx) = unbounded();

        // Register OLE Drag-and-Drop on the virtual ListView.
        let accepts_drops = Rc::new(Cell::new(false));
        let drops_allowed = Rc::clone(&accepts_drops);
        let _ = register_drop_target(
            list.hwnd(),
            Box::new(move |paths, is_move| {
                // Programs such as archivers delete their temporary files as soon as the drop
                // returns, so those have to be copied before that.
                let (done_tx, done_rx) = unbounded();
                let wait = paths.iter().any(|path| is_temporary(path));
                let payload = DropPayload {
                    paths,
                    is_move,
                    done: wait.then_some(done_tx),
                };
                if drop_sender.send(payload).is_err() {
                    return false;
                }
                let posted = unsafe {
                    PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_APP_DROP_FILES,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
                if wait && posted.is_ok() {
                    wait_while_pumping(&done_rx);
                }
                posted.is_ok()
            }),
            Box::new(move || drops_allowed.get()),
        );

        let state = Self {
            hwnd,
            dpi,
            font,
            theme,
            config,
            tab_bar,
            address_bar,
            tree,
            list,
            status_hwnd,
            icons,
            tabs,
            store: EntryStore::new(),
            view,
            view_mode,
            displayed_pins,
            undo: UndoStack::new(),
            recycle_items: Vec::new(),
            search_hits: Vec::new(),
            virtual_paths: Vec::new(),
            remote_entries: Vec::new(),
            gen_counter: GenerationCounter::new(),
            active_gen: 0,
            enum_tx,
            enum_rx,
            watch_rx,
            watcher_tx,
            watcher_rx,
            watcher: None,
            search_tx,
            search_rx,
            op_tx,
            op_rx,
            drop_rx,
            accepts_drops,
            running_ops: Arc::new(AtomicUsize::new(0)),
            cancel_flags: RefCell::new(Vec::new()),
            reverting: false,
            projection: None,
            projection_pass: 0,
            sort_tx,
            sort_rx,
            remote_tx,
            remote_rx,
            update_busy: false,
            checking_on_start: false,
            update_tx,
            update_rx,
            pending_action: None,
            is_loading: false,
            refreshing: false,
            shown: false,
            quiet: false,
            refresh_pending: false,
            refresh_timer: false,
            load_started: Instant::now(),
            last_load: Duration::ZERO,
            saved_rows: None,
            rename_target: None,
            connect_first: false,
            suppress_search_change: false,
            editing_label: false,
            pending_rename: false,
            pending_announcement: None,
            last_focused: list_hwnd_init,
        };
        let state = Rc::new(RefCell::new(state));
        {
            let mut s = state.borrow_mut();
            s.layout_children();
            let active_idx = s.tabs.active_index();
            s.tab_bar.sync(s.tabs.tabs(), active_idx);

            if synthetic_1m {
                s.load_synthetic_1m();
            } else {
                s.load_active_tab();
                if active_explorer_hwnd().is_none()
                    && s.config.borrow().check_updates_on_start
                    && crate::preferences::reserve_daily_update_check(
                        &AppConfig::default_config_path(),
                    )
                {
                    s.checking_on_start = true;
                    s.spawn_update_check();
                }
            }
        }

        let ptr = Rc::into_raw(state);
        // SAFETY: Stores owned `Rc<RefCell<ExplorerWindow>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = UpdateWindow(hwnd);
            let _ = SetFocus(list_hwnd_init);
        }

        OPEN_EXPLORER_HWNDS.with(|list| list.borrow_mut().push(hwnd));
        Ok(hwnd)
    }

    fn open_new_window(&self) {
        if let Err(err) = Self::create(
            self.tabs.active().location.clone(),
            None,
            false,
            Rc::clone(&self.config),
        ) {
            self.feedback(&format!("Could not open a new window. {err}"));
        }
    }

    fn post_wake(&self, msg: u32) -> Arc<dyn Fn() + Send + Sync> {
        let raw = self.hwnd.0 as usize;
        Arc::new(move || {
            // SAFETY: Asynchronous `PostMessageW` to owning window thread.
            let _ = unsafe { PostMessageW(HWND(raw as *mut _), msg, WPARAM(0), LPARAM(0)) };
        })
    }

    fn layout_children(&self) {
        let mut rc = RECT::default();
        // SAFETY: Queries client dimensions of our own valid HWND.
        if unsafe { GetClientRect(self.hwnd, &mut rc) }.is_err() {
            return;
        }
        let w = (rc.right - rc.left).max(200);
        let h = (rc.bottom - rc.top).max(200);
        let pad = scale_dpi(6, self.dpi);
        let row_h = scale_dpi(28, self.dpi);
        let sb_h = scale_dpi(24, self.dpi);

        let mut y = pad;
        self.tab_bar.layout(pad, y, w - pad * 2, row_h);
        y += row_h + pad;
        self.address_bar.layout(pad, y, w - pad * 2, row_h);
        y += row_h + scale_dpi(8, self.dpi);

        let body_h = (h - y - sb_h - pad).max(60);
        let nav_w = scale_dpi(230, self.dpi).min(w / 3);
        let list_x = pad + nav_w + pad;
        let list_w = (w - list_x - pad).max(120);

        // SAFETY: Resizes owned child controls within client bounds.
        unsafe {
            let _ = MoveWindow(self.tree.hwnd(), pad, y, nav_w, body_h, true);
            let _ = MoveWindow(self.list.hwnd(), list_x, y, list_w, body_h, true);
            let _ = MoveWindow(self.status_hwnd, 0, h - sb_h, w, sb_h, true);
        }
    }

    fn update_title_and_chrome(&self) {
        let loc = &self.tabs.active().location;
        let title = to_wide(&format!("{} - OxiPlorer", loc.display_title()));
        // SAFETY: Valid window handle and NUL-terminated UTF-16 title.
        let _ = unsafe { SetWindowTextW(self.hwnd, PCWSTR(title.as_ptr())) };
        self.address_bar.set_address_text(&loc.address_text());
        self.tab_bar
            .sync(self.tabs.tabs(), self.tabs.active_index());
    }

    fn set_status_text(&self, text: &str) {
        let wide = to_wide(text);
        // SAFETY: Updates status bar part 0 text synchronously.
        unsafe {
            let _ = SendMessageW(
                self.status_hwnd,
                SB_SETTEXTW,
                WPARAM(0),
                LPARAM(wide.as_ptr() as isize),
            );
        }
    }

    fn update_status_summary(&self) {
        let count = self.view.visible_len();
        let selected = self.list.selected_count();
        let text = if self.is_loading && !self.refreshing {
            let loaded = count.max(self.store.len());
            format!("Loading... {loaded} items")
        } else if count == 0
            && (matches!(self.tabs.active().location, Location::Search { .. })
                || !self.view.filter().is_empty())
        {
            "No matching items".to_string()
        } else if count == 0 {
            "Empty folder (0 items)".to_string()
        } else if selected > 0 {
            format!("{count} items | {selected} selected")
        } else {
            format!("{count} items")
        };
        self.set_status_text(&text);
    }

    fn load_synthetic_1m(&mut self) {
        self.watcher = None;
        self.active_gen = self.gen_counter.next();
        self.is_loading = false;
        self.recycle_items.clear();
        self.search_hits.clear();
        self.virtual_paths.clear();

        let mut store = EntryStore::with_capacity(1_000_000);
        let mut name_buf = String::with_capacity(24);
        for i in 0..1_000_000u32 {
            use std::fmt::Write;
            name_buf.clear();
            let _ = write!(&mut name_buf, "file_{i:06}.txt");
            let _ = store.try_push(
                &name_buf,
                u64::from(i) * 16,
                133_500_000_000_000_000,
                133_500_000_000_000_000,
                0x20,
            );
        }
        self.store = EntryStore::new();
        self.view.set_store(Arc::new(store));
        self.list.set_item_count(self.view.visible_len());
        self.list.set_focus_and_select(0, true);
        self.update_title_and_chrome();
        self.update_status_summary();
        UiaAnnouncer::announce(
            self.hwnd,
            &format!("Synthetic folder, {} items", self.view.visible_len()),
        );
    }

    fn load_active_tab(&mut self) {
        self.load_tab(false);
    }

    fn load_tab(&mut self, refresh: bool) {
        let location = self.tabs.active().location.clone();
        let connect_first = std::mem::take(&mut self.connect_first);
        self.pending_announcement = None;
        self.projection = None;
        self.refresh_pending = false;
        self.release_watcher();
        self.load_started = Instant::now();
        self.refreshing = refresh && self.shown && matches!(location, Location::Path(_));
        if !refresh {
            self.cancel_editing();
            self.quiet = false;
            self.saved_rows = None;
            self.shown = false;
        } else if self.shown && !self.refreshing {
            self.saved_rows = Some(self.capture_rows());
            self.shown = false;
        }
        self.store = EntryStore::new();
        if !self.refreshing {
            self.recycle_items.clear();
            self.search_hits.clear();
            self.virtual_paths.clear();
            self.remote_entries.clear();
            if !refresh {
                self.suppress_search_change = true;
                self.address_bar.clear_search();
                self.suppress_search_change = false;
            }
            // Drop the old backing store before changing the projection. Otherwise tab
            // switches can sort the previous million rows just to immediately discard them.
            self.view = DirectoryView::new(Arc::new(EntryStore::new()));
            self.view.configure(
                self.config.borrow().show_hidden,
                self.tabs.active().sort,
                FilterQuery::parse(&self.address_bar.search_text()),
            );
            self.list.set_item_count(0);
        }
        if !refresh {
            self.update_title_and_chrome();
            self.follow_location_in_tree();
            self.update_column_titles();
        }
        self.accepts_drops
            .set(matches!(location, Location::Path(_)));

        match location {
            Location::Remote(remote_url) => {
                let gen = self.gen_counter.next();
                self.active_gen = gen;
                self.is_loading = true;
                self.set_status_text(&format!("Connecting to {}...", remote_url.display_url()));
                let tx = self.remote_tx.clone();
                let wake = self.post_wake(WM_APP_REMOTE_DONE);
                let _ = thread::Builder::new()
                    .name("oxiplorer-remote-list".to_string())
                    .spawn(move || {
                        let res = list_remote_directory(&remote_url).map_err(|e| e.to_string());
                        let _ = tx.send(RemoteListCompletion { gen, result: res });
                        wake();
                    });
            }
            Location::Path(dir) => {
                let gen = self.gen_counter.next();
                self.active_gen = gen;
                self.is_loading = true;
                self.update_status_summary();

                let (watch_tx, watch_rx) = unbounded();
                self.watch_rx = watch_rx;
                let watcher_tx = self.watcher_tx.clone();
                let watch_wake = self.post_wake(WM_APP_WATCH_EVENT);
                let counter = self.gen_counter.clone();
                let enum_tx = self.enum_tx.clone();
                let enum_wake = self.post_wake(WM_APP_ENUM_BATCH);
                // An unreachable network folder can block for a long time, so nothing here may
                // run on the window's thread. Watching starts first, so no change is missed.
                if let Err(err) = thread::Builder::new()
                    .name("oxiplorer-open".to_string())
                    .spawn(move || {
                        if connect_first && !dir.exists() {
                            let _ = connect_network_share_interactive(
                                HWND::default(),
                                &dir.to_string_lossy(),
                            );
                        }
                        let watcher = DirectoryWatcher::start(
                            dir.clone(),
                            150,
                            watch_tx,
                            Some(Arc::clone(&watch_wake)),
                        );
                        spawn_directory_enum(dir, gen, counter, enum_tx, Some(enum_wake));
                        if let Ok(watcher) = watcher {
                            if watcher_tx.send((gen, watcher)).is_ok() {
                                watch_wake();
                            }
                        }
                    })
                {
                    self.is_loading = false;
                    self.refreshing = false;
                    self.feedback(&format!("Could not open the folder. {err}"));
                }
            }
            Location::ThisPc => {
                self.active_gen = self.gen_counter.next();
                self.is_loading = false;
                let drives = enumerate_drives();
                let mut store = EntryStore::new();
                for d in drives {
                    let label = if d.label.is_empty() {
                        format!(
                            "Local Disk ({})",
                            d.root.to_string_lossy().trim_end_matches('\\')
                        )
                    } else {
                        format!(
                            "{} ({})",
                            d.label,
                            d.root.to_string_lossy().trim_end_matches('\\')
                        )
                    };
                    let _ = store.try_push(&label, d.free_bytes, 0, 0, FILE_ATTRIBUTE_DIRECTORY);
                    self.virtual_paths.push(d.root);
                }
                self.finish_sync_store(store);
            }
            Location::QuickAccess => {
                self.active_gen = self.gen_counter.next();
                self.is_loading = false;
                let mut paths = self.config.borrow().quick_access.clone();
                if paths.is_empty() {
                    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
                        for name in ["Desktop", "Documents", "Downloads", "Pictures"] {
                            let p = home.join(name);
                            if p.exists() {
                                paths.push(p);
                            }
                        }
                    }
                }
                let mut store = EntryStore::new();
                for p in paths {
                    let label = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned());
                    let _ = store.try_push(&label, 0, 0, 0, FILE_ATTRIBUTE_DIRECTORY);
                    self.virtual_paths.push(p);
                }
                self.finish_sync_store(store);
            }
            Location::RecycleBin => {
                self.active_gen = self.gen_counter.next();
                self.is_loading = false;
                let mut all_items = Vec::new();
                for d in enumerate_drives() {
                    let rb_root = d.root.join("$Recycle.Bin");
                    if let Ok(rd) = std::fs::read_dir(&rb_root) {
                        for sid_dir in rd.filter_map(Result::ok) {
                            if sid_dir.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                                all_items.extend(enumerate_recycle_bin_dir(&sid_dir.path()));
                            }
                        }
                    }
                }
                let mut store = EntryStore::new();
                for item in &all_items {
                    let label = item
                        .original_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let attributes = if item.recycle_data_path.is_dir() {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        0
                    };
                    let _ = store.try_push(&label, item.file_size, item.deleted_ft, 0, attributes);
                }
                self.recycle_items = all_items;
                self.finish_sync_store(store);
            }
            Location::Network => {
                self.active_gen = self.gen_counter.next();
                self.is_loading = false;
                let mut store = EntryStore::new();
                for (local, remote) in enumerate_mapped_network_drives() {
                    let label = if local.is_empty() {
                        remote.clone()
                    } else {
                        format!("{local} ({remote})")
                    };
                    let _ = store.try_push(&label, 0, 0, 0, FILE_ATTRIBUTE_DIRECTORY);
                    self.virtual_paths.push(PathBuf::from(remote));
                }
                for unc in &self.config.borrow().saved_network {
                    let _ = store.try_push(unc, 0, 0, 0, FILE_ATTRIBUTE_DIRECTORY);
                    self.virtual_paths.push(PathBuf::from(unc));
                }
                self.finish_sync_store(store);
            }
            Location::Search { root, query } => {
                let gen = self.gen_counter.next();
                self.active_gen = gen;
                self.is_loading = true;
                self.update_status_summary();

                let fq = FilterQuery::parse(&query);
                let show_hidden = self.config.borrow().show_hidden;
                spawn_recursive_search(
                    root,
                    fq,
                    show_hidden,
                    gen,
                    self.gen_counter.clone(),
                    self.search_tx.clone(),
                    Some(self.post_wake(WM_APP_SEARCH_BATCH)),
                );
            }
        }
    }

    fn finish_sync_store(&mut self, store: EntryStore) {
        self.store = store;
        self.is_loading = true;
        self.finish_enumeration();
    }

    fn finish_enumeration(&mut self) {
        if self.is_editing() {
            self.discard_reload();
            return;
        }
        let store = Arc::new(std::mem::take(&mut self.store));
        if store.len() > ASYNC_VIEW_THRESHOLD {
            self.projection = Some(ViewChange::Load);
            if !self.refreshing {
                self.set_status_text(&format!("Sorting {} items...", store.len()));
            }
            self.project_async(self.view.clone(), Some(store));
        } else {
            self.projection = None;
            self.projection_pass += 1;
            self.save_rows_for(ViewChange::Load);
            self.view.replace_store_and_configure(
                store,
                self.config.borrow().show_hidden,
                self.tabs.active().sort,
                FilterQuery::parse(&self.address_bar.search_text()),
            );
            self.display_view(ViewChange::Load);
        }
    }

    /// Keeps the list as it is while a name is being typed; it is read again afterwards.
    fn discard_reload(&mut self) {
        self.store = EntryStore::new();
        self.projection = None;
        self.is_loading = false;
        self.refreshing = false;
        self.refresh_pending = true;
    }

    fn row_key(&self, row: usize) -> Option<Cow<'_, str>> {
        let index = self.view.entry_index_at_row(row)? as usize;
        match self.tabs.active().location {
            Location::RecycleBin => self
                .recycle_items
                .get(index)
                .map(|item| item.recycle_data_path.to_string_lossy()),
            Location::ThisPc | Location::QuickAccess | Location::Network => {
                self.virtual_paths.get(index).map(|p| p.to_string_lossy())
            }
            _ => self.view.visible_entry(row).map(|e| Cow::Borrowed(e.name)),
        }
    }

    fn capture_rows(&self) -> SavedRows {
        let rows: HashSet<usize> = self.list.selected_rows().into_iter().collect();
        let focused = self.list.focused_row();
        let key = |row: usize| self.row_key(row).map(Cow::into_owned);
        let next = focused.and_then(|row| {
            (row + 1..self.view.visible_len())
                .chain((0..row).rev())
                .find(|candidate| !rows.contains(candidate))
        });
        SavedRows {
            selected: rows.iter().filter_map(|&row| key(row)).collect(),
            focused: focused.and_then(key),
            next: next.and_then(key),
            row: focused.unwrap_or(0),
        }
    }

    /// Remembers the rows still on screen right before the view behind them is replaced.
    fn save_rows_for(&mut self, change: ViewChange) {
        let keep = match change {
            ViewChange::Load => self.refreshing,
            ViewChange::Sort | ViewChange::Hidden => true,
            ViewChange::Filter => false,
        };
        if keep {
            self.saved_rows = Some(self.capture_rows());
        }
    }

    fn restore_rows(&mut self, saved: &SavedRows) {
        let count = self.view.visible_len();
        let mut rows = Vec::with_capacity(saved.selected.len());
        let mut focused = None;
        let mut next = None;
        for row in 0..count {
            let Some(key) = self.row_key(row) else {
                continue;
            };
            if saved.selected.contains(key.as_ref()) {
                rows.push(row);
            }
            if saved.focused.as_deref() == Some(key.as_ref()) {
                focused = Some(row);
            }
            if saved.next.as_deref() == Some(key.as_ref()) {
                next = Some(row);
            }
        }
        let vanished = focused.is_none();
        let target = focused
            .or(next)
            .or_else(|| count.checked_sub(1).map(|last| saved.row.min(last)));
        let selection = self.view.selection_mut();
        selection.clear();
        for &row in &rows {
            selection.set(row, true);
        }
        selection.set_caret(target);
        // Setting a state that is already set would make screen readers repeat the item.
        if self.list.selected_rows() != rows {
            let mut unfocused = self.view.selection().clone();
            unfocused.set_caret(None);
            self.list.sync_selection_from_set(&unfocused);
        }
        if let Some(row) = target {
            if vanished || self.list.focused_row() != target {
                self.list.set_focus_only(row);
            }
        }
    }

    fn request_projection(&mut self, change: ViewChange) {
        if let Some(reason) = &mut self.projection {
            // Coalesce rapid typing, sort and preferences into the next pass.
            if !matches!(reason, ViewChange::Load) {
                *reason = change;
            }
            return;
        }
        if self.view.store().len() > ASYNC_VIEW_THRESHOLD {
            self.projection = Some(change);
            self.project_async(self.view.clone(), None);
        } else {
            self.save_rows_for(change);
            self.view.configure(
                self.config.borrow().show_hidden,
                self.tabs.active().sort,
                FilterQuery::parse(&self.address_bar.search_text()),
            );
            if !self.is_loading || self.refreshing {
                self.display_view(change);
            }
        }
    }

    fn project_async(&mut self, mut view: DirectoryView, new_store: Option<Arc<EntryStore>>) {
        let gen = self.active_gen;
        self.projection_pass += 1;
        let pass = self.projection_pass;
        let sort_spec = self.tabs.active().sort;
        let show_hidden = self.config.borrow().show_hidden;
        let filter = FilterQuery::parse(&self.address_bar.search_text());
        let tx = self.sort_tx.clone();
        let wake = self.post_wake(WM_APP_SORT_DONE);
        if let Err(err) = thread::Builder::new()
            .name("oxiplorer-view".to_string())
            .spawn(move || {
                if let Some(store) = new_store {
                    view.replace_store_and_configure(store, show_hidden, sort_spec, filter);
                } else {
                    view.configure(show_hidden, sort_spec, filter);
                }
                if tx.send(SortCompletion { gen, pass, view }).is_ok() {
                    wake();
                }
            })
        {
            self.projection = None;
            self.is_loading = false;
            self.refreshing = false;
            self.feedback(&format!("Could not update file list. {err}"));
        }
    }

    fn drain_sort_completions(&mut self) {
        let mut latest = None;
        while let Ok(done) = self.sort_rx.try_recv() {
            if done.gen == self.active_gen && done.pass == self.projection_pass {
                latest = Some(done);
            }
        }
        let Some(done) = latest else {
            return;
        };
        let Some(change) = self.projection else {
            return;
        };
        if done.view.sort_spec() != self.tabs.active().sort
            || done.view.show_hidden() != self.config.borrow().show_hidden
            || *done.view.filter() != FilterQuery::parse(&self.address_bar.search_text())
        {
            // Keep using the immutable sorted order. Never show stale search results.
            self.project_async(done.view, None);
            return;
        }
        if self.is_editing() {
            self.discard_reload();
            return;
        }
        self.projection = None;
        self.save_rows_for(change);
        self.view = done.view;
        self.display_view(change);
    }

    fn display_view(&mut self, change: ViewChange) {
        let loaded = matches!(change, ViewChange::Load);
        if loaded {
            self.is_loading = false;
            self.refreshing = false;
            self.shown = true;
            self.last_load = self.load_started.elapsed();
        }
        let count = self.view.visible_len();
        self.list.set_item_count(count);
        let saved = self.saved_rows.take();
        let requested = if loaded {
            self.tabs
                .active_mut()
                .pending_select
                .take()
                .and_then(|name| self.view.row_of_name(&name))
        } else {
            None
        };
        if count > 0 {
            match (requested, saved) {
                (Some(row), _) => {
                    self.list.set_focus_and_select(row, true);
                    if self.pending_rename {
                        self.request_rename(row);
                    }
                }
                (None, Some(saved)) => self.restore_rows(&saved),
                (None, None) => self.list.set_focus_and_select(0, true),
            }
        }
        self.pending_rename = false;
        let announcement = match change {
            ViewChange::Load if matches!(self.tabs.active().location, Location::Search { .. }) => {
                format!("Search finished, {count} results")
            }
            ViewChange::Load => {
                let folder = self.tabs.active().location.display_title();
                if count == 0 && self.view.filter().is_empty() {
                    format!("{folder}, Empty folder")
                } else {
                    format!("{folder}, {count} items")
                }
            }
            ViewChange::Filter => format!("{count} matching items"),
            ViewChange::Sort => Self::sort_description(self.view.sort_spec()),
            ViewChange::Hidden if self.view.show_hidden() => "Showing hidden files".to_owned(),
            ViewChange::Hidden => "Hiding hidden files".to_owned(),
        };
        self.update_status_summary();
        let quiet = loaded && std::mem::take(&mut self.quiet);
        if !quiet || self.pending_announcement.is_some() {
            self.announce_loaded(&announcement);
        }
        if self.refresh_pending {
            self.schedule_refresh();
        }
        // SAFETY: Redraw the new mapping without changing the keyboard focus.
        let _ = unsafe { InvalidateRect(self.list.hwnd(), None, false) };
    }

    fn drain_remote_completions(&mut self) {
        let mut latest: Option<RemoteListCompletion> = None;
        while let Ok(done) = self.remote_rx.try_recv() {
            if done.gen == self.active_gen {
                latest = Some(done);
            }
        }
        let Some(done) = latest else {
            return;
        };
        self.is_loading = false;
        match done.result {
            Ok(entries) => {
                let mut store = EntryStore::with_capacity(entries.len());
                self.remote_entries.clear();
                for e in entries {
                    let attrs = if e.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        0x20
                    };
                    if store.try_push(&e.name, e.size, 0, 0, attrs).is_some() {
                        self.remote_entries.push(e);
                    }
                }
                self.finish_sync_store(store);
            }
            Err(err) => {
                let msg = format!("Remote error: {err}");
                self.feedback(&msg);
            }
        }
    }

    fn drain_enum_events(&mut self) {
        let mut changed = false;
        let mut finished = false;
        let mut err_msg: Option<String> = None;

        while let Ok(ev) = self.enum_rx.try_recv() {
            match ev {
                EnumEvent::Batch { gen, entries } if gen == self.active_gen => {
                    for e in entries {
                        let _ = self.store.try_push(
                            &e.name,
                            e.size,
                            e.modified_ft,
                            e.created_ft,
                            e.attributes,
                        );
                    }
                    changed = true;
                }
                EnumEvent::Finished { gen, .. } if gen == self.active_gen => {
                    finished = true;
                }
                EnumEvent::Error { gen, message } if gen == self.active_gen => {
                    self.is_loading = false;
                    err_msg = Some(message);
                }
                _ => {}
            }
        }

        if finished {
            self.finish_enumeration();
        } else if changed {
            // While streaming batches, only update the status bar count so the UI thread never stalls.
            self.update_status_summary();
        }
        if let Some(msg) = err_msg {
            self.projection = None;
            self.projection_pass += 1;
            self.refreshing = false;
            self.shown = false;
            self.store = EntryStore::new();
            self.view.set_store(Arc::new(EntryStore::new()));
            self.list.set_item_count(0);
            self.pending_announcement = None;
            self.set_status_text(&format!("Error: {msg}"));
            UiaAnnouncer::announce(self.hwnd, &format!("Cannot open folder: {msg}"));
        }
    }

    fn drain_search_events(&mut self) {
        let mut changed = false;
        let mut finished = false;
        while let Ok(ev) = self.search_rx.try_recv() {
            match ev {
                SearchEvent::Hits { gen, hits } if gen == self.active_gen => {
                    for h in hits {
                        let stored = self.store.try_push(
                            &h.rel_path,
                            h.size,
                            h.modified_ft,
                            0,
                            h.attributes,
                        );
                        if stored.is_some() {
                            self.search_hits.push(h);
                        }
                    }
                    changed = true;
                }
                SearchEvent::Finished { gen, .. } if gen == self.active_gen => {
                    finished = true;
                }
                _ => {}
            }
        }
        if finished {
            self.finish_enumeration();
        } else if changed {
            self.update_status_summary();
        }
    }

    fn announce_loaded(&mut self, summary: &str) {
        let message = self.pending_announcement.take();
        UiaAnnouncer::announce(self.hwnd, message.as_deref().unwrap_or(summary));
    }

    fn feedback(&self, message: &str) {
        self.set_status_text(message);
        UiaAnnouncer::announce(self.hwnd, message);
    }

    fn refresh_folder(&mut self, quiet: bool) {
        if self.is_editing() {
            self.refresh_pending = true;
            return;
        }
        let announcement = self.pending_announcement.take();
        self.quiet = quiet;
        self.load_tab(true);
        self.pending_announcement = announcement;
    }

    /// The end of an edit is not always reported, so the edit box itself decides.
    fn is_editing(&self) -> bool {
        self.editing_label
            && unsafe { SendMessageW(self.list.hwnd(), LVM_GETEDITCONTROL, WPARAM(0), LPARAM(0)) }.0
                != 0
    }

    fn cancel_editing(&mut self) {
        self.editing_label = false;
        self.rename_target = None;
        self.pending_rename = false;
        unsafe {
            let _ = SendMessageW(self.list.hwnd(), LVM_CANCELEDITLABEL, WPARAM(0), LPARAM(0));
        }
    }

    fn is_busy(&self) -> bool {
        self.is_loading || self.projection.is_some() || self.is_editing()
    }

    /// Reads the folder again soon. A slow folder is left alone longer, so constant changes in
    /// it cannot keep the program reloading all the time.
    fn schedule_refresh(&mut self) {
        self.refresh_pending = true;
        if self.refresh_timer || self.is_busy() {
            return;
        }
        let delay = (self.last_load * 2).min(MAX_REFRESH_DELAY);
        let timer = unsafe { SetTimer(self.hwnd, REFRESH_TIMER, delay.as_millis() as u32, None) };
        self.refresh_timer = timer != 0;
    }

    fn run_scheduled_refresh(&mut self) {
        let _ = unsafe { KillTimer(self.hwnd, REFRESH_TIMER) };
        self.refresh_timer = false;
        if self.refresh_pending && !self.is_busy() {
            self.refresh_folder(true);
        }
    }

    fn release_watcher(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            stop_watching(watcher);
        }
    }

    fn drain_watch_events(&mut self) {
        while let Ok((gen, watcher)) = self.watcher_rx.try_recv() {
            if gen == self.active_gen {
                self.release_watcher();
                self.watcher = Some(watcher);
            } else {
                stop_watching(watcher);
            }
        }
        let mut changed = false;
        while self.watch_rx.try_recv().is_ok() {
            changed = true;
        }
        if changed && matches!(self.tabs.active().location, Location::Path(_)) {
            self.schedule_refresh();
        }
    }

    fn follow_location_in_tree(&self) {
        match &self.tabs.active().location {
            Location::Path(path) | Location::Search { root: path, .. } => {
                self.tree.select_path(path);
            }
            Location::ThisPc => self.tree.select_kind(&TreeNodeKind::ThisPc),
            Location::QuickAccess => self.tree.select_kind(&TreeNodeKind::QuickAccess),
            Location::RecycleBin => self.tree.select_kind(&TreeNodeKind::RecycleBin),
            Location::Network => self.tree.select_kind(&TreeNodeKind::Network),
            Location::Remote(_) => {}
        }
    }

    fn update_column_titles(&self) {
        let (modified, size, last) = match self.tabs.active().location {
            Location::RecycleBin => ("Date deleted", "Size", "Original location"),
            Location::ThisPc => ("Date modified", "Free space", "Attributes"),
            _ => ("Date modified", "Size", "Attributes"),
        };
        self.list.set_column_title(1, modified);
        self.list.set_column_title(3, size);
        self.list.set_column_title(4, last);
    }

    fn special_column_text(&self, row: usize, column: i32) -> Option<String> {
        let index = self.view.entry_index_at_row(row)? as usize;
        match (&self.tabs.active().location, column) {
            (Location::RecycleBin, 4) => self
                .recycle_items
                .get(index)?
                .original_path
                .parent()
                .map(|folder| folder.display().to_string()),
            (Location::ThisPc, 3) => {
                let mut text = Vec::new();
                let free = self.view.visible_entry(row)?.meta.size;
                format_size_utf16(free, false, &mut text);
                Some(String::from_utf16_lossy(&text))
            }
            _ => None,
        }
    }

    fn create_worker_backend(&self) -> WindowsShellOpBackend {
        let backend = WindowsShellOpBackend::new(self.hwnd);
        let mut flags = self.cancel_flags.borrow_mut();
        flags.retain(|flag| flag.strong_count() > 0);
        flags.push(Arc::downgrade(&backend.cancel_flag()));
        backend
    }

    fn running_cancel_flags(&self) -> Vec<Weak<AtomicBool>> {
        let flags = self.cancel_flags.borrow();
        flags
            .iter()
            .filter(|flag| flag.strong_count() > 0)
            .cloned()
            .collect()
    }

    fn spawn_operation(
        &self,
        name: &str,
        job: impl FnOnce() -> OpCompletion + Send + 'static,
    ) -> bool {
        let ticket = OpTicket::new(&self.running_ops);
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        let spawned = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let done = job();
                drop(ticket);
                let _ = tx.send(done);
                wake();
            });
        if let Err(err) = &spawned {
            self.feedback(&format!("Could not start the operation. {err}"));
        }
        spawned.is_ok()
    }

    fn drain_op_completions(&mut self) {
        let mut refresh = false;
        let mut completion = None;
        while let Ok(done) = self.op_rx.try_recv() {
            match done {
                OpCompletion::Success {
                    announcement,
                    undo,
                    pasted,
                } => {
                    if let Some(record) = undo {
                        self.undo.push(record);
                    }
                    if let Some(version) = pasted {
                        let _ = clear_clipboard_if_unchanged(self.hwnd, version);
                    }
                    refresh = true;
                    completion = Some(announcement);
                }
                OpCompletion::Reverted { redo, reverted } => {
                    refresh = true;
                    completion = Some(self.finish_revert(redo, reverted));
                }
                OpCompletion::ConfirmUpload(upload) => {
                    self.pending_action = Some(DeferredExplorerAction::ConfirmUpload(upload));
                }
                OpCompletion::Cancelled => {
                    completion = Some("Operation cancelled".to_string());
                }
                OpCompletion::Created {
                    output,
                    announcement,
                } => {
                    if output.parent() == self.current_dir().as_deref() {
                        self.tabs.active_mut().pending_select =
                            output.file_name().map(|n| n.to_string_lossy().into_owned());
                        refresh = true;
                    }
                    completion = Some(announcement);
                }
                OpCompletion::Extracted {
                    destination,
                    open_after,
                    count,
                } => {
                    completion = Some(format!(
                        "Extracted {count} item(s) to {}",
                        destination.display()
                    ));
                    if open_after {
                        self.tabs.new_tab(Location::Path(destination));
                        self.load_active_tab();
                        self.focus_list();
                        refresh = false;
                    } else if self
                        .current_dir()
                        .as_deref()
                        .is_some_and(|p| p == destination || Some(p) == destination.parent())
                    {
                        refresh = true;
                    }
                }
                OpCompletion::UpdateDownloaded(result) => {
                    self.update_busy = false;
                    match result {
                        Ok(path) => {
                            self.pending_action =
                                Some(DeferredExplorerAction::LaunchInstaller(path))
                        }
                        Err(err) => completion = Some(format!("Update download failed. {err}")),
                    }
                }
                OpCompletion::Error(err) => {
                    refresh |= self.tabs.active().location == Location::RecycleBin;
                    completion = Some(format!("Operation failed: {err}"));
                }
            }
        }
        if refresh {
            self.refresh_folder(true);
        }
        if let Some(message) = completion {
            if self.is_loading && self.current_dir().is_some() {
                self.set_status_text(&message);
                self.pending_announcement = Some(message);
            } else {
                self.feedback(&message);
            }
        }
    }

    fn drain_drop_payloads(&mut self) {
        while let Ok(drop) = self.drop_rx.try_recv() {
            if let Some(dest) = self.current_dir() {
                self.spawn_file_op(drop.paths, dest, drop.is_move, None, drop.done);
            }
        }
    }

    fn drain_everything(&mut self) {
        self.drain_enum_events();
        self.drain_search_events();
        self.drain_sort_completions();
        self.drain_remote_completions();
        self.drain_update_completions();
        self.drain_watch_events();
        self.drain_op_completions();
        self.drain_drop_payloads();
        self.drain_pending_tabs();
    }

    fn drain_pending_tabs(&mut self) {
        let reqs = PENDING_TAB_REQUESTS
            .with(|m| m.borrow_mut().remove(&(self.hwnd.0 as isize)))
            .unwrap_or_default();
        for (loc, select) in reqs {
            self.tabs.new_tab(loc);
            self.tabs.active_mut().pending_select = select;
            self.load_active_tab();
            // SAFETY: Bring the explicitly requested folder into view, including minimized windows.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    IsIconic, SetForegroundWindow, SW_RESTORE,
                };
                if IsIconic(self.hwnd).as_bool() {
                    let _ = ShowWindow(self.hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(self.hwnd);
            }
            self.focus_list();
        }
    }

    fn current_dir(&self) -> Option<PathBuf> {
        match &self.tabs.active().location {
            Location::Path(p) => Some(p.clone()),
            _ => None,
        }
    }

    fn selected_full_paths(&self) -> Vec<PathBuf> {
        let rows = self.list.selected_rows();
        match &self.tabs.active().location {
            Location::Path(dir) => rows
                .into_iter()
                .filter_map(|r| self.view.visible_entry(r).map(|e| dir.join(e.name)))
                .collect(),
            Location::Search { .. } => rows
                .into_iter()
                .filter_map(|r| {
                    self.view
                        .entry_index_at_row(r)
                        .and_then(|idx| self.search_hits.get(idx as usize))
                        .map(|h| h.full_path.clone())
                })
                .collect(),
            Location::ThisPc | Location::QuickAccess | Location::Network => rows
                .into_iter()
                .filter_map(|r| {
                    self.view
                        .entry_index_at_row(r)
                        .and_then(|idx| self.virtual_paths.get(idx as usize))
                        .cloned()
                })
                .collect(),
            Location::RecycleBin | Location::Remote(_) => Vec::new(),
        }
    }

    fn selected_items(&self) -> Vec<(PathBuf, bool)> {
        let paths = self.selected_full_paths();
        let folders = self.list.selected_rows().into_iter().filter_map(|row| {
            self.view
                .visible_entry(row)
                .map(|entry| entry.meta.is_dir())
        });
        paths.into_iter().zip(folders).collect()
    }

    fn selected_recycled(&self) -> Vec<RecycleItem> {
        if self.tabs.active().location != Location::RecycleBin {
            return Vec::new();
        }
        self.list
            .selected_rows()
            .into_iter()
            .filter_map(|row| self.view.entry_index_at_row(row))
            .filter_map(|index| self.recycle_items.get(index as usize).cloned())
            .collect()
    }

    fn holds_real_items(&self) -> bool {
        matches!(
            self.tabs.active().location,
            Location::Path(_) | Location::Search { .. }
        )
    }

    fn navigate_to(&mut self, loc: Location) {
        self.tabs.navigate(loc);
        self.load_active_tab();
    }

    fn navigate_from_address_bar(&mut self) {
        let raw = self.address_bar.address_text();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        let target = if let Some(remote) = parse_remote_url(trimmed) {
            Location::Remote(remote)
        } else {
            match lower.as_str() {
                "this pc" | "computer" => Location::ThisPc,
                "quick access" => Location::QuickAccess,
                "recycle bin" => Location::RecycleBin,
                "network" => Location::Network,
                _ => {
                    let expanded = expand_env_vars(trimmed);
                    let normalized = normalize_drive_input(&expanded);
                    self.connect_first = normalized.starts_with(r"\\");
                    Location::Path(PathBuf::from(normalized))
                }
            }
        };
        self.navigate_to(target);
        self.focus_list();
    }

    fn on_search_text_changed(&mut self) {
        if self.suppress_search_change {
            return;
        }
        self.request_projection(ViewChange::Filter);
    }

    fn start_recursive_search(&mut self) {
        let query = self.address_bar.search_text().trim().to_string();
        if query.is_empty() {
            return;
        }
        let root = match &self.tabs.active().location {
            Location::Path(path) | Location::Search { root: path, .. } => path.clone(),
            _ => {
                self.feedback("Open a folder before searching its subfolders.");
                return;
            }
        };
        self.navigate_to(Location::Search { root, query });
        self.focus_list();
    }

    fn activate_focused_item(&mut self) {
        let Some(row) = self
            .list
            .focused_row()
            .or_else(|| self.list.selected_rows().into_iter().next())
        else {
            return;
        };

        match self.tabs.active().location.clone() {
            Location::Path(dir) => {
                let Some(entry) = self.view.visible_entry(row) else {
                    return;
                };
                let is_dir = entry.meta.is_dir();
                self.open_path(dir.join(entry.name), is_dir);
            }
            Location::Remote(url) => {
                let Some(entry) = self.view.visible_entry(row) else {
                    return;
                };
                let name = entry.name.to_string();
                if entry.meta.is_dir() {
                    self.navigate_to(Location::Remote(url.join_child(&name)));
                } else {
                    let file_url = url.join_child(&name);
                    self.pending_action =
                        Some(DeferredExplorerAction::RemoteDownload(file_url, name));
                }
            }
            Location::ThisPc | Location::QuickAccess | Location::Network => {
                if let Some(idx) = self.view.entry_index_at_row(row) {
                    if let Some(path) = self.virtual_paths.get(idx as usize).cloned() {
                        self.navigate_to(Location::Path(path));
                    }
                }
            }
            Location::Search { .. } => {
                if let Some(idx) = self.view.entry_index_at_row(row) {
                    if let Some(hit) = self.search_hits.get(idx as usize).cloned() {
                        let is_dir = (hit.attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
                        self.open_path(hit.full_path, is_dir);
                    }
                }
            }
            Location::RecycleBin => {
                self.restore_recycled(self.selected_recycled());
            }
        }
    }

    fn open_path(&mut self, path: PathBuf, is_dir: bool) {
        if is_dir {
            self.navigate_to(Location::Path(path));
        } else if is_vault_path(&path) {
            self.pending_action = Some(DeferredExplorerAction::VaultUnlock(path));
        } else {
            self.pending_action = Some(DeferredExplorerAction::OpenFiles(vec![path]));
        }
    }

    fn open_tree_selection(&mut self) {
        if let Some(kind) = self.tree.selected_kind().cloned() {
            self.navigate_to(location_of_node(kind));
        }
    }

    fn spawn_file_op(
        &self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        pasted: Option<u32>,
        done: Option<Sender<()>>,
    ) {
        if is_move && sources.iter().all(|p| p.parent() == Some(dest.as_path())) {
            self.feedback("The items are already in this folder.");
            return;
        }
        let backend = self.create_worker_backend();
        self.spawn_operation("oxiplorer-fileop", move || {
            let _done = done;
            let (outcome, verb) = if is_move {
                (backend.move_items(&sources, &dest), "Moved")
            } else {
                (backend.copy(&sources, &dest), "Copied")
            };
            OpCompletion::from_transfer(outcome, verb, "", sources.len(), pasted)
        });
    }

    fn copy_or_cut(&self, paths: &[PathBuf], effect: DropEffect) {
        if effect == DropEffect::Move && !self.holds_real_items() {
            self.feedback("These items cannot be cut. Open the folder that contains them.");
            return;
        }
        if paths.is_empty() {
            return;
        }
        match clipboard_copy_files(self.hwnd, paths, effect) {
            Ok(()) => {
                let verb = if effect == DropEffect::Move {
                    "Cut"
                } else {
                    "Copied"
                };
                UiaAnnouncer::announce(
                    self.hwnd,
                    &format!("{verb} {} item(s) to clipboard", paths.len()),
                );
            }
            Err(err) => self.feedback(&format!("Could not use the clipboard. {err}")),
        }
    }

    fn paste_into(&self, dest: Option<PathBuf>) {
        let Some(dest) = dest else {
            return;
        };
        let version = clipboard_version();
        if let Ok(Some((paths, effect))) = clipboard_read_files(self.hwnd) {
            let is_move = effect == DropEffect::Move;
            self.spawn_file_op(paths, dest, is_move, is_move.then_some(version), None);
        }
    }

    fn delete_paths(&mut self, paths: Vec<PathBuf>, permanent: bool) {
        if !self.holds_real_items() {
            self.feedback(
                "These items cannot be deleted here. Open the folder that contains them.",
            );
            return;
        }
        if paths.is_empty() {
            self.feedback("No item is selected.");
            return;
        }
        if permanent {
            self.pending_action = Some(DeferredExplorerAction::ConfirmPermanentDelete(paths));
            return;
        }
        self.spawn_delete_worker(paths, false);
    }

    fn spawn_delete_worker(&self, paths: Vec<PathBuf>, permanent: bool) {
        let backend = self.create_worker_backend();
        self.spawn_operation("oxiplorer-delete", move || {
            let (outcome, verb, suffix) = if permanent {
                (backend.delete_permanent(&paths), "Permanently deleted", "")
            } else {
                (
                    backend.delete_to_recycle(&paths),
                    "Moved",
                    " to Recycle Bin",
                )
            };
            OpCompletion::from_transfer(outcome, verb, suffix, paths.len(), None)
        });
    }

    fn request_rename(&mut self, row: usize) {
        if self.current_dir().is_some() && self.view.visible_entry(row).is_some() {
            self.pending_action = Some(DeferredExplorerAction::Rename(row));
        } else {
            self.feedback("Open the containing folder to rename this item.");
        }
    }

    fn do_create_folder(&mut self) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let mut candidate = dir.join("New folder");
        let mut n = 2u32;
        while candidate.exists() {
            candidate = dir.join(format!("New folder ({n})"));
            n += 1;
        }
        let backend = WindowsShellOpBackend::new(self.hwnd);
        match backend.create_dir(&candidate) {
            Ok(rec) => {
                self.undo.push(rec);
                if let Some(name) = candidate
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                {
                    self.tabs.active_mut().pending_select = Some(name);
                    self.pending_rename = true;
                }
                self.refresh_folder(false);
                self.pending_announcement = Some("Created new folder, enter new name".to_string());
            }
            Err(err) => self.feedback(&format!("Could not create folder. {err}")),
        }
    }

    fn do_create_file(&mut self) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let mut candidate = dir.join("New Text Document.txt");
        let mut n = 2u32;
        while candidate.exists() {
            candidate = dir.join(format!("New Text Document ({n}).txt"));
            n += 1;
        }
        let backend = WindowsShellOpBackend::new(self.hwnd);
        match backend.create_file(&candidate) {
            Ok(rec) => {
                self.undo.push(rec);
                if let Some(name) = candidate
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                {
                    self.tabs.active_mut().pending_select = Some(name);
                }
                self.refresh_folder(false);
                self.pending_announcement = Some("Created new text file".to_string());
            }
            Err(err) => self.feedback(&format!("Could not create file. {err}")),
        }
    }

    fn start_revert(&mut self, redo: bool) {
        if self.reverting {
            self.feedback("The previous undo or redo is still running.");
            return;
        }
        let record = if redo {
            self.undo.take_redo()
        } else {
            self.undo.take_undo()
        };
        let Some(record) = record else {
            self.feedback(if redo {
                "Nothing to redo."
            } else {
                "Nothing to undo."
            });
            return;
        };
        let backend = self.create_worker_backend();
        self.reverting = self.spawn_operation("oxiplorer-undo", move || OpCompletion::Reverted {
            redo,
            reverted: record.revert(&backend),
        });
    }

    fn finish_revert(&mut self, redo: bool, reverted: Reverted) -> String {
        self.reverting = false;
        let action = if redo { "Redo" } else { "Undo" };
        let message = match &reverted.outcome {
            Ok(_) if reverted.remaining.is_none() && redo => "Redid file operation".to_string(),
            Ok(_) if reverted.remaining.is_none() => "Undid last file operation".to_string(),
            Ok(count) => format!("{action} finished only {count} item(s)"),
            Err(FileOpError::Cancelled) => format!("{action} cancelled"),
            Err(err) => format!("{action} failed: {err}"),
        };
        if redo {
            self.undo.finish_redo(reverted.inverse, reverted.remaining);
        } else {
            self.undo.finish_undo(reverted.inverse, reverted.remaining);
        }
        message
    }

    fn compress_paths(&mut self, paths: Vec<PathBuf>) {
        let folder = self
            .current_dir()
            .or_else(|| paths.first()?.parent().map(Path::to_path_buf));
        if let (Some(folder), false) = (folder, paths.is_empty()) {
            self.pending_action = Some(DeferredExplorerAction::CompressDialog(paths, folder));
        }
    }

    fn spawn_compress_worker(
        &self,
        paths: Vec<PathBuf>,
        dest: PathBuf,
        format: ArchiveFormat,
        level: CompressionLevel,
        password: Option<String>,
    ) {
        self.spawn_operation("oxiplorer-compress", move || {
            let cancel = AtomicBool::new(false);
            match compress_archive_with_password(
                &paths,
                &dest,
                format,
                level,
                password.as_deref(),
                &cancel,
                &mut |_, _| {},
            ) {
                Ok(n) => OpCompletion::Created {
                    announcement: format!("Compressed {n} item(s) to {}", dest.display()),
                    output: dest,
                },
                Err(e) => OpCompletion::Error(e.to_string()),
            }
        });
    }

    fn extract_first_archive(&mut self, paths: Vec<PathBuf>) {
        if let Some(archive) = paths.into_iter().find(|p| is_archive_path(p)) {
            self.pending_action = Some(DeferredExplorerAction::ExtractDialog(archive));
        }
    }

    fn spawn_extract_worker(
        &self,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        password: Option<String>,
        open_after: bool,
    ) {
        self.spawn_operation("oxiplorer-extract", move || {
            let cancel = AtomicBool::new(false);
            match extract_archive_with_password(
                &archive_path,
                &dest_dir,
                password.as_deref(),
                &cancel,
                &mut |_, _| {},
            ) {
                Ok(count) => OpCompletion::Extracted {
                    destination: dest_dir,
                    open_after,
                    count,
                },
                Err(e) => OpCompletion::Error(e.to_string()),
            }
        });
    }

    fn spawn_remote_download(&self, url: RemoteUrl, dest_file: PathBuf) {
        self.set_status_text(&format!("Downloading {}...", dest_file.display()));
        self.spawn_operation("oxiplorer-remote-dl", move || {
            match download_remote_file(&url, &dest_file) {
                Ok(()) => OpCompletion::finished(format!("Downloaded to {}", dest_file.display())),
                Err(e) => OpCompletion::Error(e.to_string()),
            }
        });
    }

    /// Uploads right away when the name is free, otherwise asks first.
    fn spawn_remote_upload(&self, local_file: PathBuf, folder: RemoteUrl, name: String) {
        self.set_status_text(&format!("Uploading {name}..."));
        self.spawn_operation("oxiplorer-remote-up", move || {
            let target = folder.join_child(&name);
            let question = match list_remote_directory(&folder) {
                Ok(entries) if !entries.iter().any(|e| e.name.eq_ignore_ascii_case(&name)) => {
                    return upload_file(&local_file, &target, &name);
                }
                Ok(_) => format!("{name} already exists on the server. Replace it?"),
                Err(err) => format!(
                    "Could not check whether {name} already exists on the server. {err}\r\n\r\n\
                     Upload it anyway and replace any file with the same name?"
                ),
            };
            OpCompletion::ConfirmUpload(PendingUpload {
                local_file,
                target,
                name,
                question,
            })
        });
    }

    fn restore_recycled(&self, items: Vec<RecycleItem>) {
        if items.is_empty() {
            return;
        }
        let backend = self.create_worker_backend();
        self.spawn_operation("oxiplorer-restore", move || {
            let pairs: Vec<(PathBuf, PathBuf)> = items
                .into_iter()
                .map(|item| (item.recycle_data_path, item.original_path))
                .collect();
            let outcome = backend.relocate(&pairs).map(|done| Transfer {
                record: None,
                ..done
            });
            for (data, _) in &pairs {
                remove_orphaned_metadata(data);
            }
            OpCompletion::from_transfer(outcome, "Restored", " from Recycle Bin", pairs.len(), None)
        });
    }

    fn copy_paths_as_text(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let joined = paths
            .iter()
            .map(|p| format!("\"{}\"", p.display()))
            .collect::<Vec<_>>()
            .join("\r\n");
        if clipboard_copy_text(self.hwnd, &joined).is_ok() {
            UiaAnnouncer::announce(
                self.hwnd,
                &format!("Copied {} path(s) to clipboard", paths.len()),
            );
        }
    }

    fn focus_list(&mut self) {
        self.last_focused = self.list.hwnd();
        // SAFETY: The window owns the file list for its lifetime.
        let _ = unsafe { SetFocus(self.last_focused) };
    }

    fn pin_action(&self) -> &'static str {
        if self
            .current_dir()
            .is_some_and(|path| self.config.borrow().quick_access.contains(&path))
        {
            "Unpin current folder from Quick Access\tCtrl+D"
        } else {
            "Pin current folder to Quick Access\tCtrl+D"
        }
    }

    fn toggle_pin(&mut self) {
        let Some(path) = self.current_dir().filter(|path| path.is_dir()) else {
            self.feedback("Open a local folder to pin it to Quick Access.");
            return;
        };
        let mut cfg = self.config.borrow().clone();
        let pinned = if cfg.quick_access.contains(&path) {
            cfg.quick_access.retain(|p| p != &path);
            false
        } else {
            cfg.quick_access.push(path.clone());
            true
        };
        if crate::preferences::save(self.hwnd, &cfg) {
            self.apply_preferences(cfg);
            let action = if pinned { "Pinned to" } else { "Unpinned from" };
            self.feedback(&format!("{action} Quick Access. {}", path.display()));
        }
    }

    fn apply_preferences(&mut self, updated: AppConfig) {
        let pins_changed = self.displayed_pins != updated.quick_access;
        if pins_changed {
            self.tree.populate_root(
                &updated.quick_access,
                &updated.saved_network,
                &mut self.icons,
            );
            self.displayed_pins.clone_from(&updated.quick_access);
        }
        if self.view_mode != updated.view_mode {
            self.view_mode = updated.view_mode;
            self.list.set_view_mode(updated.view_mode);
        }
        let hidden_changed = self.view.show_hidden() != updated.show_hidden;
        *self.config.borrow_mut() = updated;
        if hidden_changed {
            self.request_projection(ViewChange::Hidden);
        }
        if pins_changed && matches!(self.tabs.active().location, Location::QuickAccess) {
            self.load_active_tab();
        }
        // SAFETY: Extension visibility changes invalidate virtual row labels.
        let _ = unsafe { InvalidateRect(self.list.hwnd(), None, false) };
    }

    fn toggle_hidden_files(&mut self) {
        let mut updated = self.config.borrow().clone();
        updated.show_hidden = !updated.show_hidden;
        if crate::preferences::save(self.hwnd, &updated) {
            self.apply_preferences(updated);
        }
    }

    fn apply_sort(&mut self, spec: SortSpec) {
        self.tabs.active_mut().sort = spec;
        self.tabs.set_default_sort(spec);
        let mut updated = self.config.borrow().clone();
        if updated.sort != spec {
            updated.sort = spec;
            if crate::preferences::save(self.hwnd, &updated) {
                *self.config.borrow_mut() = updated;
            }
        }
        self.request_projection(ViewChange::Sort);
    }

    fn sort_description(spec: SortSpec) -> String {
        let col_name = match spec.column {
            SortColumn::Name => "Name",
            SortColumn::Modified => "Date modified",
            SortColumn::Type => "Type",
            SortColumn::Size => "Size",
            SortColumn::Attributes => "Attributes",
        };
        let dir_name = if spec.direction == SortDirection::Ascending {
            "ascending"
        } else {
            "descending"
        };
        format!("Sorted by {col_name}, {dir_name}")
    }

    fn cycle_pane(&mut self, backwards: bool) {
        let panes = [
            self.tab_bar.hwnd(),
            self.address_bar.address_hwnd(),
            self.address_bar.search_hwnd(),
            self.tree.hwnd(),
            self.list.hwnd(),
            self.status_hwnd,
        ];
        // SAFETY: Read-only focus query.
        let focused = unsafe { GetFocus() };
        let cur = panes.iter().position(|&h| h == focused).unwrap_or(4);
        let next = if backwards {
            if cur == 0 {
                panes.len() - 1
            } else {
                cur - 1
            }
        } else {
            (cur + 1) % panes.len()
        };
        let target = panes[next];
        self.last_focused = target;
        // SAFETY: Moves keyboard focus to target accessible pane.
        let _ = unsafe { SetFocus(target) };
        if target == self.status_hwnd {
            // The native status bar's accessible name is constant. Read its live text on F6.
            let mut text = [0u16; 1024];
            // SAFETY: The status control is local and the buffer stays live through this call.
            let len = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(target, &mut text)
            };
            if len > 0 {
                UiaAnnouncer::announce(self.hwnd, &from_wide(&text));
            }
        }
    }

    fn handle_key_shortcut(&mut self, vk: u16) -> bool {
        // SAFETY: Read-only modifier key state queries.
        let ctrl = unsafe { (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0 };
        let alt = unsafe { (GetKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 };
        // SAFETY: Read-only focus query.
        let focused = unsafe { GetFocus() };
        let in_address = focused == self.address_bar.address_hwnd();
        let in_search = focused == self.address_bar.search_hwnd();
        let in_list = focused == self.list.hwnd();

        if self.is_editing() {
            return false;
        }

        if vk == VK_RETURN.0 && !ctrl && !alt {
            // SAFETY: Activate only the native buttons belonging to this Explorer toolbar.
            let id =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(focused) } as usize;
            if matches!(
                id,
                ID_BTN_NEW_TAB
                    | ID_BTN_CLOSE_TAB
                    | ID_BTN_BACK
                    | ID_BTN_FORWARD
                    | ID_BTN_UP
                    | ID_BTN_REFRESH
            ) {
                self.handle_command(id, 0);
                return true;
            }
        }

        if vk == VK_RETURN.0 && !ctrl && !alt && focused == self.tree.hwnd() {
            self.open_tree_selection();
            return true;
        }

        // Standard Win32 dialog-style Tab / Shift+Tab traversal across all WS_TABSTOP controls.
        if vk == VK_TAB.0 && !ctrl && !alt {
            // SAFETY: Queries next/previous WS_TABSTOP child control inside our Explorer window.
            if let Ok(next) = unsafe { GetNextDlgTabItem(self.hwnd, focused, shift) } {
                if !next.0.is_null() {
                    self.last_focused = next;
                    // SAFETY: Moves keyboard focus to the next tab-stop control.
                    let _ = unsafe { SetFocus(next) };
                    return true;
                }
            }
        }

        // Pane cycling (F6 / Shift+F6)
        if vk == VK_F6.0 && !ctrl && !alt {
            self.cycle_pane(shift);
            return true;
        }

        if ctrl && shift && !alt && vk == b'P' as u16 {
            self.pending_action = Some(DeferredExplorerAction::FindCommand);
            return true;
        }

        // Address bar focus (Alt+D / Ctrl+L / F4)
        if (alt && !ctrl && vk == b'D' as u16)
            || (ctrl && !alt && vk == b'L' as u16)
            || (!ctrl && !alt && vk == VK_F4.0)
        {
            self.last_focused = self.address_bar.address_hwnd();
            self.address_bar.focus_address();
            return true;
        }

        // Search focus (Ctrl+F / Ctrl+E)
        if ctrl && !alt && (vk == b'F' as u16 || vk == b'E' as u16) {
            self.last_focused = self.address_bar.search_hwnd();
            self.address_bar.focus_search();
            return true;
        }

        // Global navigation & tab shortcuts work regardless of whether focus is in Address/Search/List.
        if alt && vk == VK_LEFT.0 {
            if self.tabs.go_back() {
                self.load_active_tab();
            }
            return true;
        }
        if alt && vk == VK_RIGHT.0 {
            if self.tabs.go_forward() {
                self.load_active_tab();
            }
            return true;
        }
        if alt && vk == VK_UP.0 {
            if self.tabs.go_up() {
                self.load_active_tab();
            }
            return true;
        }

        if ctrl && !alt && !shift && vk == b'D' as u16 {
            self.toggle_pin();
            return true;
        }
        if ctrl && !alt && shift && vk == b'T' as u16 {
            self.reopen_tab();
            return true;
        }
        // Tab shortcuts
        if ctrl && !alt && !shift && vk == b'T' as u16 {
            let loc = self.tabs.active().location.clone();
            self.tabs.new_tab(loc);
            self.load_active_tab();
            UiaAnnouncer::announce(
                self.hwnd,
                &format!("New tab, {} tabs open", self.tabs.tabs().len()),
            );
            return true;
        }
        if ctrl && !alt && !shift && vk == b'W' as u16 {
            if self.tabs.tabs().len() > 1 {
                let idx = self.tabs.active_index();
                if self.tabs.close_tab(idx) {
                    self.load_active_tab();
                    UiaAnnouncer::announce(
                        self.hwnd,
                        &format!("Closed tab, {} tabs remaining", self.tabs.tabs().len()),
                    );
                }
            } else {
                // SAFETY: Closes window when closing the last tab via Ctrl+W.
                let _ = unsafe { PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            return true;
        }
        if ctrl && vk == VK_TAB.0 {
            if shift {
                self.tabs.prev_tab();
            } else {
                self.tabs.next_tab();
            }
            self.load_active_tab();
            UiaAnnouncer::announce(
                self.hwnd,
                &format!("Tab {}", self.tabs.active().location.display_title()),
            );
            return true;
        }
        if ctrl && !alt && (b'1' as u16..=b'9' as u16).contains(&vk) {
            let idx = (vk - b'1' as u16) as usize;
            if self.tabs.switch_to(idx) {
                self.load_active_tab();
            }
            return true;
        }
        if ctrl && !alt && !shift && vk == b'N' as u16 {
            self.open_new_window();
            return true;
        }
        if ctrl && !alt && shift && vk == b'N' as u16 {
            self.do_create_folder();
            return true;
        }
        if ctrl && !alt && vk == b'H' as u16 {
            self.toggle_hidden_files();
            return true;
        }
        if vk == VK_F5.0 {
            self.refresh_folder(false);
            return true;
        }

        // Enter / Escape inside Address bar or Search box (plain editing keys stay in the Edit box)
        if in_address {
            if vk == VK_RETURN.0 {
                self.navigate_from_address_bar();
                return true;
            }
            if vk == VK_ESCAPE.0 {
                self.address_bar
                    .set_address_text(&self.tabs.active().location.address_text());
                self.focus_list();
                return true;
            }
            return false;
        }
        if in_search {
            if vk == VK_RETURN.0 {
                self.start_recursive_search();
                return true;
            }
            if vk == VK_ESCAPE.0 {
                self.address_bar.clear_search();
                self.on_search_text_changed();
                self.focus_list();
                return true;
            }
            return false;
        }

        if ctrl && shift && vk == b'C' as u16 {
            self.copy_paths_as_text(&self.selected_full_paths());
            return true;
        }

        // File list actions
        if in_list {
            if vk == VK_ESCAPE.0 {
                if !self.address_bar.search_text().is_empty() {
                    self.address_bar.clear_search();
                    self.on_search_text_changed();
                    return true;
                }
                let running = self.running_cancel_flags();
                if !running.is_empty() {
                    self.pending_action = Some(DeferredExplorerAction::ConfirmStop(running));
                    return true;
                }
                if matches!(self.tabs.active().location, Location::Search { .. }) {
                    if self.tabs.go_back() || self.tabs.go_up() {
                        self.load_active_tab();
                    }
                    return true;
                }
            }
            if vk == VK_RETURN.0 && alt {
                if let Some(first) = self.selected_full_paths().first() {
                    let _ = show_properties_dialog(self.hwnd, first);
                }
                return true;
            }
            if vk == VK_RETURN.0 && !ctrl && !alt {
                self.activate_focused_item();
                return true;
            }
            if vk == VK_BACK.0 && !ctrl && !alt {
                if self.tabs.go_up() {
                    self.load_active_tab();
                }
                return true;
            }
            if vk == VK_F2.0 {
                if let Some(row) = self.list.focused_row() {
                    self.request_rename(row);
                }
                return true;
            }
            if vk == VK_DELETE.0 {
                self.delete_paths(self.selected_full_paths(), shift);
                return true;
            }
            if ctrl && !alt && vk == b'A' as u16 {
                self.select_all_items();
                return true;
            }
            if ctrl && !alt && vk == b'C' as u16 {
                self.copy_or_cut(&self.selected_full_paths(), DropEffect::Copy);
                return true;
            }
            if ctrl && !alt && vk == b'X' as u16 {
                self.copy_or_cut(&self.selected_full_paths(), DropEffect::Move);
                return true;
            }
            if ctrl && !alt && vk == b'V' as u16 {
                self.paste_into(self.current_dir());
                return true;
            }
            if ctrl && !alt && vk == b'Z' as u16 {
                self.start_revert(false);
                return true;
            }
            if ctrl && !alt && vk == b'Y' as u16 {
                self.start_revert(true);
                return true;
            }
            if vk == VK_APPS.0 || (shift && vk == VK_F10.0) {
                let pt = self.focused_item_screen_point();
                self.pending_action = Some(DeferredExplorerAction::ContextMenu(pt));
                return true;
            }
        }

        false
    }

    fn select_all_items(&mut self) {
        let caret = self.list.focused_row();
        let selection = self.view.selection_mut();
        selection.select_all();
        selection.set_caret(caret);
        self.list.sync_selection_from_set(self.view.selection());
        self.update_status_summary();
        UiaAnnouncer::announce(
            self.hwnd,
            &format!("Selected all {} items", self.view.visible_len()),
        );
    }

    fn focused_item_screen_point(&self) -> POINT {
        let mut pt = POINT::default();
        if let Some(row) = self.list.focused_row() {
            let mut rc = RECT::default();
            // SAFETY: Queries bounding rect of focused item inside ListView.
            unsafe {
                let _ = SendMessageW(
                    self.list.hwnd(),
                    LVM_GETITEMRECT,
                    WPARAM(row),
                    LPARAM(std::ptr::from_mut(&mut rc) as isize),
                );
                pt.x = rc.left + 16;
                pt.y = rc.bottom;
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.list.hwnd(), &mut pt);
            }
            return pt;
        }
        // SAFETY: Fallback to current cursor position.
        let _ = unsafe { GetCursorPos(&mut pt) };
        pt
    }

    fn reopen_tab(&mut self) {
        if self.tabs.reopen_closed() {
            let title = self.tabs.active().location.display_title();
            self.load_active_tab();
            self.focus_list();
            self.feedback(&format!(
                "Reopened {title}, {} tabs open",
                self.tabs.tabs().len()
            ));
        } else {
            self.feedback("No closed tabs to reopen.");
        }
    }

    fn available_commands(&self) -> Vec<(usize, String)> {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenu, GetMenuItemCount, GetMenuItemID, GetMenuState, GetMenuStringW, GetSubMenu,
            MF_BYPOSITION, MF_DISABLED,
        };
        let mut commands = Vec::new();
        // SAFETY: Read the window's own native menu on the UI thread. Skip separators,
        // disabled items and command search itself. Keep normal command confirmations.
        unsafe {
            let bar = GetMenu(self.hwnd);
            for i in 0..GetMenuItemCount(bar) {
                let menu = GetSubMenu(bar, i);
                self.update_popup(menu, i as u16);
                for pos in 0..GetMenuItemCount(menu) {
                    let id = GetMenuItemID(menu, pos) as usize;
                    if matches!(id, 0 | ID_MENU_FIND_COMMAND)
                        || id > u16::MAX as usize
                        || GetMenuState(menu, pos as u32, MF_BYPOSITION)
                            & (MF_DISABLED | MF_GRAYED).0
                            != 0
                    {
                        continue;
                    }
                    let mut buf = [0u16; 256];
                    let len = GetMenuStringW(menu, pos as u32, Some(&mut buf), MF_BYPOSITION);
                    if len > 0 {
                        let label = from_wide(&buf).replace('&', "").replace('\t', "    ");
                        commands.push((id, label));
                    }
                }
            }
        }
        commands
    }

    fn update_popup(&self, menu: HMENU, index: u16) {
        let relabel = |id: usize, label: &str| {
            let wide = to_wide(label);
            // SAFETY: Modify the existing command in place, preserving its ID and menu position.
            let _ = unsafe {
                ModifyMenuW(
                    menu,
                    id as u32,
                    MF_BYCOMMAND | MF_STRING,
                    id,
                    PCWSTR(wide.as_ptr()),
                )
            };
        };
        let enable = |id: usize, enabled: bool| {
            let flag = if enabled { MF_ENABLED } else { MF_GRAYED };
            // SAFETY: The popup belongs to the current window and is still live.
            let _ = unsafe { EnableMenuItem(menu, id as u32, MF_BYCOMMAND | flag) };
        };
        let radio = |first: usize, last: usize, checked: usize| {
            // SAFETY: IDs for each menu group are contiguous and unique.
            let _ = unsafe {
                CheckMenuRadioItem(
                    menu,
                    first as u32,
                    last as u32,
                    checked as u32,
                    MF_BYCOMMAND.0,
                )
            };
        };
        let tab = self.tabs.active();
        let cfg = self.config.borrow();
        match index {
            0 => {
                let path = self.current_dir().is_some();
                let selected = self.list.selected_count() > 0;
                let file_target =
                    matches!(tab.location, Location::Path(_) | Location::Search { .. });
                enable(ID_MENU_REOPEN_TAB, self.tabs.can_reopen());
                enable(ID_MENU_OPEN_ITEM, selected);
                enable(ID_CMD_NEW_FOLDER, path);
                enable(ID_CMD_NEW_FILE, path);
                enable(ID_CMD_RENAME, path && self.list.selected_count() == 1);
                enable(ID_CMD_DELETE, selected && file_target);
                enable(ID_MENU_PERM_DELETE, selected && file_target);
                enable(
                    ID_MENU_PROPERTIES,
                    selected && !matches!(tab.location, Location::RecycleBin | Location::Remote(_)),
                );
            }
            1 => {
                let selected = self.list.selected_count() > 0
                    && !matches!(tab.location, Location::RecycleBin | Location::Remote(_));
                enable(ID_MENU_UNDO, self.undo.can_undo());
                enable(ID_MENU_REDO, self.undo.can_redo());
                enable(ID_CMD_PASTE, self.current_dir().is_some());
                enable(
                    ID_CMD_CUT,
                    selected && matches!(tab.location, Location::Path(_) | Location::Search { .. }),
                );
                enable(ID_CMD_COPY, selected);
                enable(ID_MENU_COPY_PATH, selected);
                enable(ID_MENU_SELECT_ALL, self.view.visible_len() > 0);
            }
            2 => {
                relabel(ID_MENU_TOGGLE_HIDDEN, hidden_action(cfg.show_hidden));
                radio(
                    ID_MENU_VIEW_DETAILS,
                    ID_MENU_VIEW_LARGE,
                    match self.view_mode {
                        ViewMode::Details => ID_MENU_VIEW_DETAILS,
                        ViewMode::List => ID_MENU_VIEW_LIST,
                        ViewMode::SmallIcons => ID_MENU_VIEW_SMALL,
                        ViewMode::LargeIcons => ID_MENU_VIEW_LARGE,
                    },
                );
                radio(
                    ID_MENU_SORT_NAME,
                    ID_MENU_SORT_SIZE,
                    match tab.sort.column {
                        SortColumn::Name => ID_MENU_SORT_NAME,
                        SortColumn::Modified => ID_MENU_SORT_MODIFIED,
                        SortColumn::Type => ID_MENU_SORT_TYPE,
                        SortColumn::Size => ID_MENU_SORT_SIZE,
                        SortColumn::Attributes => 0,
                    },
                );
                radio(
                    ID_MENU_SORT_ASC,
                    ID_MENU_SORT_DESC,
                    if tab.sort.direction == SortDirection::Ascending {
                        ID_MENU_SORT_ASC
                    } else {
                        ID_MENU_SORT_DESC
                    },
                );
            }
            3 => {
                relabel(ID_MENU_PIN_FOLDER, self.pin_action());
                enable(
                    ID_MENU_PIN_FOLDER,
                    matches!(tab.location, Location::Path(_)),
                );
                enable(ID_BTN_BACK, !tab.back_stack.is_empty());
                enable(ID_BTN_FORWARD, !tab.forward_stack.is_empty());
                enable(ID_BTN_UP, tab.location.parent().is_some());
            }
            4 => {
                relabel(ID_MENU_START_COMPANION, StartCompanion::action_label());
                enable(ID_MENU_START_COMPANION, true);
                relabel(
                    ID_MENU_TOGGLE_START_STYLE,
                    start_style_action(cfg.start_menu_style),
                );
                enable(
                    ID_MENU_UPLOAD_REMOTE,
                    matches!(tab.location, Location::Remote(_)),
                );
                enable(
                    ID_CMD_RECYCLE_RESTORE,
                    matches!(tab.location, Location::RecycleBin) && self.list.selected_count() > 0,
                );
                enable(
                    ID_CMD_ZIP,
                    self.current_dir().is_some() && self.list.selected_count() > 0,
                );
                let sel_count = self.list.selected_count();
                let has_archive = if sel_count == 0 {
                    false
                } else if sel_count <= 16 {
                    self.list.selected_rows().into_iter().any(|r| {
                        self.view
                            .visible_entry(r)
                            .is_some_and(|e| !e.meta.is_dir() && is_archive_path(Path::new(e.name)))
                    })
                } else {
                    self.list
                        .focused_row()
                        .and_then(|r| self.view.visible_entry(r))
                        .is_some_and(|e| !e.meta.is_dir() && is_archive_path(Path::new(e.name)))
                };
                enable(
                    ID_CMD_UNZIP,
                    matches!(tab.location, Location::Path(_) | Location::Search { .. })
                        && has_archive,
                );
            }
            _ => {}
        }
    }

    fn handle_command(&mut self, id: usize, notify_code: u16) {
        if id == ID_EDIT_SEARCH && notify_code == EN_CHANGE as u16 {
            self.on_search_text_changed();
            return;
        }
        match id {
            ID_MENU_REOPEN_TAB => self.reopen_tab(),
            ID_MENU_PIN_FOLDER => self.toggle_pin(),
            ID_BTN_NEW_TAB => {
                let loc = self.tabs.active().location.clone();
                self.tabs.new_tab(loc);
                self.load_active_tab();
            }
            ID_BTN_CLOSE_TAB => {
                let idx = self.tabs.active_index();
                if self.tabs.close_tab(idx) {
                    self.load_active_tab();
                } else {
                    // SAFETY: Same last-tab behavior as Ctrl+W.
                    let _ = unsafe { PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
            }
            ID_BTN_BACK => {
                if self.tabs.go_back() {
                    self.load_active_tab();
                }
            }
            ID_BTN_FORWARD => {
                if self.tabs.go_forward() {
                    self.load_active_tab();
                }
            }
            ID_BTN_UP => {
                if self.tabs.go_up() {
                    self.load_active_tab();
                }
            }
            ID_BTN_REFRESH => self.refresh_folder(false),
            ID_CMD_NEW_FOLDER => self.do_create_folder(),
            ID_CMD_NEW_FILE => self.do_create_file(),
            ID_CMD_CUT => self.copy_or_cut(&self.selected_full_paths(), DropEffect::Move),
            ID_CMD_COPY => self.copy_or_cut(&self.selected_full_paths(), DropEffect::Copy),
            ID_CMD_PASTE => self.paste_into(self.current_dir()),
            ID_CMD_RENAME => {
                if let Some(row) = self.list.focused_row() {
                    self.request_rename(row);
                }
            }
            ID_CMD_DELETE => self.delete_paths(self.selected_full_paths(), false),
            ID_CMD_ZIP => self.compress_paths(self.selected_full_paths()),
            ID_CMD_UNZIP => self.extract_first_archive(self.selected_full_paths()),
            ID_CMD_RECYCLE_RESTORE => self.restore_recycled(self.selected_recycled()),
            // Native menu bar commands (Alt+F, Alt+E, Alt+V, Alt+G, Alt+T, Alt+H)
            ID_MENU_NEW_WINDOW => self.open_new_window(),
            ID_MENU_OPEN_ITEM => self.activate_focused_item(),
            ID_MENU_PROPERTIES => {
                if let Some(first) = self.selected_full_paths().first() {
                    let _ = show_properties_dialog(self.hwnd, first);
                }
            }
            ID_MENU_EXIT => {
                // SAFETY: Requests clean window close from File -> Exit.
                let _ = unsafe { PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            ID_MENU_UNDO => self.start_revert(false),
            ID_MENU_REDO => self.start_revert(true),
            ID_MENU_COPY_PATH => self.copy_paths_as_text(&self.selected_full_paths()),
            ID_MENU_SELECT_ALL => {
                self.select_all_items();
            }
            ID_MENU_PERM_DELETE => self.delete_paths(self.selected_full_paths(), true),
            ID_MENU_VIEW_DETAILS => self.apply_view_mode(ViewMode::Details, "Details view"),
            ID_MENU_VIEW_LIST => self.apply_view_mode(ViewMode::List, "List view"),
            ID_MENU_VIEW_SMALL => self.apply_view_mode(ViewMode::SmallIcons, "Small icons view"),
            ID_MENU_VIEW_LARGE => self.apply_view_mode(ViewMode::LargeIcons, "Large icons view"),
            ID_MENU_SORT_NAME => {
                let mut s = self.tabs.active().sort;
                s.column = SortColumn::Name;
                self.apply_sort(s);
            }
            ID_MENU_SORT_MODIFIED => {
                let mut s = self.tabs.active().sort;
                s.column = SortColumn::Modified;
                self.apply_sort(s);
            }
            ID_MENU_SORT_TYPE => {
                let mut s = self.tabs.active().sort;
                s.column = SortColumn::Type;
                self.apply_sort(s);
            }
            ID_MENU_SORT_SIZE => {
                let mut s = self.tabs.active().sort;
                s.column = SortColumn::Size;
                self.apply_sort(s);
            }
            ID_MENU_SORT_ASC => {
                let mut s = self.tabs.active().sort;
                s.direction = SortDirection::Ascending;
                self.apply_sort(s);
            }
            ID_MENU_SORT_DESC => {
                let mut s = self.tabs.active().sort;
                s.direction = SortDirection::Descending;
                self.apply_sort(s);
            }
            ID_MENU_TOGGLE_HIDDEN => self.toggle_hidden_files(),
            ID_MENU_GO_THIS_PC => self.navigate_to(Location::ThisPc),
            ID_MENU_GO_QUICK_ACCESS => self.navigate_to(Location::QuickAccess),
            ID_MENU_GO_RECYCLE_BIN => self.navigate_to(Location::RecycleBin),
            ID_MENU_GO_NETWORK => self.navigate_to(Location::Network),
            ID_MENU_FOCUS_ADDRESS => self.address_bar.focus_address(),
            ID_MENU_FOCUS_SEARCH => self.address_bar.focus_search(),
            ID_MENU_MAP_DRIVE => {
                let _ = explorer_win32::shell_ops::shell_execute(
                    self.hwnd,
                    std::path::Path::new("rundll32.exe"),
                    None,
                    Some("shell32.dll,SHHelpShortcuts_RunDLL Connect"),
                );
            }
            ID_MENU_CONNECT_REMOTE => {
                self.pending_action = Some(DeferredExplorerAction::RemoteConnectDialog);
            }
            ID_MENU_UPLOAD_REMOTE => {
                if let Location::Remote(url) = self.tabs.active().location.clone() {
                    self.pending_action = Some(DeferredExplorerAction::RemoteUpload(url));
                } else {
                    let msg = "Open an FTP, SFTP, or WebDAV folder first before uploading";
                    self.set_status_text(msg);
                    UiaAnnouncer::announce(self.hwnd, msg);
                }
            }
            ID_MENU_SETTINGS => {
                self.pending_action = Some(DeferredExplorerAction::SettingsDialog);
            }
            ID_MENU_FIND_COMMAND => self.pending_action = Some(DeferredExplorerAction::FindCommand),
            ID_MENU_START_COMPANION => match StartCompanion::toggle_running() {
                Ok(message) => self.feedback(message),
                Err(err) => self.feedback(&format!("Start Menu companion failed. {err}")),
            },
            ID_MENU_TOGGLE_START_STYLE => {
                let mut updated = self.config.borrow().clone();
                updated.start_menu_style = match updated.start_menu_style {
                    StartMenuStyle::Win11 => StartMenuStyle::ClassicWin7,
                    StartMenuStyle::ClassicWin7 => StartMenuStyle::Win11,
                };
                if !crate::preferences::save(self.hwnd, &updated) {
                    return;
                }
                let next = updated.start_menu_style;
                *self.config.borrow_mut() = updated;
                UiaAnnouncer::announce(
                    self.hwnd,
                    match next {
                        StartMenuStyle::Win11 => "Start menu style set to Windows 11",
                        StartMenuStyle::ClassicWin7 => "Start menu style set to Classic Windows 7",
                    },
                );
            }
            ID_MENU_HELP_SHORTCUTS => {
                self.pending_action = Some(DeferredExplorerAction::HelpShortcuts);
            }
            ID_MENU_HELP_CHECK_UPDATE => {
                self.spawn_update_check();
            }
            ID_MENU_HELP_ABOUT => {
                self.pending_action = Some(DeferredExplorerAction::HelpAbout);
            }
            _ => {}
        }
    }

    fn spawn_update_check(&mut self) {
        if self.update_busy {
            self.checking_on_start = false;
            self.feedback("An update check or download is already in progress.");
            return;
        }
        self.update_busy = true;
        let tx = self.update_tx.clone();
        let wake = self.post_wake(WM_APP_UPDATE_DONE);
        let repo = resolve_update_repo();
        let current = explorer_core::version().to_string();
        if !self.checking_on_start {
            self.feedback("Checking GitHub for OxiPlorer updates...");
        }
        if let Err(err) = thread::Builder::new()
            .name("oxiplorer-update-check".to_string())
            .spawn(move || {
                let res = check_github_update(&repo, &current).map_err(|e| e.to_string());
                let _ = tx.send(res);
                wake();
            })
        {
            self.update_busy = false;
            self.checking_on_start = false;
            self.feedback(&format!("Could not check for updates. {err}"));
        }
    }

    fn drain_update_completions(&mut self) {
        let mut latest = None;
        while let Ok(res) = self.update_rx.try_recv() {
            latest = Some(res);
        }
        if let Some(res) = latest {
            self.update_busy = false;
            if std::mem::take(&mut self.checking_on_start) {
                if let Ok(UpdateStatus::UpdateAvailable(info)) = res {
                    self.feedback(&format!(
                        "OxiPlorer {} is available. Choose Check for updates in Help to review it.",
                        info.version
                    ));
                }
                return;
            }
            self.pending_action = Some(DeferredExplorerAction::UpdatePrompt(res));
        }
    }

    fn spawn_update_download_and_run(&mut self, info: ReleaseInfo) {
        self.update_busy = true;
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        let dest_dir = std::env::temp_dir().join("oxiplorer-updates");
        self.set_status_text(&format!(
            "Downloading OxiPlorer v{} installer...",
            info.version
        ));
        UiaAnnouncer::announce(
            self.hwnd,
            &format!("Downloading OxiPlorer version {}", info.version),
        );
        if let Err(err) = thread::Builder::new()
            .name("oxiplorer-update-dl".to_string())
            .spawn(move || {
                let result =
                    download_update_installer(&info, &dest_dir).map_err(|err| err.to_string());
                let _ = tx.send(OpCompletion::UpdateDownloaded(result));
                wake();
            })
        {
            self.update_busy = false;
            self.feedback(&format!("Could not start the download. {err}"));
        }
    }

    fn apply_view_mode(&mut self, mode: ViewMode, label: &str) {
        let mut updated = self.config.borrow().clone();
        updated.view_mode = mode;
        if !crate::preferences::save(self.hwnd, &updated) {
            return;
        }
        *self.config.borrow_mut() = updated;
        self.view_mode = mode;
        self.list.set_view_mode(mode);
        UiaAnnouncer::announce(self.hwnd, label);
    }

    fn handle_notify(&mut self, lparam: LPARAM) -> LRESULT {
        if lparam.0 == 0 {
            return LRESULT(0);
        }
        // SAFETY: `lparam` points to a valid `NMHDR` header for the duration of `WM_NOTIFY`.
        let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
        let id = hdr.idFrom;
        let code = hdr.code;

        if id == ID_LIST_FILES {
            match code {
                LVN_GETDISPINFOW => {
                    // SAFETY: `LVN_GETDISPINFOW` payload is `NMLVDISPINFOW`.
                    let lvdi = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                    let dir = self.current_dir().unwrap_or_default();
                    let show_ext = self.config.borrow().show_extensions;
                    VirtualListView::handle_get_disp_info_with_options(
                        lvdi,
                        &self.view,
                        &mut self.icons,
                        &dir,
                        show_ext,
                    );
                    if lvdi.item.mask.contains(LVIF_TEXT) {
                        let text = usize::try_from(lvdi.item.iItem)
                            .ok()
                            .and_then(|row| self.special_column_text(row, lvdi.item.iSubItem));
                        if let Some(text) = text {
                            VirtualListView::write_cell_text(lvdi, &text);
                        }
                    }
                    return LRESULT(0);
                }
                LVN_ODFINDITEMW => {
                    // SAFETY: `LVN_ODFINDITEMW` payload is `NMLVFINDITEMW`.
                    let find = unsafe { &*(lparam.0 as *const NMLVFINDITEMW) };
                    return LRESULT(VirtualListView::handle_od_find_item(find, &self.view));
                }
                LVN_COLUMNCLICK => {
                    // SAFETY: `LVN_COLUMNCLICK` payload is `NMLISTVIEW`.
                    let nmlv = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    let col = match nmlv.iSubItem {
                        0 => SortColumn::Name,
                        1 => SortColumn::Modified,
                        2 => SortColumn::Type,
                        3 => SortColumn::Size,
                        4 if self.tabs.active().location != Location::RecycleBin => {
                            SortColumn::Attributes
                        }
                        _ => return LRESULT(0),
                    };
                    let mut spec = self.tabs.active().sort;
                    if spec.column == col {
                        spec.direction = if spec.direction == SortDirection::Ascending {
                            SortDirection::Descending
                        } else {
                            SortDirection::Ascending
                        };
                    } else {
                        spec.column = col;
                        spec.direction = SortDirection::Ascending;
                    }
                    self.apply_sort(spec);
                    return LRESULT(0);
                }
                LVN_ITEMCHANGED => {
                    self.update_status_summary();
                    return LRESULT(0);
                }
                LVN_BEGINLABELEDITW => {
                    let lvdi = unsafe { &*(lparam.0 as *const NMLVDISPINFOW) };
                    let target = usize::try_from(lvdi.item.iItem).ok().and_then(|row| {
                        let entry = self.view.visible_entry(row)?;
                        Some(self.current_dir()?.join(entry.name))
                    });
                    if target.is_none() {
                        return LRESULT(1);
                    }
                    self.rename_target = target;
                    self.editing_label = true;
                    return LRESULT(0);
                }
                LVN_ENDLABELEDITW => {
                    self.editing_label = false;
                    let target = self.rename_target.take();
                    if self.refresh_pending {
                        self.schedule_refresh();
                    }
                    // SAFETY: `LVN_ENDLABELEDITW` payload is `NMLVDISPINFOW`.
                    let lvdi = unsafe { &*(lparam.0 as *const NMLVDISPINFOW) };
                    if lvdi.item.pszText.is_null() {
                        return LRESULT(0);
                    }
                    // SAFETY: `pszText` is NUL-terminated UTF-16 new filename.
                    let new_name = unsafe { lvdi.item.pszText.to_string() }.unwrap_or_default();
                    let Some(old_path) = target.filter(|path| {
                        !new_name.is_empty()
                            && path
                                .file_name()
                                .is_some_and(|n| n != std::ffi::OsStr::new(&new_name))
                    }) else {
                        return LRESULT(0);
                    };
                    // Defer IFileOperation outside WM_NOTIFY so no RefCell borrow is held
                    // while Windows pumps messages and restores focus to the File list.
                    self.pending_action =
                        Some(DeferredExplorerAction::CommitRename(old_path, new_name));
                    return LRESULT(1);
                }
                NM_DBLCLK => {
                    self.activate_focused_item();
                    return LRESULT(0);
                }
                NM_RCLICK => {
                    // SAFETY: `NM_RCLICK` from ListView carries `NMITEMACTIVATE` with client point.
                    let act = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
                    let mut pt = act.ptAction;
                    // SAFETY: Converts ListView client point to screen coordinates.
                    let _ = unsafe {
                        windows::Win32::Graphics::Gdi::ClientToScreen(self.list.hwnd(), &mut pt)
                    };
                    self.pending_action = Some(DeferredExplorerAction::ContextMenu(pt));
                    return LRESULT(0);
                }
                _ => {}
            }
        } else if id == ID_TREE_NAV {
            match code {
                TVN_ITEMEXPANDINGW => {
                    // SAFETY: `TVN_ITEMEXPANDINGW` payload is `NMTREEVIEWW`.
                    let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
                    self.tree.expand_node(nmtv.itemNew.hItem, &mut self.icons);
                    return LRESULT(0);
                }
                NM_CLICK => {
                    // A click on the node that is already selected changes no selection.
                    if let Some(kind) = self.tree.clicked_selection().cloned() {
                        let target = location_of_node(kind);
                        if self.tabs.active().location != target {
                            self.navigate_to(target);
                        }
                    }
                    return LRESULT(0);
                }
                TVN_SELCHANGEDW => {
                    // SAFETY: `TVN_SELCHANGEDW` payload is `NMTREEVIEWW`.
                    let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
                    // Arrow keys only move through the tree; Enter opens the folder.
                    if nmtv.action == TVC_BYMOUSE {
                        if let Some(kind) = self.tree.kind_of(nmtv.itemNew.hItem).cloned() {
                            self.navigate_to(location_of_node(kind));
                        }
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        } else if id == ID_TAB_CONTROL && code == TCN_SELCHANGE {
            if let Some(sel) = self.tab_bar.current_selection() {
                if self.tabs.switch_to(sel) {
                    self.load_active_tab();
                }
            }
        }
        LRESULT(0)
    }

    fn apply_theme_live(&mut self) {
        self.theme = detect_theme();
        init_app_dark_mode_menus(self.theme.dark_mode);
        apply_window_theme(self.hwnd, &self.theme, true);
        self.tab_bar.apply_theme(&self.theme);
        self.address_bar.apply_theme(&self.theme);
        self.tree.apply_theme(&self.theme);
        self.list.apply_theme(&self.theme);
        apply_control_theme(self.status_hwnd, &self.theme);
        // SAFETY: Forces full repaint of updated theme colors.
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, true);
        }
    }

    fn apply_dpi(&mut self, new_dpi: u32) {
        self.dpi = new_dpi;
        let old_font = self.font;
        self.font = create_ui_font(new_dpi, 9, false);
        self.tab_bar.set_font(self.font);
        self.address_bar.set_font(self.font);
        // SAFETY: Updates font on tree, list, and status bar.
        unsafe {
            for h in [self.tree.hwnd(), self.list.hwnd(), self.status_hwnd] {
                let _ = SendMessageW(h, WM_SETFONT, WPARAM(self.font.0 as usize), LPARAM(1));
            }
        }
        delete_font(old_font);
        self.layout_children();
    }
}

/// Stopping waits for the folder, which can take long on a network that went away.
fn stop_watching(watcher: DirectoryWatcher) {
    let _ = thread::Builder::new()
        .name("oxiplorer-unwatch".to_string())
        .spawn(move || drop(watcher));
}

fn location_of_node(kind: TreeNodeKind) -> Location {
    match kind {
        TreeNodeKind::QuickAccess => Location::QuickAccess,
        TreeNodeKind::ThisPc => Location::ThisPc,
        TreeNodeKind::RecycleBin => Location::RecycleBin,
        TreeNodeKind::Network => Location::Network,
        TreeNodeKind::Pinned(p)
        | TreeNodeKind::KnownFolder(p)
        | TreeNodeKind::Drive(p)
        | TreeNodeKind::Directory(p) => Location::Path(p),
        TreeNodeKind::NetworkShare(unc) => Location::Path(PathBuf::from(unc)),
    }
}

fn upload_file(local_file: &Path, target: &RemoteUrl, name: &str) -> OpCompletion {
    match upload_remote_file(local_file, target) {
        Ok(()) => OpCompletion::finished(format!("Uploaded {name}")),
        Err(e) => OpCompletion::Error(format!("Upload failed: {e}")),
    }
}

fn clone_explorer_state(hwnd: HWND) -> Option<Rc<RefCell<ExplorerWindow>>> {
    // SAFETY: Reads `Rc<RefCell<ExplorerWindow>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<ExplorerWindow>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state while this frame runs.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

fn check_hello(state_rc: &Rc<RefCell<ExplorerWindow>>, hwnd: HWND, prompt: &str) -> bool {
    let result = verify_windows_pin(hwnd, prompt);
    // SAFETY: Windows Security may have pumped WM_CLOSE while requesting consent.
    if !unsafe { IsWindow(hwnd) }.as_bool() {
        return false;
    }
    match result {
        Ok(true) => return true,
        Ok(false) => state_rc
            .borrow()
            .feedback("Windows Hello verification cancelled."),
        Err(e) => state_rc
            .borrow()
            .feedback(&format!("Windows Hello verification failed. {e}")),
    }
    false
}

fn run_vault_job(
    state: &Rc<RefCell<ExplorerWindow>>,
    action: &'static str,
    job: impl FnOnce() -> anyhow::Result<(PathBuf, String)> + Send + 'static,
) {
    let w = state.borrow();
    w.feedback(&format!("{action}…"));
    w.spawn_operation("oxiplorer-vault", move || match job() {
        Ok((output, announcement)) => OpCompletion::Created {
            output,
            announcement,
        },
        Err(error) => OpCompletion::Error(format!("{action} failed. {error}")),
    });
}

fn show_item_menu(state_rc: &Rc<RefCell<ExplorerWindow>>, pt: POINT) {
    // Everything the menu can act on is captured now, because the list may change while it is open.
    let Ok((hwnd, location, items, recycled, has_selection)) = state_rc.try_borrow().map(|w| {
        (
            w.hwnd,
            w.tabs.active().location.clone(),
            w.selected_items(),
            w.selected_recycled(),
            w.list.selected_count() > 0,
        )
    }) else {
        return;
    };
    let paths: Vec<PathBuf> = items.iter().map(|(path, _)| path.clone()).collect();
    let mut custom = Vec::new();
    let mut offer = |id: u32, label: &str| {
        custom.push(CustomMenuAction {
            id,
            label: label.to_string(),
        });
    };
    if matches!(items.as_slice(), [(_, true)]) {
        offer(CUSTOM_OPEN_NEW_TAB, "Open in new tab");
    }
    if !items.is_empty() {
        offer(CUSTOM_COPY_FULL_PATH, "Copy as path");
    }
    if !items.is_empty() && matches!(location, Location::Path(_) | Location::Search { .. }) {
        offer(
            CUSTOM_COMPRESS_ARCHIVE,
            "Compress to archive (ZIP / 7z / TAR / ISO)...",
        );
        if items
            .iter()
            .any(|(path, is_dir)| !is_dir && is_archive_path(path))
        {
            offer(CUSTOM_EXTRACT_ARCHIVE, "Extract archive...");
        }
    }
    match &location {
        Location::RecycleBin if !recycled.is_empty() => offer(CUSTOM_RESTORE, "Restore"),
        Location::Remote(_) => {
            if has_selection {
                offer(CUSTOM_OPEN, "Open");
            }
            offer(CUSTOM_UPLOAD, "Upload file here...");
        }
        _ => {}
    }
    if !matches!(location, Location::Path(_)) {
        offer(CUSTOM_REFRESH, "Refresh");
    }

    let target = match &location {
        _ if !paths.is_empty() => ContextMenuTarget::Items(&paths),
        Location::Path(dir) => ContextMenuTarget::Background(dir),
        _ => ContextMenuTarget::Custom,
    };
    // Modal menu runs with NO `RefCell` borrow held.
    let Ok(result) = show_classic_context_menu(hwnd, target, pt, &custom) else {
        return;
    };
    if let Ok(mut w) = state_rc.try_borrow_mut() {
        match result {
            ContextMenuResult::None | ContextMenuResult::ShellInvoked => {}
            ContextMenuResult::Custom(id) => match id {
                CUSTOM_OPEN_NEW_TAB => {
                    if let Some(first) = paths.into_iter().next() {
                        w.tabs.new_tab(Location::Path(first));
                        w.load_active_tab();
                    }
                }
                CUSTOM_COPY_FULL_PATH => w.copy_paths_as_text(&paths),
                CUSTOM_COMPRESS_ARCHIVE => w.compress_paths(paths),
                CUSTOM_EXTRACT_ARCHIVE => w.extract_first_archive(paths),
                CUSTOM_RESTORE => w.restore_recycled(recycled),
                CUSTOM_REFRESH => w.refresh_folder(false),
                CUSTOM_OPEN => w.activate_focused_item(),
                CUSTOM_UPLOAD => {
                    if let Location::Remote(url) = location {
                        w.pending_action = Some(DeferredExplorerAction::RemoteUpload(url));
                    }
                }
                _ => {}
            },
            ContextMenuResult::InterceptedVerb(verb) => match verb.as_str() {
                "open" => {
                    if items.len() > 1 {
                        let files = items
                            .into_iter()
                            .filter(|(_, is_dir)| !is_dir)
                            .map(|(path, _)| path)
                            .collect();
                        w.pending_action = Some(DeferredExplorerAction::OpenFiles(files));
                    } else if let Some((path, is_dir)) = items.into_iter().next() {
                        w.open_path(path, is_dir);
                    }
                }
                "delete" => w.delete_paths(paths, false),
                "rename" => {
                    let row = paths.first().and_then(|path| {
                        let name = path.file_name()?.to_str()?;
                        (w.current_dir().as_deref() == path.parent())
                            .then(|| w.view.row_of_name(name))
                            .flatten()
                    });
                    match row {
                        Some(row) => w.request_rename(row),
                        None => w.feedback("Open the containing folder to rename this item."),
                    }
                }
                "cut" => w.copy_or_cut(&paths, DropEffect::Move),
                "copy" => w.copy_or_cut(&paths, DropEffect::Copy),
                "paste" => match items.as_slice() {
                    [] => w.paste_into(match location {
                        Location::Path(dir) => Some(dir),
                        _ => None,
                    }),
                    [(folder, true)] => w.paste_into(Some(folder.clone())),
                    _ => w.feedback("Choose a single folder to paste into."),
                },
                "properties" => {
                    let folder = match &location {
                        Location::Path(dir) => Some(dir),
                        _ => None,
                    };
                    if let Some(path) = paths.first().or(folder) {
                        let _ = show_properties_dialog(w.hwnd, path);
                    }
                }
                _ => {}
            },
        }
    }
    // Run any follow-up modal action triggered by the menu (e.g. Compress/Extract dialog).
    run_deferred_explorer_action(state_rc);
}

fn run_deferred_explorer_action(state_rc: &Rc<RefCell<ExplorerWindow>>) {
    let action = state_rc
        .try_borrow_mut()
        .ok()
        .and_then(|mut w| w.pending_action.take());
    let Some(action) = action else {
        return;
    };
    match action {
        DeferredExplorerAction::FindCommand => {
            let (hwnd, commands) = {
                let w = state_rc.borrow();
                (w.hwnd, w.available_commands())
            };
            if let Some(id) = crate::dialogs::show_command_search(hwnd, commands) {
                // SAFETY: Dispatch the same command as the native menu after the dialog closes.
                let _ = unsafe { PostMessageW(hwnd, WM_COMMAND, WPARAM(id), LPARAM(0)) };
            }
        }
        DeferredExplorerAction::Rename(row) => {
            // LVM_EDITLABELW synchronously requests both the label and permission
            // to edit through WM_NOTIFY. Release the window borrow before calling it.
            let Some((list, name, is_dir)) = state_rc.try_borrow().ok().and_then(|w| {
                let entry = w.view.visible_entry(row)?;
                Some((w.list.clone(), entry.name.to_owned(), entry.meta.is_dir()))
            }) else {
                return;
            };
            list.begin_rename(row, &name, is_dir);
        }
        DeferredExplorerAction::CommitRename(old_path, new_name) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let result = WindowsShellOpBackend::new(hwnd).rename(&old_path, &new_name);
            if let Ok(mut w) = state_rc.try_borrow_mut() {
                match result {
                    Ok(rec) => {
                        w.undo.push(rec);
                        w.tabs.active_mut().pending_select = Some(new_name);
                        w.refresh_folder(false);
                        w.pending_announcement = Some("Item renamed".to_string());
                    }
                    Err(err) => w.feedback(&format!("Rename failed. {err}")),
                }
                w.focus_list();
            }
        }
        DeferredExplorerAction::ContextMenu(pt) => show_item_menu(state_rc, pt),
        DeferredExplorerAction::ConfirmStop(flags) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            if confirm_destructive_action(
                hwnd,
                "Stop Operation",
                "Files are still being processed. Stop now? Items already finished stay as they are.",
            ) {
                for flag in flags.iter().filter_map(Weak::upgrade) {
                    flag.store(true, Ordering::Relaxed);
                }
            }
        }
        DeferredExplorerAction::OpenFiles(paths) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            for path in paths {
                let _ = shell_execute(hwnd, &path, None, None);
            }
        }
        DeferredExplorerAction::ConfirmPermanentDelete(paths) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            if confirm_destructive_action(
                hwnd,
                "Permanent Delete",
                &format!(
                    "Permanently delete {} selected item(s)? This cannot be undone.",
                    paths.len()
                ),
            ) {
                if let Ok(w) = state_rc.try_borrow() {
                    w.spawn_delete_worker(paths, true);
                }
            }
        }
        DeferredExplorerAction::CompressDialog(paths, default_dir) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let default_stem = paths[0]
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "archive".to_string());
            if let Some(choice) = show_compress_dialog(hwnd, &default_stem, &default_dir) {
                if let Ok(w) = state_rc.try_borrow() {
                    w.spawn_compress_worker(
                        paths,
                        choice.dest_path,
                        choice.format,
                        choice.level,
                        choice.password,
                    );
                }
            }
        }
        DeferredExplorerAction::ExtractDialog(archive_path) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            if let Some(choice) = show_extract_dialog(hwnd, &archive_path) {
                if let Ok(w) = state_rc.try_borrow() {
                    w.spawn_extract_worker(
                        archive_path,
                        choice.dest_dir,
                        choice.password,
                        choice.open_after,
                    );
                }
            }
        }
        DeferredExplorerAction::VaultUnlock(vault_path) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let dest = vault_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            let password = match detect_vault_mode(&vault_path) {
                Ok(VaultMode::WindowsPin) => {
                    if !check_hello(state_rc, hwnd, "Verify Windows Hello to unlock this vault") {
                        return;
                    }
                    None
                }
                Ok(VaultMode::Password) => {
                    let name = vault_path.file_name().unwrap_or_default().to_string_lossy();
                    let Some(pw) = show_password_prompt_dialog(
                        hwnd,
                        "Unlock vault - OxiPlorer",
                        &format!("Enter the vault password for {name}"),
                    ) else {
                        return;
                    };
                    Some(Zeroizing::new(pw))
                }
                Err(err) => {
                    state_rc
                        .borrow()
                        .feedback(&format!("Cannot read vault. {err}"));
                    return;
                }
            };
            run_vault_job(state_rc, "Unlocking", move || {
                let output = match password {
                    None => {
                        let wrapped = read_vault_wrapped_key(&vault_path)?;
                        let raw = Zeroizing::new(dpapi_unprotect(&wrapped)?);
                        let key: &[u8; 32] = raw.as_slice().try_into()?;
                        unlock_from_vault_with_key(&vault_path, key, &dest, false)?
                    }
                    Some(pw) => unlock_from_vault(&vault_path, &pw, &dest, false)?,
                };
                let announcement = format!("Unlocked {}. Vault kept.", output.display());
                Ok((output, announcement))
            });
        }
        DeferredExplorerAction::RemoteConnectDialog => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            if let Some(url) = show_remote_connect_dialog(hwnd) {
                if let Ok(mut w) = state_rc.try_borrow_mut() {
                    w.navigate_to(Location::Remote(url));
                }
            }
        }
        DeferredExplorerAction::RemoteDownload(url, file_name) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let Some(dir) = pick_folder_dialog(hwnd, &format!("Download {file_name} to folder"))
            else {
                return;
            };
            if let Ok(w) = state_rc.try_borrow() {
                w.spawn_remote_download(url, dir.join(local_file_name(&file_name)));
            }
        }
        DeferredExplorerAction::RemoteUpload(remote_dir) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let Some(local_file) = pick_file_dialog(hwnd, "Select file to upload to remote server")
            else {
                return;
            };
            let Some(fname) = local_file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
            else {
                return;
            };
            if let Ok(w) = state_rc.try_borrow() {
                w.spawn_remote_upload(local_file, remote_dir, fname);
            }
        }
        DeferredExplorerAction::ConfirmUpload(upload) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let confirmed = confirm_destructive_action(hwnd, "Upload File", &upload.question);
            if let Ok(w) = state_rc.try_borrow() {
                if confirmed {
                    w.spawn_operation("oxiplorer-remote-up", move || {
                        upload_file(&upload.local_file, &upload.target, &upload.name)
                    });
                } else {
                    w.feedback("Upload cancelled");
                }
            }
        }
        DeferredExplorerAction::SettingsDialog => {
            let Ok((hwnd, current)) = state_rc
                .try_borrow()
                .map(|w| (w.hwnd, w.config.borrow().clone()))
            else {
                return;
            };
            if let Some(updated) = show_settings_dialog(hwnd, &current) {
                if let Ok(mut w) = state_rc.try_borrow_mut() {
                    if !crate::preferences::save(hwnd, &updated) {
                        return;
                    }
                    w.apply_preferences(updated);
                    UiaAnnouncer::announce(w.hwnd, "OxiPlorer settings saved");
                }
            }
        }
        DeferredExplorerAction::HelpShortcuts => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let title = to_wide("OxiPlorer Keyboard Shortcuts");
            let body = to_wide(
                "Navigation & Focus:\r\n\
                 - Tab / Shift+Tab: Move across controls\r\n\
                 - F6 / Shift+F6: Cycle major panes (Tabs, Address, Search, Nav, File list, Status)\r\n\
                 - Alt+F / E / V / G / T / H: Open Menu bar (File, Edit, View, Go, Tools, Help)\r\n\
                 - Ctrl+Shift+P: Find a command\r\n\
                 - Alt+D / Ctrl+L / F4: Address bar | Ctrl+F / Ctrl+E: Search | Escape: Clear search\r\n\
                 - Alt+Left / Alt+Right / Alt+Up / Backspace: Back / Forward / Up\r\n\
                 - Ctrl+T / Ctrl+W / Ctrl+Shift+T / Ctrl+Tab: New / Close / Reopen / Switch tabs\r\n\
                 - Ctrl+D: Pin or unpin current folder in Quick Access\r\n\r\n\
                 File Actions:\r\n\
                 - Enter: Open | F2: Rename (stem) | Shift+F10 / Apps: Classic context menu\r\n\
                 - Ctrl+C / X / V / A / Z / Y: Copy, Cut, Paste, Select all, Undo, Redo\r\n\
                 - Delete / Shift+Delete: Recycle / Permanent delete | Alt+Enter: Properties\r\n\
                 - Escape while files are copied, moved or deleted: Stop the operation\r\n\
                 - Ctrl+H: Toggle hidden files | Ctrl+Shift+N: New folder\r\n\r\n\
                 Start Menu Companion (--start-menu):\r\n\
                 - Win (optional) or Alt+Shift+S: Open / close OxiPlorer Start Menu\r\n\
                 - Alt+Shift+Q: Exit Start Menu companion (keeps Windows Taskbar, Alt+Tab & Win+B native)",
            );
            // SAFETY: Shows modal shortcut reference dialog with no `RefCell` borrow held.
            unsafe {
                let _ = MessageBoxW(
                    hwnd,
                    PCWSTR(body.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
        }
        DeferredExplorerAction::HelpAbout => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            let ver = explorer_core::version();
            let repo = resolve_update_repo();
            let title = to_wide("About OxiPlorer");
            let body = to_wide(&format!(
                "OxiPlorer v{ver}\r\n\
                 Fast, screen-reader-first native Rust Windows File Explorer & Classic Start Menu.\r\n\r\n\
                 - 1,000,000+ file virtual ListView (zero UI freeze)\r\n\
                 - Win 11 + Classic Win 7 Start Menu companion (Taskbar & Alt+Tab stay native)\r\n\
                 - Built-in multi-format archives (.zip, .7z, .rar, .iso, .tar.*)\r\n\
                 - Async FTP / FTPS / SFTP / WebDAV browsing\r\n\r\n\
                 Updates repository: https://github.com/{repo}\r\n\
                 License: MIT"
            ));
            // SAFETY: Shows modal About dialog with no `RefCell` borrow held.
            unsafe {
                let _ = MessageBoxW(
                    hwnd,
                    PCWSTR(body.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
        }
        DeferredExplorerAction::LaunchInstaller(path) => {
            // Launch only from the owning STA while the window still exists, after opt-in and verification.
            let hwnd = state_rc.borrow().hwnd;
            let result = shell_execute(hwnd, &path, None, None);
            let w = state_rc.borrow();
            match result {
                Ok(()) => w.feedback("Installer verified and started."),
                Err(err) => w.feedback(&format!("Could not start the verified installer. {err}")),
            }
        }
        DeferredExplorerAction::UpdatePrompt(result) => {
            let Ok(hwnd) = state_rc.try_borrow().map(|w| w.hwnd) else {
                return;
            };
            match result {
                Ok(UpdateStatus::UpToDate { current }) => {
                    if let Ok(w) = state_rc.try_borrow() {
                        w.set_status_text(&format!("OxiPlorer v{current} is up to date"));
                    }
                    let title = to_wide("OxiPlorer Updates");
                    let body = to_wide(&format!(
                        "You are running the latest version of OxiPlorer (v{current})."
                    ));
                    // SAFETY: Shows informational dialog with no `RefCell` borrow held.
                    unsafe {
                        let _ = MessageBoxW(
                            hwnd,
                            PCWSTR(body.as_ptr()),
                            PCWSTR(title.as_ptr()),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                }
                Ok(UpdateStatus::UpdateAvailable(info)) => {
                    let current = explorer_core::version();
                    let notes_part = if info.notes.is_empty() {
                        String::new()
                    } else {
                        format!("\r\n\r\nRelease notes:\r\n{}", info.notes)
                    };
                    if info.installer_url.is_some() {
                        let prompt = format!(
                            "OxiPlorer v{} is available (you have v{current}).{notes_part}\r\n\r\n\
                             Download, verify and run the Windows installer now?",
                            info.version
                        );
                        if confirm_destructive_action(hwnd, "OxiPlorer Update Available", &prompt) {
                            if let Ok(mut w) = state_rc.try_borrow_mut() {
                                w.spawn_update_download_and_run(info);
                            }
                        }
                    } else {
                        let prompt = format!(
                            "OxiPlorer v{} is available (you have v{current}).{notes_part}\r\n\r\n\
                             Open the GitHub release page in your browser?",
                            info.version
                        );
                        if confirm_destructive_action(hwnd, "OxiPlorer Update Available", &prompt)
                            && !info.html_url.is_empty()
                        {
                            let _ = shell_execute(hwnd, Path::new(&info.html_url), None, None);
                        }
                    }
                }
                Err(err) => {
                    let msg = format!("Update check failed: {err}");
                    if let Ok(w) = state_rc.try_borrow() {
                        w.set_status_text(&msg);
                    }
                    let title = to_wide("OxiPlorer Updates");
                    let body =
                        to_wide(&format!("Could not check GitHub for updates.\r\n\r\n{err}"));
                    // SAFETY: Shows warning dialog with no `RefCell` borrow held.
                    unsafe {
                        let _ = MessageBoxW(
                            hwnd,
                            PCWSTR(body.as_ptr()),
                            PCWSTR(title.as_ptr()),
                            MB_OK | MB_ICONWARNING,
                        );
                    }
                }
            }
        }
    }
}

fn append_menu_items(menu: HMENU, items: &[(usize, &str)]) {
    for &(id, label) in items {
        if id == 0 {
            // SAFETY: Appends menu separator to owned popup menu.
            let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
        } else {
            let w = to_wide(label);
            // SAFETY: Appends menu item to owned popup menu.
            let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr())) };
        }
    }
}

fn hidden_action(show_hidden: bool) -> &'static str {
    if show_hidden {
        "Hide &hidden files\tCtrl+H"
    } else {
        "Show &hidden files\tCtrl+H"
    }
}

fn create_explorer_menu_bar(cfg: &AppConfig) -> Option<HMENU> {
    // SAFETY: Builds standard Win32 menu bar (Alt+F, Alt+E, Alt+V, Alt+G, Alt+T, Alt+H).
    let bar = unsafe { CreateMenu() }.ok()?;
    let specs: [(&str, &[(usize, &str)]); 6] = [
        (
            "&File",
            &[
                (ID_BTN_NEW_TAB, "New &Tab\tCtrl+T"),
                (ID_MENU_NEW_WINDOW, "New &Window\tCtrl+N"),
                (ID_BTN_CLOSE_TAB, "&Close Tab\tCtrl+W"),
                (ID_MENU_REOPEN_TAB, "Re&open Closed Tab\tCtrl+Shift+T"),
                (0, ""),
                (ID_CMD_NEW_FOLDER, "New &Folder\tCtrl+Shift+N"),
                (ID_CMD_NEW_FILE, "New T&ext Document"),
                (0, ""),
                (ID_MENU_OPEN_ITEM, "&Open\tEnter"),
                (ID_CMD_RENAME, "&Rename\tF2"),
                (ID_CMD_DELETE, "&Delete\tDel"),
                (ID_MENU_PERM_DELETE, "Permanently Delete\tShift+Del"),
                (ID_MENU_PROPERTIES, "&Properties\tAlt+Enter"),
                (0, ""),
                (ID_MENU_EXIT, "E&xit\tAlt+F4"),
            ],
        ),
        (
            "&Edit",
            &[
                (ID_MENU_UNDO, "&Undo\tCtrl+Z"),
                (ID_MENU_REDO, "&Redo\tCtrl+Y"),
                (0, ""),
                (ID_CMD_CUT, "Cu&t\tCtrl+X"),
                (ID_CMD_COPY, "&Copy\tCtrl+C"),
                (ID_CMD_PASTE, "&Paste\tCtrl+V"),
                (ID_MENU_COPY_PATH, "Copy as &Path\tCtrl+Shift+C"),
                (0, ""),
                (ID_MENU_SELECT_ALL, "Select &All\tCtrl+A"),
            ],
        ),
        (
            "&View",
            &[
                (ID_MENU_VIEW_DETAILS, "&Details"),
                (ID_MENU_VIEW_LIST, "&List"),
                (ID_MENU_VIEW_SMALL, "&Small Icons"),
                (ID_MENU_VIEW_LARGE, "Lar&ge Icons"),
                (0, ""),
                (ID_MENU_SORT_NAME, "Sort by &Name"),
                (ID_MENU_SORT_MODIFIED, "Sort by Date &Modified"),
                (ID_MENU_SORT_TYPE, "Sort by &Type"),
                (ID_MENU_SORT_SIZE, "Sort by Si&ze"),
                (ID_MENU_SORT_ASC, "Sort &ascending"),
                (ID_MENU_SORT_DESC, "Sort d&escending"),
                (0, ""),
                (ID_MENU_TOGGLE_HIDDEN, hidden_action(cfg.show_hidden)),
                (ID_BTN_REFRESH, "&Refresh\tF5"),
            ],
        ),
        (
            "&Go",
            &[
                (ID_BTN_BACK, "&Back\tAlt+Left"),
                (ID_BTN_FORWARD, "&Forward\tAlt+Right"),
                (ID_BTN_UP, "&Up One Level\tAlt+Up"),
                (0, ""),
                (ID_MENU_GO_THIS_PC, "This &PC"),
                (ID_MENU_GO_QUICK_ACCESS, "&Quick Access"),
                (ID_MENU_GO_RECYCLE_BIN, "&Recycle Bin"),
                (ID_MENU_GO_NETWORK, "&Network"),
                (0, ""),
                (ID_MENU_FOCUS_ADDRESS, "&Address Bar\tAlt+D"),
                (ID_MENU_FOCUS_SEARCH, "&Search\tCtrl+F"),
                (
                    ID_MENU_PIN_FOLDER,
                    "Pin current folder to Quick Access\tCtrl+D",
                ),
            ],
        ),
        (
            "&Tools",
            &[
                (ID_MENU_FIND_COMMAND, "Find a &command...\tCtrl+Shift+P"),
                (0, ""),
                (ID_CMD_ZIP, "Compress to &Archive (ZIP / 7z / TAR / ISO)..."),
                (
                    ID_CMD_UNZIP,
                    "&Extract Archive (ZIP / 7z / RAR / ISO / TAR)...",
                ),
                (0, ""),
                (
                    ID_MENU_CONNECT_REMOTE,
                    "Connect &FTP / SFTP / WebDAV Server...",
                ),
                (
                    ID_MENU_UPLOAD_REMOTE,
                    "Up&load File to Current Remote Folder...",
                ),
                (ID_MENU_MAP_DRIVE, "&Map Network Drive..."),
                (ID_CMD_RECYCLE_RESTORE, "&Restore Recycled Item"),
                (0, ""),
                (ID_MENU_SETTINGS, "OxiPlorer &Settings..."),
                (ID_MENU_START_COMPANION, StartCompanion::action_label()),
                (
                    ID_MENU_TOGGLE_START_STYLE,
                    start_style_action(cfg.start_menu_style),
                ),
            ],
        ),
        (
            "&Help",
            &[
                (ID_MENU_HELP_SHORTCUTS, "&Keyboard Shortcuts..."),
                (ID_MENU_HELP_CHECK_UPDATE, "Check for &Updates (GitHub)..."),
                (0, ""),
                (ID_MENU_HELP_ABOUT, "&About OxiPlorer..."),
            ],
        ),
    ];

    for (title, items) in specs {
        let Ok(sub) = (unsafe { CreatePopupMenu() }) else {
            continue;
        };
        append_menu_items(sub, items);
        let w = to_wide(title);
        // SAFETY: Attaches popup submenu to top-level menu bar (bar takes ownership).
        let _ = unsafe { AppendMenuW(bar, MF_POPUP, sub.0 as usize, PCWSTR(w.as_ptr())) };
    }
    Some(bar)
}

/// Intercepts Explorer window keyboard shortcuts inside the main Win32 message loop.
///
/// Returns `true` if `msg` was consumed and should not be forwarded to `TranslateMessage`.
pub fn handle_explorer_message_shortcut(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN && msg.message != WM_SYSKEYDOWN {
        return false;
    }
    let target = OPEN_EXPLORER_HWNDS.with(|list| {
        list.borrow().iter().copied().find(|&h| {
            // SAFETY: Read-only child hierarchy check for active Explorer windows.
            h == msg.hwnd || unsafe { IsChild(h, msg.hwnd) }.as_bool()
        })
    });
    let Some(win_hwnd) = target else {
        return false;
    };
    let Some(state_rc) = clone_explorer_state(win_hwnd) else {
        return false;
    };
    let consumed = state_rc
        .try_borrow_mut()
        .map(|mut win| win.handle_key_shortcut(msg.wParam.0 as u16))
        .unwrap_or(false);
    run_deferred_explorer_action(&state_rc);
    consumed
}

unsafe extern "system" fn explorer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CLOSE {
        // Windows is still showing something on behalf of this window.
        if clone_explorer_state(hwnd).is_some_and(|state| state.try_borrow().is_err()) {
            return LRESULT(0);
        }
        let running = count_running_operations(hwnd);
        // While a dialog is open the question would appear behind it.
        if running > 0
            && (!unsafe { IsWindowEnabled(hwnd) }.as_bool() || !confirm_abandoning(hwnd, running))
        {
            return LRESULT(0);
        }
        // SAFETY: Triggers normal window destruction with no `RefCell` borrow held.
        let _ = unsafe { DestroyWindow(hwnd) };
        return LRESULT(0);
    }
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<ExplorerWindow>>` from `GWLP_USERDATA` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            // SAFETY: Matches `Rc::into_raw` stored in `ExplorerWindow::create`.
            unsafe {
                drop(Rc::from_raw(raw as *const RefCell<ExplorerWindow>));
            }
        }
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_explorer_state(hwnd) {
        let mut handled = Some(LRESULT(0));
        if (WM_APP_ENUM_BATCH..=WM_APP_UPDATE_DONE).contains(&msg)
            && state_rc.try_borrow_mut().is_err()
        {
            // The result stays in its channel until the window can take it.
            unsafe { SetTimer(hwnd, RETRY_TIMER, RETRY_DELAY_MS, None) };
            return LRESULT(0);
        }
        match msg {
            WM_SIZE => {
                if let Ok(win) = state_rc.try_borrow() {
                    win.layout_children();
                }
            }
            WM_TIMER if wparam.0 == RETRY_TIMER => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    let _ = unsafe { KillTimer(hwnd, RETRY_TIMER) };
                    win.drain_everything();
                }
            }
            WM_TIMER if wparam.0 == REFRESH_TIMER => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.run_scheduled_refresh();
                }
            }
            WM_ACTIVATE if (wparam.0 & 0xffff) == 0 => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    let focused = unsafe { GetFocus() };
                    if unsafe { IsChild(hwnd, focused) }.as_bool() {
                        win.last_focused = focused;
                    }
                }
                handled = None;
            }
            WM_ACTIVATE if (wparam.0 & 0xffff) != 0 => {
                OPEN_EXPLORER_HWNDS.with(|list| {
                    let mut windows = list.borrow_mut();
                    if let Some(i) = windows.iter().position(|&h| h == hwnd) {
                        windows.remove(i);
                        windows.push(hwnd);
                    }
                });
                handled = None;
            }
            WM_SETFOCUS => {
                // Forward top-level window focus directly to the File list (or last focused child)
                // so screen readers immediately land on a real control on launch and Alt+Tab.
                if let Ok(win) = state_rc.try_borrow() {
                    let target = if !win.last_focused.0.is_null()
                        && unsafe { IsChild(hwnd, win.last_focused) }.as_bool()
                    {
                        win.last_focused
                    } else {
                        win.list.hwnd()
                    };
                    // SAFETY: Moves keyboard focus onto valid child control.
                    let _ = unsafe { SetFocus(target) };
                }
            }
            WM_ERASEBKGND => {
                handled = None;
                if let Ok(win) = state_rc.try_borrow() {
                    if win.theme.use_custom_chrome() {
                        let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                        let mut rc = RECT::default();
                        // SAFETY: Paints chrome background with theme color using temporary solid brush.
                        unsafe {
                            let _ = GetClientRect(hwnd, &mut rc);
                            let brush = CreateSolidBrush(COLORREF(win.theme.colors.chrome_bg.0));
                            let _ = FillRect(hdc, &rc, brush);
                            let _ = DeleteObject(brush);
                        }
                        handled = Some(LRESULT(1));
                    }
                }
            }
            m if crate::preferences::changed(m) => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    if let Ok(cfg) = AppConfig::try_load(&AppConfig::default_config_path()) {
                        win.apply_preferences(cfg);
                    }
                }
            }
            WM_INITMENUPOPUP => {
                // Skip the system menu. Refresh names and native checked/disabled states
                // immediately before screen readers query the popup.
                if lparam.0 >> 16 == 0 {
                    if let Ok(win) = state_rc.try_borrow() {
                        win.update_popup(HMENU(wparam.0 as *mut _), lparam.0 as u16);
                    }
                } else {
                    handled = None;
                }
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.handle_command(id, code);
                }
            }
            WM_NOTIFY => {
                handled = Some(
                    state_rc
                        .try_borrow_mut()
                        .map(|mut win| win.handle_notify(lparam))
                        .unwrap_or(LRESULT(0)),
                );
            }
            WM_APP_ENUM_BATCH => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_enum_events();
                }
            }
            WM_APP_SEARCH_BATCH => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_search_events();
                }
            }
            WM_APP_SORT_DONE => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_sort_completions();
                }
            }
            WM_APP_REMOTE_DONE => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_remote_completions();
                }
            }
            WM_APP_UPDATE_DONE => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_update_completions();
                }
            }
            WM_APP_WATCH_EVENT => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_watch_events();
                }
            }
            WM_APP_ICON_READY => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    let updates = win.icons.poll_ready_updates();
                    for row in updates {
                        win.list.redraw_rows(row, row);
                    }
                }
            }
            WM_APP_OP_DONE => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_op_completions();
                }
            }
            WM_APP_OPEN_TAB => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_pending_tabs();
                }
            }
            WM_APP_DROP_FILES => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.drain_drop_payloads();
                }
            }
            WM_SETTINGCHANGE => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.apply_theme_live();
                }
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    win.apply_dpi(new_dpi);
                }
            }
            WM_DEVICECHANGE
                if !matches!(
                    wparam.0 as u32,
                    DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE
                ) =>
            {
                handled = None;
            }
            WM_DEVICECHANGE => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    let ExplorerWindow {
                        ref mut tree,
                        ref mut icons,
                        ..
                    } = *win;
                    tree.refresh_drives(icons);
                    if win.tabs.active().location == Location::ThisPc {
                        win.refresh_folder(true);
                    }
                }
            }
            WM_DESTROY => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    revoke_drop_target(win.list.hwnd());
                    delete_font(win.font);
                    win.font = HFONT::default();
                }
                PENDING_TAB_REQUESTS.with(|map| {
                    map.borrow_mut().remove(&(hwnd.0 as isize));
                });
                OPEN_EXPLORER_HWNDS.with(|list| list.borrow_mut().retain(|&h| h != hwnd));
                let should_quit = OPEN_EXPLORER_HWNDS.with(|list| list.borrow().is_empty())
                    && QUIT_ON_LAST_CLOSE.with(|q| *q.borrow());
                if should_quit {
                    // SAFETY: Ends message loop when last standalone Explorer window closes.
                    unsafe { PostQuitMessage(0) };
                }
            }
            _ => {
                handled = None;
            }
        }
        run_deferred_explorer_action(&state_rc);
        if let Some(res) = handled {
            return res;
        }
    }
    // SAFETY: Standard Win32 default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub(crate) fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty() {
                if let Ok(val) = std::env::var(var_name) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var_name);
                    out.push('%');
                }
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('%');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Ensures `path` is normalized for display (strips `\\?\` prefix if present).
#[allow(dead_code)]
pub fn clean_display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// Helper used by `address_bar` / tests to read a window title cleanly.
#[allow(dead_code)]
pub fn window_title_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: Read-only window title query into stack buffer.
    let len =
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut buf) } as usize;
    from_wide(&buf[..len.min(buf.len())])
}
