//! Win 11 + Classic tabbed File Explorer window wiring `explorer-core` (1M-row engine,
//! async streaming enumeration, live watcher, parallel search, Undo/Redo, ZIP, Recycle Bin)
//! and `explorer-win32` (virtual `SysListView32`, `SysTreeView32`, classic `IContextMenu`,
//! UIA live announcements, High Contrast / Dark / Mica theme, clipboard, and OLE Drag & Drop).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;

use crossbeam_channel::{unbounded, Receiver, Sender};
use explorer_core::{
    check_github_update, compress_archive_with_password, detect_vault_mode, download_remote_file,
    download_update_installer, enumerate_recycle_bin_dir, extract_archive_with_password,
    generate_random_key, is_archive_path, is_vault_path, list_remote_directory,
    lock_to_vault_with_wrapped_key, parse_remote_url, read_vault_wrapped_key, resolve_update_repo,
    spawn_directory_enum, spawn_recursive_search, unlock_from_vault, unlock_from_vault_with_key,
    upload_remote_file, AppConfig, ArchiveFormat, CompressionLevel, DirectoryView,
    DirectoryWatcher, EntryStore, EnumEvent, FileOpBackend, FilterQuery, GenerationCounter,
    Location, RecycleItem, ReleaseInfo, RemoteEntry, RemoteUrl, SearchEvent, SearchHit, SortColumn,
    SortDirection, SortSpec, StartMenuStyle, TabManager, TaskbarStyle, UndoRecord, UndoStack,
    UpdateStatus, VaultMode, ViewMode, WatchEvent, FILE_ATTRIBUTE_DIRECTORY,
};
use explorer_win32::clipboard::{
    clipboard_copy_files, clipboard_copy_text, clipboard_read_files, DropEffect,
};
use explorer_win32::context_menu::{
    show_classic_context_menu, ContextMenuResult, CustomMenuAction,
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
use explorer_win32::win_auth::{
    dpapi_protect, dpapi_unprotect, is_windows_pin_available, verify_windows_pin,
};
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
    LVM_GETEDITCONTROL, LVM_GETITEMRECT, LVN_BEGINLABELEDITW, LVN_COLUMNCLICK, LVN_ENDLABELEDITW,
    LVN_GETDISPINFOW, LVN_ITEMCHANGED, LVN_ODFINDITEMW, NMHDR, NMITEMACTIVATE, NMLISTVIEW,
    NMLVDISPINFOW, NMLVFINDITEMW, NMTREEVIEWW, NM_DBLCLK, NM_RCLICK, SB_SETTEXTW, TCN_SELCHANGE,
    TVN_ITEMEXPANDINGW, TVN_SELCHANGEDW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_APPS, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_F10,
    VK_F2, VK_F4, VK_F5, VK_F6, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetClientRect, GetCursorPos, GetNextDlgTabItem, GetWindowLongPtrW, IsChild, IsWindow,
    MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage, SendMessageW, SetMenu,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, CW_USEDEFAULT, EN_CHANGE, GWLP_USERDATA, HMENU,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG,
    SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_DEVICECHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_NCDESTROY, WM_NOTIFY,
    WM_SETFOCUS, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_SYSKEYDOWN, WS_CHILD, WS_CLIPCHILDREN,
    WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};

use crate::address_bar::{
    AddressBar, ID_BTN_BACK, ID_BTN_FORWARD, ID_BTN_REFRESH, ID_BTN_UP, ID_EDIT_SEARCH,
};
use crate::dialogs::{
    confirm_destructive_action, pick_file_dialog, pick_folder_dialog, show_compress_dialog,
    show_extract_dialog, show_password_prompt_dialog, show_remote_connect_dialog,
    show_vault_lock_dialog,
};
use crate::settings_dialog::show_settings_dialog;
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
const ID_MENU_MAP_DRIVE: usize = 2450;
const ID_MENU_TOGGLE_START_STYLE: usize = 2451;
const ID_MENU_TOGGLE_UNCLUTTERED: usize = 2452;
const ID_MENU_LOCK_VAULT: usize = 2453;
const ID_MENU_UNLOCK_VAULT: usize = 2454;
const ID_MENU_CONNECT_REMOTE: usize = 2455;
const ID_MENU_SETTINGS: usize = 2456;
const ID_MENU_UPLOAD_REMOTE: usize = 2457;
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
    url: RemoteUrl,
    result: Result<Vec<RemoteEntry>, String>,
}

struct SortCompletion {
    gen: u64,
    view: DirectoryView,
    is_search: bool,
}

enum DeferredExplorerAction {
    ContextMenu(POINT),
    ConfirmPermanentDelete(Vec<PathBuf>),
    CompressDialog(Vec<PathBuf>, PathBuf),
    ExtractDialog(PathBuf),
    VaultLockDialog(PathBuf),
    VaultUnlock(PathBuf),
    RemoteConnectDialog,
    RemoteDownload(RemoteUrl, String),
    RemoteUpload(RemoteUrl),
    SettingsDialog,
    HelpShortcuts,
    HelpAbout,
    UpdatePrompt(Result<UpdateStatus, String>),
}

const CUSTOM_OPEN_NEW_TAB: u32 = 1;
const CUSTOM_COPY_FULL_PATH: u32 = 2;
const CUSTOM_COMPRESS_ARCHIVE: u32 = 3;
const CUSTOM_EXTRACT_ARCHIVE: u32 = 4;
const CUSTOM_LOCK_VAULT: u32 = 5;
const CUSTOM_UNLOCK_VAULT: u32 = 6;

type PendingTabMap = HashMap<isize, Vec<(Location, Option<String>)>>;

thread_local! {
    static OPEN_EXPLORER_HWNDS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static QUIT_ON_LAST_CLOSE: RefCell<bool> = const { RefCell::new(true) };
    static PENDING_TAB_REQUESTS: RefCell<PendingTabMap> = RefCell::new(HashMap::new());
    static ON_SETTINGS_CHANGED: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Registers an optional shell callback invoked whenever OxiPlorer Settings change in Explorer.
pub fn set_on_settings_changed(cb: Option<Rc<dyn Fn()>>) {
    ON_SETTINGS_CHANGED.with(|cell| *cell.borrow_mut() = cb);
}

fn notify_settings_changed() {
    let cb = ON_SETTINGS_CHANGED.with(|cell| cell.borrow().clone());
    if let Some(f) = cb {
        f();
    }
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
    Success {
        announcement: String,
        undo: Vec<UndoRecord>,
    },
    Error(String),
}

struct DropPayload {
    paths: Vec<PathBuf>,
    is_move: bool,
}

/// Live state owned by a single `ExplorerWindow` HWND.
pub struct ExplorerWindow {
    hwnd: HWND,
    dpi: u32,
    font: HFONT,
    theme: ThemeState,
    config: Rc<RefCell<AppConfig>>,
    on_new_window: Rc<dyn Fn(Location)>,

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
    watch_tx: Sender<WatchEvent>,
    watch_rx: Receiver<WatchEvent>,
    watcher: Option<DirectoryWatcher>,
    search_tx: Sender<SearchEvent>,
    search_rx: Receiver<SearchEvent>,
    op_tx: Sender<OpCompletion>,
    op_rx: Receiver<OpCompletion>,
    drop_rx: Receiver<DropPayload>,
    sort_tx: Sender<SortCompletion>,
    sort_rx: Receiver<SortCompletion>,
    remote_tx: Sender<RemoteListCompletion>,
    remote_rx: Receiver<RemoteListCompletion>,
    update_tx: Sender<Result<UpdateStatus, String>>,
    update_rx: Receiver<Result<UpdateStatus, String>>,
    pending_action: Option<DeferredExplorerAction>,

    is_loading: bool,
    suppress_search_change: bool,
    editing_label: bool,
    pending_rename: bool,
    last_focused: HWND,
}

impl ExplorerWindow {
    /// Creates and shows a native Win 11 + Classic File Explorer window.
    pub fn create(
        initial_location: Location,
        select_item: Option<String>,
        synthetic_1m: bool,
        config: Rc<RefCell<AppConfig>>,
        on_new_window: Rc<dyn Fn(Location)>,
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
        if let Some(menu_bar) = create_explorer_menu_bar() {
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
        let (watch_tx, watch_rx) = unbounded();
        let (search_tx, search_rx) = unbounded();
        let (op_tx, op_rx) = unbounded();
        let (drop_sender, drop_rx) = unbounded();
        let (sort_tx, sort_rx) = unbounded();
        let (remote_tx, remote_rx) = unbounded();
        let (update_tx, update_rx) = unbounded();

        // Register OLE Drag-and-Drop on the virtual ListView.
        let _ = register_drop_target(
            list.hwnd(),
            Box::new(move |paths, is_move| {
                if drop_sender.send(DropPayload { paths, is_move }).is_ok() {
                    // SAFETY: Notifies owning Explorer window on UI thread.
                    let _ = unsafe {
                        PostMessageW(
                            HWND(hwnd_raw as *mut _),
                            WM_APP_DROP_FILES,
                            WPARAM(0),
                            LPARAM(0),
                        )
                    };
                }
            }),
        );

        let state = Self {
            hwnd,
            dpi,
            font,
            theme,
            config,
            on_new_window,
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
            undo: UndoStack::new(),
            recycle_items: Vec::new(),
            search_hits: Vec::new(),
            virtual_paths: Vec::new(),
            remote_entries: Vec::new(),
            gen_counter: GenerationCounter::new(),
            active_gen: 0,
            enum_tx,
            enum_rx,
            watch_tx,
            watch_rx,
            watcher: None,
            search_tx,
            search_rx,
            op_tx,
            op_rx,
            drop_rx,
            sort_tx,
            sort_rx,
            remote_tx,
            remote_rx,
            update_tx,
            update_rx,
            pending_action: None,
            is_loading: false,
            suppress_search_change: false,
            editing_label: false,
            pending_rename: false,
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
        let text = if self.is_loading {
            let loaded = count.max(self.store.len());
            format!("Loading... {loaded} items")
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
        self.watcher = None;
        self.recycle_items.clear();
        self.search_hits.clear();
        self.virtual_paths.clear();
        self.remote_entries.clear();
        self.suppress_search_change = true;
        self.address_bar.clear_search();
        self.suppress_search_change = false;
        self.view.set_filter(FilterQuery::default());
        self.view.set_sort(self.tabs.active().sort);

        let location = self.tabs.active().location.clone();
        self.update_title_and_chrome();

        match location {
            Location::Remote(remote_url) => {
                let gen = self.gen_counter.next();
                self.active_gen = gen;
                self.is_loading = true;
                self.store = EntryStore::new();
                self.view.set_store(Arc::new(EntryStore::new()));
                self.list.set_item_count(0);
                self.set_status_text(&format!("Connecting to {}...", remote_url.display_url()));
                let tx = self.remote_tx.clone();
                let wake = self.post_wake(WM_APP_REMOTE_DONE);
                let _ = thread::Builder::new()
                    .name("oxiplorer-remote-list".to_string())
                    .spawn(move || {
                        let res = list_remote_directory(&remote_url).map_err(|e| e.to_string());
                        let _ = tx.send(RemoteListCompletion {
                            gen,
                            url: remote_url,
                            result: res,
                        });
                        wake();
                    });
            }
            Location::Path(dir) => {
                let gen = self.gen_counter.next();
                self.active_gen = gen;
                self.is_loading = true;
                self.store = EntryStore::new();
                self.view.set_store(Arc::new(EntryStore::new()));
                self.list.set_item_count(0);
                self.update_status_summary();

                spawn_directory_enum(
                    dir.clone(),
                    gen,
                    self.gen_counter.clone(),
                    self.enum_tx.clone(),
                    Some(self.post_wake(WM_APP_ENUM_BATCH)),
                );

                self.watcher = DirectoryWatcher::start(
                    dir,
                    150,
                    self.watch_tx.clone(),
                    Some(self.post_wake(WM_APP_WATCH_EVENT)),
                )
                .ok();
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
                self.finish_sync_store(store, "This PC");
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
                self.finish_sync_store(store, "Quick Access");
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
                    let label = format!(
                        "{} (from {})",
                        item.original_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        item.original_path
                            .parent()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    );
                    let _ = store.try_push(&label, item.file_size, item.deleted_ft, 0, 0);
                }
                self.recycle_items = all_items;
                self.finish_sync_store(store, "Recycle Bin");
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
                self.finish_sync_store(store, "Network");
            }
            Location::Search { root, query } => {
                let gen = self.gen_counter.next();
                self.active_gen = gen;
                self.is_loading = true;
                self.store = EntryStore::new();
                self.view.set_store(Arc::new(EntryStore::new()));
                self.list.set_item_count(0);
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

    fn finish_sync_store(&mut self, store: EntryStore, label: &str) {
        self.store = store;
        self.view.set_store(Arc::new(self.store.clone()));
        let count = self.view.visible_len();
        self.list.set_item_count(count);
        if count > 0 {
            self.list.set_focus_and_select(0, true);
        }
        self.update_status_summary();
        let msg = if count == 0 {
            format!("{label}, Empty folder")
        } else {
            format!("{label}, {count} items")
        };
        UiaAnnouncer::announce(self.hwnd, &msg);
    }

    fn spawn_background_sort(&mut self, is_search: bool) {
        let store = Arc::new(std::mem::take(&mut self.store));
        let gen = self.active_gen;
        let sort_spec = self.tabs.active().sort;
        let show_hidden = self.config.borrow().show_hidden;
        let filter = self.view.filter().clone();
        let tx = self.sort_tx.clone();
        let wake = self.post_wake(WM_APP_SORT_DONE);
        let _ = thread::Builder::new()
            .name("rexplorer-sort".to_string())
            .spawn(move || {
                let mut view = DirectoryView::new(store);
                view.set_show_hidden(show_hidden);
                view.set_filter(filter);
                view.set_sort(sort_spec);
                let _ = tx.send(SortCompletion {
                    gen,
                    view,
                    is_search,
                });
                wake();
            });
    }

    fn drain_sort_completions(&mut self) {
        let mut applied: Option<bool> = None;
        while let Ok(done) = self.sort_rx.try_recv() {
            if done.gen == self.active_gen {
                self.view = done.view;
                applied = Some(done.is_search);
            }
        }
        let Some(is_search) = applied else {
            return;
        };
        self.is_loading = false;
        let count = self.view.visible_len();
        self.list.set_item_count(count);
        if !is_search {
            let target_row = self
                .tabs
                .active_mut()
                .pending_select
                .take()
                .and_then(|name| self.view.row_of_name(&name))
                .unwrap_or(0);
            if count > 0 {
                let row = target_row.min(count - 1);
                self.list.set_focus_and_select(row, true);
                if self.pending_rename {
                    self.pending_rename = false;
                    self.list.begin_inline_rename_stem(row);
                }
            } else {
                self.pending_rename = false;
            }
            let folder_name = self.tabs.active().location.display_title();
            let ann = if count == 0 {
                format!("{folder_name}, Empty folder")
            } else {
                format!("{folder_name}, {count} items")
            };
            UiaAnnouncer::announce(self.hwnd, &ann);
        } else {
            UiaAnnouncer::announce(self.hwnd, &format!("Search finished, {count} results"));
        }
        self.update_status_summary();
        // SAFETY: Repaints sorted virtual list rows cleanly.
        unsafe {
            let _ = InvalidateRect(self.list.hwnd(), None, false);
        }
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
                    let _ = store.try_push(&e.name, e.size, 0, 0, attrs);
                    self.remote_entries.push(e);
                }
                self.finish_sync_store(store, &done.url.display_title());
            }
            Err(err) => {
                let msg = format!("Remote error: {err}");
                self.set_status_text(&msg);
                UiaAnnouncer::announce(self.hwnd, &msg);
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
            if self.store.len() <= 16_384 {
                // Small folders sort in < 2 ms without thread spawn overhead or store cloning.
                self.is_loading = false;
                let store = Arc::new(std::mem::take(&mut self.store));
                self.view.set_store(store);
                let count = self.view.visible_len();
                self.list.set_item_count(count);
                let target_row = self
                    .tabs
                    .active_mut()
                    .pending_select
                    .take()
                    .and_then(|name| self.view.row_of_name(&name))
                    .unwrap_or(0);
                if count > 0 {
                    let row = target_row.min(count - 1);
                    self.list.set_focus_and_select(row, true);
                    if self.pending_rename {
                        self.pending_rename = false;
                        self.list.begin_inline_rename_stem(row);
                    }
                } else {
                    self.pending_rename = false;
                }
                let folder_name = self.tabs.active().location.display_title();
                let ann = if count == 0 {
                    format!("{folder_name}, Empty folder")
                } else {
                    format!("{folder_name}, {count} items")
                };
                UiaAnnouncer::announce(self.hwnd, &ann);
                self.update_status_summary();
                // SAFETY: Repaints updated virtual list rows cleanly.
                unsafe {
                    let _ = InvalidateRect(self.list.hwnd(), None, false);
                }
            } else {
                // Large folders sort off the UI thread with zero cloning of `EntryStore`.
                self.spawn_background_sort(false);
                self.update_status_summary();
            }
        } else if changed {
            // While streaming batches, only update the status bar count so the UI thread never stalls.
            self.update_status_summary();
        }
        if let Some(msg) = err_msg {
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
                        let _ = self.store.try_push(
                            &h.rel_path,
                            h.size,
                            h.modified_ft,
                            0,
                            h.attributes,
                        );
                        self.search_hits.push(h);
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
            if self.store.len() <= 16_384 {
                self.is_loading = false;
                let store = Arc::new(std::mem::take(&mut self.store));
                self.view.set_store(store);
                let count = self.view.visible_len();
                self.list.set_item_count(count);
                self.update_status_summary();
                UiaAnnouncer::announce(self.hwnd, &format!("Search finished, {count} results"));
                // SAFETY: Repaints updated search results.
                unsafe {
                    let _ = InvalidateRect(self.list.hwnd(), None, false);
                }
            } else {
                self.spawn_background_sort(true);
                self.update_status_summary();
            }
        } else if changed {
            self.update_status_summary();
        }
    }

    fn drain_watch_events(&mut self) {
        let mut needs_refresh = false;
        while self.watch_rx.try_recv().is_ok() {
            needs_refresh = true;
        }
        if needs_refresh
            && matches!(self.tabs.active().location, Location::Path(_))
            && !self.editing_label
        {
            let focused_name = self
                .list
                .focused_row()
                .and_then(|r| self.view.visible_entry(r))
                .map(|e| e.name.to_string());
            self.tabs.active_mut().pending_select = focused_name;
            self.load_active_tab();
        }
    }

    fn drain_op_completions(&mut self) {
        let mut any = false;
        while let Ok(done) = self.op_rx.try_recv() {
            any = true;
            match done {
                OpCompletion::Success { announcement, undo } => {
                    for rec in undo {
                        self.undo.push(rec);
                    }
                    UiaAnnouncer::announce(self.hwnd, &announcement);
                    self.set_status_text(&announcement);
                }
                OpCompletion::Error(err) => {
                    let msg = format!("Operation failed: {err}");
                    UiaAnnouncer::announce(self.hwnd, &msg);
                    self.set_status_text(&msg);
                }
            }
        }
        if any {
            self.load_active_tab();
        }
    }

    fn drain_drop_payloads(&mut self) {
        while let Ok(drop) = self.drop_rx.try_recv() {
            if let Location::Path(dest) = self.tabs.active().location.clone() {
                self.spawn_file_op(drop.paths, dest, drop.is_move);
            }
        }
    }

    fn drain_pending_tabs(&mut self) {
        let reqs = PENDING_TAB_REQUESTS
            .with(|m| m.borrow_mut().remove(&(self.hwnd.0 as isize)))
            .unwrap_or_default();
        for (loc, select) in reqs {
            self.tabs.new_tab(loc);
            self.tabs.active_mut().pending_select = select;
            self.load_active_tab();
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

    fn selected_names(&self) -> Vec<String> {
        self.list
            .selected_rows()
            .into_iter()
            .filter_map(|r| self.view.visible_entry(r).map(|e| e.name.to_string()))
            .collect()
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
                    let path = PathBuf::from(&expanded);
                    if expanded.starts_with(r"\\") && !path.exists() {
                        let _ = connect_network_share_interactive(self.hwnd, &expanded);
                    }
                    Location::Path(path)
                }
            }
        };
        self.navigate_to(target);
        // SAFETY: Returns keyboard focus to the file list after navigating.
        let _ = unsafe { SetFocus(self.list.hwnd()) };
    }

    fn on_search_text_changed(&mut self) {
        if self.suppress_search_change {
            return;
        }
        let query_text = self.address_bar.search_text();
        self.view.set_filter(FilterQuery::parse(&query_text));
        let count = self.view.visible_len();
        self.list.set_item_count(count);
        if count > 0 {
            self.list.set_focus_and_select(0, false);
        }
        self.update_status_summary();
        // SAFETY: Repaints filtered virtual list rows.
        unsafe {
            let _ = InvalidateRect(self.list.hwnd(), None, false);
        }
        UiaAnnouncer::announce(self.hwnd, &format!("{count} matching items"));
    }

    fn start_recursive_search(&mut self) {
        let query = self.address_bar.search_text().trim().to_string();
        if query.is_empty() {
            return;
        }
        let root = self.current_dir().unwrap_or_else(|| PathBuf::from(r"C:\"));
        self.navigate_to(Location::Search { root, query });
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
                let full = dir.join(entry.name);
                if entry.meta.is_dir() {
                    self.navigate_to(Location::Path(full));
                } else if is_vault_path(&full) {
                    self.pending_action = Some(DeferredExplorerAction::VaultUnlock(full));
                } else {
                    let _ = shell_execute(self.hwnd, &full, None, None);
                }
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
                        if (hit.attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                            self.navigate_to(Location::Path(hit.full_path));
                        } else {
                            let _ = shell_execute(self.hwnd, &hit.full_path, None, None);
                        }
                    }
                }
            }
            Location::RecycleBin => {
                self.restore_selected_recycled();
            }
        }
    }

    fn spawn_file_op(&self, sources: Vec<PathBuf>, dest: PathBuf, is_move: bool) {
        let owner_raw = self.hwnd.0 as isize;
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        let count = sources.len();
        let _ = thread::Builder::new()
            .name("rexplorer-fileop".to_string())
            .spawn(move || {
                let backend = WindowsShellOpBackend::new(HWND(owner_raw as *mut _));
                let res = if is_move {
                    backend.move_items(&sources, &dest)
                } else {
                    backend.copy(&sources, &dest)
                };
                let msg = match res {
                    Ok(rec) => OpCompletion::Success {
                        announcement: if is_move {
                            format!("Moved {count} item(s)")
                        } else {
                            format!("Copied {count} item(s)")
                        },
                        undo: vec![rec],
                    },
                    Err(e) => OpCompletion::Error(e.to_string()),
                };
                let _ = tx.send(msg);
                wake();
            });
    }

    fn do_copy_or_cut(&self, effect: DropEffect) {
        let paths = self.selected_full_paths();
        if paths.is_empty() {
            return;
        }
        if clipboard_copy_files(self.hwnd, &paths, effect).is_ok() {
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
    }

    fn do_paste(&self) {
        let Some(dest) = self.current_dir() else {
            return;
        };
        if let Ok(Some((paths, effect))) = clipboard_read_files(self.hwnd) {
            self.spawn_file_op(paths, dest, effect == DropEffect::Move);
        }
    }

    fn do_delete(&mut self, permanent: bool) {
        let paths = self.selected_full_paths();
        if paths.is_empty() {
            return;
        }
        if permanent {
            self.pending_action = Some(DeferredExplorerAction::ConfirmPermanentDelete(paths));
            return;
        }
        self.spawn_delete_worker(paths, false);
    }

    fn spawn_delete_worker(&self, paths: Vec<PathBuf>, permanent: bool) {
        let owner_raw = self.hwnd.0 as isize;
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        let count = paths.len();
        let _ = thread::Builder::new()
            .name("rexplorer-delete".to_string())
            .spawn(move || {
                let backend = WindowsShellOpBackend::new(HWND(owner_raw as *mut _));
                let msg = if permanent {
                    match backend.delete_permanent(&paths) {
                        Ok(()) => OpCompletion::Success {
                            announcement: format!("Permanently deleted {count} item(s)"),
                            undo: Vec::new(),
                        },
                        Err(e) => OpCompletion::Error(e.to_string()),
                    }
                } else {
                    match backend.delete_to_recycle(&paths) {
                        Ok(recs) => OpCompletion::Success {
                            announcement: format!("Moved {count} item(s) to Recycle Bin"),
                            undo: recs,
                        },
                        Err(e) => OpCompletion::Error(e.to_string()),
                    }
                };
                let _ = tx.send(msg);
                wake();
            });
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
        if let Ok(rec) = backend.create_dir(&candidate) {
            self.undo.push(rec);
            if let Some(name) = candidate
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
            {
                self.tabs.active_mut().pending_select = Some(name);
                self.pending_rename = true;
            }
            UiaAnnouncer::announce(self.hwnd, "Created new folder, enter new name");
            self.load_active_tab();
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
        if let Ok(rec) = backend.create_file(&candidate) {
            self.undo.push(rec);
            if let Some(name) = candidate
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
            {
                self.tabs.active_mut().pending_select = Some(name);
            }
            UiaAnnouncer::announce(self.hwnd, "Created new text file");
            self.load_active_tab();
        }
    }

    fn do_undo(&mut self) {
        let backend = WindowsShellOpBackend::new(self.hwnd);
        match self.undo.undo(&backend) {
            Ok(()) => {
                UiaAnnouncer::announce(self.hwnd, "Undid last file operation");
                self.load_active_tab();
            }
            Err(e) => self.set_status_text(&format!("Undo failed: {e}")),
        }
    }

    fn do_redo(&mut self) {
        let backend = WindowsShellOpBackend::new(self.hwnd);
        match self.undo.redo(&backend) {
            Ok(()) => {
                UiaAnnouncer::announce(self.hwnd, "Redid file operation");
                self.load_active_tab();
            }
            Err(e) => self.set_status_text(&format!("Redo failed: {e}")),
        }
    }

    fn do_zip_selected(&mut self) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let paths = self.selected_full_paths();
        if paths.is_empty() {
            return;
        }
        self.pending_action = Some(DeferredExplorerAction::CompressDialog(paths, dir));
    }

    fn spawn_compress_worker(
        &self,
        paths: Vec<PathBuf>,
        dest: PathBuf,
        format: ArchiveFormat,
        level: CompressionLevel,
        password: Option<String>,
    ) {
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        let _ = thread::Builder::new()
            .name("oxiplorer-compress".to_string())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let res = compress_archive_with_password(
                    &paths,
                    &dest,
                    format,
                    level,
                    password.as_deref(),
                    &cancel,
                    &mut |_, _| {},
                );
                let msg = match res {
                    Ok(n) => OpCompletion::Success {
                        announcement: format!("Compressed {n} item(s) to {}", dest.display()),
                        undo: Vec::new(),
                    },
                    Err(e) => OpCompletion::Error(e.to_string()),
                };
                let _ = tx.send(msg);
                wake();
            });
    }

    fn do_unzip_selected(&mut self) {
        let paths = self.selected_full_paths();
        let Some(archive_path) = paths.into_iter().find(|p| is_archive_path(p)) else {
            return;
        };
        self.pending_action = Some(DeferredExplorerAction::ExtractDialog(archive_path));
    }

    fn spawn_extract_worker(
        &self,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        password: Option<String>,
        open_after: bool,
    ) {
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        let hwnd_raw = self.hwnd.0 as usize;
        let _ = thread::Builder::new()
            .name("oxiplorer-extract".to_string())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let res = extract_archive_with_password(
                    &archive_path,
                    &dest_dir,
                    password.as_deref(),
                    &cancel,
                    &mut |_, _| {},
                );
                let msg = match res {
                    Ok(n) => {
                        if open_after {
                            let dest_clone = dest_dir.clone();
                            // SAFETY: Opens extracted folder in a new tab on the UI thread.
                            open_tab_in_window(
                                HWND(hwnd_raw as *mut _),
                                Location::Path(dest_clone),
                                None,
                            );
                        }
                        OpCompletion::Success {
                            announcement: format!(
                                "Extracted {n} item(s) to {}",
                                dest_dir.display()
                            ),
                            undo: Vec::new(),
                        }
                    }
                    Err(e) => OpCompletion::Error(e.to_string()),
                };
                let _ = tx.send(msg);
                wake();
            });
    }

    fn do_lock_vault_selected(&mut self) {
        let paths = self.selected_full_paths();
        let Some(target) = paths.into_iter().find(|p| !is_vault_path(p)) else {
            return;
        };
        self.pending_action = Some(DeferredExplorerAction::VaultLockDialog(target));
    }

    fn do_unlock_vault_selected(&mut self) {
        let paths = self.selected_full_paths();
        let Some(vault) = paths.into_iter().find(|p| is_vault_path(p)) else {
            return;
        };
        self.pending_action = Some(DeferredExplorerAction::VaultUnlock(vault));
    }

    fn spawn_remote_download(&self, url: RemoteUrl, dest_file: PathBuf) {
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        self.set_status_text(&format!("Downloading {}...", dest_file.display()));
        let _ = thread::Builder::new()
            .name("oxiplorer-remote-dl".to_string())
            .spawn(move || {
                let msg = match download_remote_file(&url, &dest_file) {
                    Ok(()) => OpCompletion::Success {
                        announcement: format!("Downloaded to {}", dest_file.display()),
                        undo: Vec::new(),
                    },
                    Err(e) => OpCompletion::Error(e.to_string()),
                };
                let _ = tx.send(msg);
                wake();
            });
    }

    fn restore_selected_recycled(&mut self) {
        if self.tabs.active().location != Location::RecycleBin {
            return;
        }
        let rows = self.list.selected_rows();
        let backend = WindowsShellOpBackend::new(self.hwnd);
        let mut restored = 0usize;
        for r in rows {
            if let Some(idx) = self.view.entry_index_at_row(r) {
                if let Some(item) = self.recycle_items.get(idx as usize) {
                    if backend
                        .restore_recycled(&item.recycle_data_path, &item.original_path)
                        .is_ok()
                    {
                        let _ = std::fs::remove_file(&item.recycle_meta_path);
                        restored += 1;
                    }
                }
            }
        }
        if restored > 0 {
            UiaAnnouncer::announce(
                self.hwnd,
                &format!("Restored {restored} item(s) from Recycle Bin"),
            );
            self.load_active_tab();
        }
    }

    fn do_copy_paths_as_text(&self) {
        let paths = self.selected_full_paths();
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

    fn toggle_hidden_files(&mut self) {
        let next = !self.config.borrow().show_hidden;
        self.config.borrow_mut().show_hidden = next;
        let _ = self.config.borrow().save(&AppConfig::default_config_path());
        self.view.set_show_hidden(next);
        self.list.set_item_count(self.view.visible_len());
        self.update_status_summary();
        // SAFETY: Repaints ListView with updated visibility.
        unsafe {
            let _ = InvalidateRect(self.list.hwnd(), None, false);
        }
        UiaAnnouncer::announce(
            self.hwnd,
            if next {
                "Showing hidden files"
            } else {
                "Hiding hidden files"
            },
        );
    }

    fn apply_sort(&mut self, spec: SortSpec) {
        self.tabs.active_mut().sort = spec;
        // Sync Win32 ListView focus into `DirectoryView` so focus stays anchored to the same item.
        if let Some(focused) = self.list.focused_row() {
            self.view.selection_mut().set_caret(Some(focused));
        }
        self.view.set_sort(spec);
        let count = self.view.visible_len();
        self.list.set_item_count(count);
        if let Some(new_row) = self.view.selection().caret() {
            if new_row < count {
                self.list.set_focus_and_select(new_row, true);
            }
        }
        // SAFETY: Repaints re-sorted ListView rows.
        unsafe {
            let _ = InvalidateRect(self.list.hwnd(), None, false);
        }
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
        UiaAnnouncer::announce(self.hwnd, &format!("Sorted by {col_name}, {dir_name}"));
    }

    fn cycle_pane(&self, backwards: bool) {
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
        // SAFETY: Moves keyboard focus to target accessible pane.
        let _ = unsafe { SetFocus(target) };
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

        if self.editing_label {
            return false;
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

        // Address bar focus (Alt+D / Ctrl+L / F4)
        if (alt && vk == b'D' as u16)
            || (ctrl && vk == b'L' as u16)
            || (!ctrl && !alt && vk == VK_F4.0)
        {
            self.address_bar.focus_address();
            return true;
        }

        // Search focus (Ctrl+F / Ctrl+E)
        if ctrl && !alt && (vk == b'F' as u16 || vk == b'E' as u16) {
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
            (self.on_new_window)(self.tabs.active().location.clone());
            return true;
        }
        if ctrl && shift && vk == b'N' as u16 {
            self.do_create_folder();
            return true;
        }
        if ctrl && !alt && vk == b'H' as u16 {
            self.toggle_hidden_files();
            return true;
        }
        if vk == VK_F5.0 {
            self.load_active_tab();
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
                // SAFETY: Returns focus to file list.
                let _ = unsafe { SetFocus(self.list.hwnd()) };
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
                // SAFETY: Returns focus to file list.
                let _ = unsafe { SetFocus(self.list.hwnd()) };
                return true;
            }
            return false;
        }

        if ctrl && shift && vk == b'C' as u16 {
            self.do_copy_paths_as_text();
            return true;
        }

        // File list actions
        if in_list {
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
                    self.list.begin_inline_rename_stem(row);
                }
                return true;
            }
            if vk == VK_DELETE.0 {
                self.do_delete(shift);
                return true;
            }
            if ctrl && !alt && vk == b'A' as u16 {
                self.view.selection_mut().select_all();
                self.list.sync_selection_from_set(self.view.selection());
                self.update_status_summary();
                UiaAnnouncer::announce(
                    self.hwnd,
                    &format!("Selected all {} items", self.view.visible_len()),
                );
                return true;
            }
            if ctrl && !alt && vk == b'C' as u16 {
                self.do_copy_or_cut(DropEffect::Copy);
                return true;
            }
            if ctrl && !alt && vk == b'X' as u16 {
                self.do_copy_or_cut(DropEffect::Move);
                return true;
            }
            if ctrl && !alt && vk == b'V' as u16 {
                self.do_paste();
                return true;
            }
            if ctrl && !alt && vk == b'Z' as u16 {
                self.do_undo();
                return true;
            }
            if ctrl && !alt && vk == b'Y' as u16 {
                self.do_redo();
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

    fn handle_command(&mut self, id: usize, notify_code: u16) {
        if id == ID_EDIT_SEARCH && notify_code == EN_CHANGE as u16 {
            self.on_search_text_changed();
            return;
        }
        match id {
            ID_BTN_NEW_TAB => {
                let loc = self.tabs.active().location.clone();
                self.tabs.new_tab(loc);
                self.load_active_tab();
            }
            ID_BTN_CLOSE_TAB => {
                let idx = self.tabs.active_index();
                if self.tabs.close_tab(idx) {
                    self.load_active_tab();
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
            ID_BTN_REFRESH => self.load_active_tab(),
            ID_CMD_NEW_FOLDER => self.do_create_folder(),
            ID_CMD_NEW_FILE => self.do_create_file(),
            ID_CMD_CUT => self.do_copy_or_cut(DropEffect::Move),
            ID_CMD_COPY => self.do_copy_or_cut(DropEffect::Copy),
            ID_CMD_PASTE => self.do_paste(),
            ID_CMD_RENAME => {
                if let Some(row) = self.list.focused_row() {
                    self.list.begin_inline_rename_stem(row);
                }
            }
            ID_CMD_DELETE => self.do_delete(false),
            ID_CMD_ZIP => self.do_zip_selected(),
            ID_CMD_UNZIP => self.do_unzip_selected(),
            ID_CMD_RECYCLE_RESTORE => self.restore_selected_recycled(),
            // Native menu bar commands (Alt+F, Alt+E, Alt+V, Alt+G, Alt+T, Alt+H)
            ID_MENU_NEW_WINDOW => (self.on_new_window)(self.tabs.active().location.clone()),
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
            ID_MENU_UNDO => self.do_undo(),
            ID_MENU_REDO => self.do_redo(),
            ID_MENU_COPY_PATH => self.do_copy_paths_as_text(),
            ID_MENU_SELECT_ALL => {
                self.view.selection_mut().select_all();
                self.list.sync_selection_from_set(self.view.selection());
                self.update_status_summary();
                UiaAnnouncer::announce(
                    self.hwnd,
                    &format!("Selected all {} items", self.view.visible_len()),
                );
            }
            ID_MENU_PERM_DELETE => self.do_delete(true),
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
            ID_MENU_LOCK_VAULT => self.do_lock_vault_selected(),
            ID_MENU_UNLOCK_VAULT => self.do_unlock_vault_selected(),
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
            ID_MENU_TOGGLE_START_STYLE => {
                let next = {
                    let mut cfg = self.config.borrow_mut();
                    cfg.start_menu_style = match cfg.start_menu_style {
                        StartMenuStyle::Win11 => StartMenuStyle::ClassicWin7,
                        StartMenuStyle::ClassicWin7 => StartMenuStyle::Win11,
                    };
                    let _ = cfg.save(&AppConfig::default_config_path());
                    cfg.start_menu_style
                };
                notify_settings_changed();
                UiaAnnouncer::announce(
                    self.hwnd,
                    match next {
                        StartMenuStyle::Win11 => "Start menu style set to Windows 11",
                        StartMenuStyle::ClassicWin7 => "Start menu style set to Classic Windows 7",
                    },
                );
            }
            ID_MENU_TOGGLE_UNCLUTTERED => {
                let next = {
                    let mut cfg = self.config.borrow_mut();
                    cfg.taskbar_style = match cfg.taskbar_style {
                        TaskbarStyle::Standard => TaskbarStyle::Uncluttered,
                        TaskbarStyle::Uncluttered => TaskbarStyle::Standard,
                    };
                    let _ = cfg.save(&AppConfig::default_config_path());
                    cfg.taskbar_style
                };
                notify_settings_changed();
                UiaAnnouncer::announce(
                    self.hwnd,
                    match next {
                        TaskbarStyle::Uncluttered => "Uncluttered taskbar enabled",
                        TaskbarStyle::Standard => "Standard taskbar enabled",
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

    fn spawn_update_check(&self) {
        let tx = self.update_tx.clone();
        let wake = self.post_wake(WM_APP_UPDATE_DONE);
        let repo = resolve_update_repo();
        let current = explorer_core::version().to_string();
        self.set_status_text("Checking GitHub for OxiPlorer updates...");
        UiaAnnouncer::announce(self.hwnd, "Checking GitHub for updates");
        let _ = thread::Builder::new()
            .name("oxiplorer-update-check".to_string())
            .spawn(move || {
                let res = check_github_update(&repo, &current).map_err(|e| e.to_string());
                let _ = tx.send(res);
                wake();
            });
    }

    fn drain_update_completions(&mut self) {
        let mut latest = None;
        while let Ok(res) = self.update_rx.try_recv() {
            latest = Some(res);
        }
        if let Some(res) = latest {
            self.pending_action = Some(DeferredExplorerAction::UpdatePrompt(res));
        }
    }

    fn spawn_update_download_and_run(&self, info: ReleaseInfo) {
        let tx = self.op_tx.clone();
        let wake = self.post_wake(WM_APP_OP_DONE);
        let owner_raw = self.hwnd.0 as isize;
        let dest_dir = std::env::temp_dir().join("oxiplorer-updates");
        self.set_status_text(&format!(
            "Downloading OxiPlorer v{} installer...",
            info.version
        ));
        UiaAnnouncer::announce(
            self.hwnd,
            &format!("Downloading OxiPlorer version {}", info.version),
        );
        let _ = thread::Builder::new()
            .name("oxiplorer-update-dl".to_string())
            .spawn(move || {
                let msg = match download_update_installer(&info, &dest_dir) {
                    Ok(installer) => {
                        let _ = shell_execute(HWND(owner_raw as *mut _), &installer, None, None);
                        OpCompletion::Success {
                            announcement: format!(
                                "Downloaded and launched OxiPlorer v{} installer",
                                info.version
                            ),
                            undo: Vec::new(),
                        }
                    }
                    Err(e) => OpCompletion::Error(format!("Update download failed: {e}")),
                };
                let _ = tx.send(msg);
                wake();
            });
    }

    fn apply_view_mode(&mut self, mode: ViewMode, label: &str) {
        self.view_mode = mode;
        self.list.set_view_mode(mode);
        {
            let mut cfg = self.config.borrow_mut();
            cfg.view_mode = mode;
            let _ = cfg.save(&AppConfig::default_config_path());
        }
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
                    self.editing_label = true;
                    // Confirm inline edit control exists.
                    // SAFETY: Standard ListView edit control query.
                    let _ = unsafe {
                        SendMessageW(self.list.hwnd(), LVM_GETEDITCONTROL, WPARAM(0), LPARAM(0))
                    };
                    return LRESULT(0);
                }
                LVN_ENDLABELEDITW => {
                    self.editing_label = false;
                    // SAFETY: `LVN_ENDLABELEDITW` payload is `NMLVDISPINFOW`.
                    let lvdi = unsafe { &*(lparam.0 as *const NMLVDISPINFOW) };
                    if !lvdi.item.pszText.is_null() {
                        // SAFETY: `pszText` is NUL-terminated UTF-16 new filename.
                        let new_name = unsafe { lvdi.item.pszText.to_string() }.unwrap_or_default();
                        let row = usize::try_from(lvdi.item.iItem).ok();
                        if !new_name.is_empty() {
                            if let (Some(dir), Some(r)) = (self.current_dir(), row) {
                                if let Some(entry) = self.view.visible_entry(r) {
                                    let old_path = dir.join(entry.name);
                                    let backend = WindowsShellOpBackend::new(self.hwnd);
                                    if let Ok(rec) = backend.rename(&old_path, &new_name) {
                                        self.undo.push(rec);
                                        self.tabs.active_mut().pending_select = Some(new_name);
                                        UiaAnnouncer::announce(self.hwnd, "Item renamed");
                                        self.load_active_tab();
                                        return LRESULT(1);
                                    }
                                }
                            }
                        }
                    }
                    return LRESULT(0);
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
                TVN_SELCHANGEDW => {
                    // SAFETY: `TVN_SELCHANGEDW` payload is `NMTREEVIEWW`.
                    let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
                    if let Some(kind) = self.tree.kind_of(nmtv.itemNew.hItem).cloned() {
                        let target = match kind {
                            TreeNodeKind::QuickAccess => Location::QuickAccess,
                            TreeNodeKind::ThisPc => Location::ThisPc,
                            TreeNodeKind::RecycleBin => Location::RecycleBin,
                            TreeNodeKind::Network => Location::Network,
                            TreeNodeKind::Pinned(p)
                            | TreeNodeKind::KnownFolder(p)
                            | TreeNodeKind::Drive(p)
                            | TreeNodeKind::Directory(p) => Location::Path(p),
                            TreeNodeKind::NetworkShare(unc) => Location::Path(PathBuf::from(unc)),
                        };
                        self.navigate_to(target);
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

fn run_deferred_explorer_action(state_rc: &Rc<RefCell<ExplorerWindow>>) {
    let action = state_rc
        .try_borrow_mut()
        .ok()
        .and_then(|mut w| w.pending_action.take());
    let Some(action) = action else {
        return;
    };
    match action {
        DeferredExplorerAction::ContextMenu(pt) => {
            let ctx = state_rc.try_borrow().ok().and_then(|w| {
                let dir = w.current_dir()?;
                let names = w.selected_names();
                Some((w.hwnd, dir, names))
            });
            let Some((hwnd, dir, names)) = ctx else {
                return;
            };
            let mut custom = Vec::new();
            if names.len() == 1 && dir.join(&names[0]).is_dir() {
                custom.push(CustomMenuAction {
                    id: CUSTOM_OPEN_NEW_TAB,
                    label: "Open in new tab".to_string(),
                });
            }
            if !names.is_empty() {
                custom.push(CustomMenuAction {
                    id: CUSTOM_COPY_FULL_PATH,
                    label: "Copy as path".to_string(),
                });
                custom.push(CustomMenuAction {
                    id: CUSTOM_COMPRESS_ARCHIVE,
                    label: "Compress to archive (ZIP / 7z / TAR / ISO)...".to_string(),
                });
                if names.iter().any(|n| is_archive_path(&dir.join(n))) {
                    custom.push(CustomMenuAction {
                        id: CUSTOM_EXTRACT_ARCHIVE,
                        label: "Extract archive...".to_string(),
                    });
                }
                if names.len() == 1 {
                    let single = dir.join(&names[0]);
                    if is_vault_path(&single) {
                        custom.push(CustomMenuAction {
                            id: CUSTOM_UNLOCK_VAULT,
                            label: "Unlock Vault (Windows Hello)...".to_string(),
                        });
                    } else {
                        custom.push(CustomMenuAction {
                            id: CUSTOM_LOCK_VAULT,
                            label: "Protect with Windows Hello...".to_string(),
                        });
                    }
                }
            }
            // Modal menu runs with NO `RefCell` borrow held.
            if let Ok(result) = show_classic_context_menu(hwnd, &dir, &names, pt, &custom) {
                if let Ok(mut w) = state_rc.try_borrow_mut() {
                    match result {
                        ContextMenuResult::None | ContextMenuResult::ShellInvoked => {}
                        ContextMenuResult::Custom(CUSTOM_OPEN_NEW_TAB) => {
                            if let Some(first) = names.first() {
                                w.tabs.new_tab(Location::Path(dir.join(first)));
                                w.load_active_tab();
                            }
                        }
                        ContextMenuResult::Custom(CUSTOM_COPY_FULL_PATH) => {
                            w.do_copy_paths_as_text();
                        }
                        ContextMenuResult::Custom(CUSTOM_COMPRESS_ARCHIVE) => {
                            w.do_zip_selected();
                        }
                        ContextMenuResult::Custom(CUSTOM_EXTRACT_ARCHIVE) => {
                            w.do_unzip_selected();
                        }
                        ContextMenuResult::Custom(CUSTOM_LOCK_VAULT) => {
                            w.do_lock_vault_selected();
                        }
                        ContextMenuResult::Custom(CUSTOM_UNLOCK_VAULT) => {
                            w.do_unlock_vault_selected();
                        }
                        ContextMenuResult::Custom(_) => {}
                        ContextMenuResult::InterceptedVerb(verb) => match verb.as_str() {
                            "open" => w.activate_focused_item(),
                            "delete" => w.do_delete(false),
                            "rename" => {
                                if let Some(row) = w.list.focused_row() {
                                    w.list.begin_inline_rename_stem(row);
                                }
                            }
                            "cut" => w.do_copy_or_cut(DropEffect::Move),
                            "copy" => w.do_copy_or_cut(DropEffect::Copy),
                            "paste" => w.do_paste(),
                            "properties" => {
                                if let Some(first) = w.selected_full_paths().first() {
                                    let _ = show_properties_dialog(w.hwnd, first);
                                }
                            }
                            _ => {}
                        },
                    }
                }
                // Run any follow-up modal action triggered by the context menu (e.g. Compress/Extract dialog).
                run_deferred_explorer_action(state_rc);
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
        DeferredExplorerAction::VaultLockDialog(target) => {
            let Ok((hwnd, tx, wake)) = state_rc
                .try_borrow()
                .map(|w| (w.hwnd, w.op_tx.clone(), w.post_wake(WM_APP_OP_DONE)))
            else {
                return;
            };
            if !is_windows_pin_available() {
                let title = to_wide("Windows Hello Not Available - OxiPlorer");
                let body = to_wide(
                    "Windows Hello (PIN, fingerprint, or face) is not configured or is unavailable in this session.\r\n\r\n\
                     Refusing to lock this item so you cannot be locked out of your files.\r\n\
                     Configure a Windows Hello PIN in Windows Settings -> Accounts -> Sign-in options, \
                     or use Compress to Archive (.zip) with a password instead.",
                );
                // SAFETY: Shows warning dialog with no `RefCell` borrow held.
                unsafe {
                    let _ = MessageBoxW(
                        hwnd,
                        PCWSTR(body.as_ptr()),
                        PCWSTR(title.as_ptr()),
                        MB_OK | MB_ICONWARNING,
                    );
                }
                UiaAnnouncer::announce(hwnd, "Windows Hello is unavailable; item was not locked");
                return;
            }
            let item_name = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| target.display().to_string());
            let Some(choice) = show_vault_lock_dialog(hwnd, &item_name) else {
                return;
            };
            let _ = thread::Builder::new()
                .name("oxiplorer-vault-lock".to_string())
                .spawn(move || {
                    let res = generate_random_key()
                        .map_err(|e| e.to_string())
                        .and_then(|key| {
                            let wrapped = dpapi_protect(&key, "OxiPlorer Windows Hello Vault")
                                .map_err(|e| e.to_string())?;
                            lock_to_vault_with_wrapped_key(
                                &target,
                                &key,
                                &wrapped,
                                choice.remove_original,
                            )
                            .map_err(|e| e.to_string())
                        });
                    let msg = match res {
                        Ok(vp) => OpCompletion::Success {
                            announcement: format!("Protected with Windows Hello: {}", vp.display()),
                            undo: Vec::new(),
                        },
                        Err(e) => OpCompletion::Error(e),
                    };
                    let _ = tx.send(msg);
                    wake();
                });
        }
        DeferredExplorerAction::VaultUnlock(vault_path) => {
            let Ok((hwnd, tx, wake)) = state_rc
                .try_borrow()
                .map(|w| (w.hwnd, w.op_tx.clone(), w.post_wake(WM_APP_OP_DONE)))
            else {
                return;
            };
            let dest_dir = vault_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let mode = match detect_vault_mode(&vault_path) {
                Ok(m) => m,
                Err(e) => {
                    if let Ok(w) = state_rc.try_borrow() {
                        w.set_status_text(&format!("Invalid vault: {e}"));
                    }
                    return;
                }
            };
            match mode {
                VaultMode::WindowsPin => {
                    match verify_windows_pin(
                        hwnd,
                        "Verify your Windows Hello PIN or password to unlock this OxiPlorer vault",
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            if let Ok(w) = state_rc.try_borrow() {
                                w.set_status_text("Windows Hello verification cancelled");
                            }
                            UiaAnnouncer::announce(hwnd, "Windows Hello verification cancelled");
                            return;
                        }
                        Err(e) => {
                            let err_msg = format!("Windows Hello unavailable: {e}");
                            if let Ok(w) = state_rc.try_borrow() {
                                w.set_status_text(&err_msg);
                            }
                            UiaAnnouncer::announce(hwnd, &err_msg);
                            return;
                        }
                    }
                    let _ = thread::Builder::new()
                        .name("oxiplorer-vault-unlock".to_string())
                        .spawn(move || {
                            let res = read_vault_wrapped_key(&vault_path)
                                .map_err(|e| e.to_string())
                                .and_then(|wrapped| {
                                    let raw =
                                        dpapi_unprotect(&wrapped).map_err(|e| e.to_string())?;
                                    let key: [u8; 32] = raw
                                        .try_into()
                                        .map_err(|_| "corrupted vault key length".to_string())?;
                                    unlock_from_vault_with_key(&vault_path, &key, &dest_dir, false)
                                        .map_err(|e| e.to_string())
                                });
                            let msg = match res {
                                Ok(restored) => OpCompletion::Success {
                                    announcement: format!("Unlocked {}", restored.display()),
                                    undo: Vec::new(),
                                },
                                Err(e) => OpCompletion::Error(e),
                            };
                            let _ = tx.send(msg);
                            wake();
                        });
                }
                VaultMode::Password => {
                    let fname = vault_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let Some(pw) = show_password_prompt_dialog(
                        hwnd,
                        "Unlock Vault - OxiPlorer",
                        &format!("Enter password to unlock {fname}:"),
                    ) else {
                        return;
                    };
                    let _ = thread::Builder::new()
                        .name("oxiplorer-vault-unlock".to_string())
                        .spawn(move || {
                            let msg = match unlock_from_vault(&vault_path, &pw, &dest_dir, false) {
                                Ok(restored) => OpCompletion::Success {
                                    announcement: format!("Unlocked {}", restored.display()),
                                    undo: Vec::new(),
                                },
                                Err(e) => OpCompletion::Error(e.to_string()),
                            };
                            let _ = tx.send(msg);
                            wake();
                        });
                }
            }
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
                w.spawn_remote_download(url, dir.join(file_name));
            }
        }
        DeferredExplorerAction::RemoteUpload(remote_dir) => {
            let Ok((hwnd, tx, wake)) = state_rc
                .try_borrow()
                .map(|w| (w.hwnd, w.op_tx.clone(), w.post_wake(WM_APP_OP_DONE)))
            else {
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
            let dest_url = remote_dir.join_child(&fname);
            let _ = thread::Builder::new()
                .name("oxiplorer-remote-up".to_string())
                .spawn(move || {
                    let msg = match upload_remote_file(&local_file, &dest_url) {
                        Ok(()) => OpCompletion::Success {
                            announcement: format!("Uploaded {fname}"),
                            undo: Vec::new(),
                        },
                        Err(e) => OpCompletion::Error(format!("Upload failed: {e}")),
                    };
                    let _ = tx.send(msg);
                    wake();
                });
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
                    let show_hidden = updated.show_hidden;
                    {
                        let mut cfg = w.config.borrow_mut();
                        *cfg = updated;
                        let _ = cfg.save(&AppConfig::default_config_path());
                    }
                    w.view.set_show_hidden(show_hidden);
                    w.list.set_item_count(w.view.visible_len());
                    w.update_status_summary();
                    // SAFETY: Forces ListView repaint so `show_extensions` change is visible immediately.
                    unsafe {
                        let _ = InvalidateRect(w.list.hwnd(), None, false);
                    }
                    notify_settings_changed();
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
                 - Alt+D / Ctrl+L / F4: Address bar | Ctrl+F / Ctrl+E: Search\r\n\
                 - Alt+Left / Alt+Right / Alt+Up / Backspace: Back / Forward / Up\r\n\
                 - Ctrl+T / Ctrl+W / Ctrl+Tab: New / Close / Switch tabs\r\n\r\n\
                 File Actions:\r\n\
                 - Enter: Open | F2: Rename (stem) | Shift+F10 / Apps: Classic context menu\r\n\
                 - Ctrl+C / X / V / A / Z / Y: Copy, Cut, Paste, Select all, Undo, Redo\r\n\
                 - Delete / Shift+Delete: Recycle / Permanent delete | Alt+Enter: Properties\r\n\
                 - Ctrl+H: Toggle hidden files | Ctrl+Shift+N: New folder\r\n\r\n\
                 Shell Preview (--shell --preview):\r\n\
                 - Press Tab/Arrow keys on the Preview Taskbar, or Alt+Shift+S for Start menu",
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
                 Fast, screen-reader-first native Rust Windows File Explorer & Shell.\r\n\r\n\
                 - 1,000,000+ file virtual ListView (zero UI freeze)\r\n\
                 - Win 11 + Classic Win 7 Start Menu & customizable Taskbar\r\n\
                 - Built-in multi-format archives (.zip, .7z, .rar, .iso, .tar.*)\r\n\
                 - Windows Hello AES-256-GCM file/folder vaults\r\n\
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
                             Download and run the Windows installer now?",
                            info.version
                        );
                        if confirm_destructive_action(hwnd, "OxiPlorer Update Available", &prompt) {
                            if let Ok(w) = state_rc.try_borrow() {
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

fn create_explorer_menu_bar() -> Option<HMENU> {
    // SAFETY: Builds standard Win32 menu bar (Alt+F, Alt+E, Alt+V, Alt+G, Alt+T, Alt+H).
    let bar = unsafe { CreateMenu() }.ok()?;
    let specs: [(&str, &[(usize, &str)]); 6] = [
        (
            "&File",
            &[
                (ID_BTN_NEW_TAB, "New &Tab\tCtrl+T"),
                (ID_MENU_NEW_WINDOW, "New &Window\tCtrl+N"),
                (ID_BTN_CLOSE_TAB, "&Close Tab\tCtrl+W"),
                (0, ""),
                (ID_CMD_NEW_FOLDER, "New &Folder\tCtrl+Shift+N"),
                (ID_CMD_NEW_FILE, "New Text &Document"),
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
                (ID_MENU_VIEW_LARGE, "L&arge Icons"),
                (0, ""),
                (ID_MENU_SORT_NAME, "Sort by &Name"),
                (ID_MENU_SORT_MODIFIED, "Sort by Date &Modified"),
                (ID_MENU_SORT_TYPE, "Sort by &Type"),
                (ID_MENU_SORT_SIZE, "Sort by Si&ze"),
                (ID_MENU_SORT_ASC, "Order: &Ascending"),
                (ID_MENU_SORT_DESC, "Order: D&escending"),
                (0, ""),
                (ID_MENU_TOGGLE_HIDDEN, "Toggle &Hidden Files\tCtrl+H"),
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
            ],
        ),
        (
            "&Tools",
            &[
                (ID_CMD_ZIP, "Compress to &Archive (ZIP / 7z / TAR / ISO)..."),
                (
                    ID_CMD_UNZIP,
                    "&Extract Archive (ZIP / 7z / RAR / ISO / TAR)...",
                ),
                (0, ""),
                (
                    ID_MENU_LOCK_VAULT,
                    "&Protect File / Folder (Windows Hello)...",
                ),
                (ID_MENU_UNLOCK_VAULT, "&Unlock Vault (Windows Hello)..."),
                (0, ""),
                (
                    ID_MENU_CONNECT_REMOTE,
                    "Connect &FTP / SFTP / WebDAV Server...",
                ),
                (
                    ID_MENU_UPLOAD_REMOTE,
                    "&Upload File to Current Remote Folder...",
                ),
                (ID_MENU_MAP_DRIVE, "&Map Network Drive..."),
                (ID_CMD_RECYCLE_RESTORE, "&Restore Recycled Item"),
                (0, ""),
                (
                    ID_MENU_SETTINGS,
                    "OxiPlorer &Settings (Taskbar / Desktop / Preferences)...",
                ),
                (
                    ID_MENU_TOGGLE_START_STYLE,
                    "Toggle Start Menu Style (&Win 11 / Classic Win 7)",
                ),
                (ID_MENU_TOGGLE_UNCLUTTERED, "Toggle &Uncluttered Taskbar"),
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
        match msg {
            WM_SIZE => {
                if let Ok(win) = state_rc.try_borrow() {
                    win.layout_children();
                }
            }
            WM_SETFOCUS => {
                // Forward top-level window focus directly to the File list (or last focused child)
                // so screen readers immediately land on a real control on launch and Alt+Tab.
                if let Ok(win) = state_rc.try_borrow() {
                    let target = if !win.last_focused.0.is_null()
                        && unsafe { IsWindow(win.last_focused) }.as_bool()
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
            WM_DEVICECHANGE => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    let ExplorerWindow {
                        ref mut tree,
                        ref mut icons,
                        ..
                    } = *win;
                    tree.refresh_drives(icons);
                    if win.tabs.active().location == Location::ThisPc {
                        win.load_active_tab();
                    }
                }
            }
            WM_DESTROY => {
                if let Ok(mut win) = state_rc.try_borrow_mut() {
                    revoke_drop_target(win.list.hwnd());
                    delete_font(win.font);
                    win.font = HFONT::default();
                }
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

fn expand_env_vars(input: &str) -> String {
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
