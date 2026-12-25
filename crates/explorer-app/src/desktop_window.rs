//! Multi-monitor Desktop background window (`Progman` / `RexplorerPreview_Desktop`) with
//! WIC wallpaper rendering and auto-arranged virtual `SysListView32` desktop icons.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use crossbeam_channel::{unbounded, Receiver, Sender};
use explorer_core::{
    AppConfig, DirectoryView, DirectoryWatcher, EntryStore, FileOpBackend, ViewMode, WatchEvent,
};
use explorer_win32::clipboard::{clipboard_copy_files, DropEffect};
use explorer_win32::context_menu::{show_classic_context_menu, ContextMenuResult};
use explorer_win32::icons::IconCache;
use explorer_win32::listview::VirtualListView;
use explorer_win32::shell_hooks::{
    enumerate_taskbar_windows, primary_monitor_rect, register_shell_window,
};
use explorer_win32::shell_ops::{shell_execute, show_properties_dialog, WindowsShellOpBackend};
use explorer_win32::theme::{detect_theme, ThemeState};
use explorer_win32::uia::{set_accessible_name, UiaAnnouncer};
use explorer_win32::wallpaper::WallpaperRenderer;
use explorer_win32::window::{
    current_hinstance, init_common_controls, register_window_class, to_wide,
};
use explorer_win32::Win32Result;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::UI::Controls::{
    LVN_ENDLABELEDITW, LVN_GETDISPINFOW, LVN_KEYDOWN, LVN_ODFINDITEMW, NMHDR, NMITEMACTIVATE,
    NMLVDISPINFOW, NMLVFINDITEMW, NMLVKEYDOWN, NM_DBLCLK, NM_RCLICK,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_APPS, VK_DELETE, VK_F10, VK_F2, VK_F5, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetSystemMetrics, GetWindowLongPtrW, IsIconic, IsWindow,
    MoveWindow, PostMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HMENU,
    HWND_BOTTOM, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_NCDESTROY,
    WM_NOTIFY, WM_PAINT, WM_SETTINGCHANGE, WS_CLIPCHILDREN, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP, WS_VISIBLE,
};

const ID_DESKTOP_LIST: usize = 3001;
const WM_APP_DESKTOP_WATCH: u32 = WM_APP + 20;
const WM_APP_DESKTOP_ICON: u32 = WM_APP + 21;

thread_local! {
    static MINIMIZED_BY_SHOW_DESKTOP: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// Desktop background host owning multi-monitor wallpaper + primary-monitor virtual icon list.
pub struct DesktopWindow {
    hwnd: HWND,
    virtual_origin: (i32, i32),
    wallpaper: WallpaperRenderer,
    config: Rc<RefCell<AppConfig>>,
    list: VirtualListView,
    icons: IconCache,
    view: DirectoryView,
    entry_dirs: Vec<PathBuf>,
    _watchers: Vec<DirectoryWatcher>,
    watch_rx: Receiver<WatchEvent>,
}

impl DesktopWindow {
    /// Creates and displays the Desktop host window.
    pub fn create(
        preview: bool,
        theme: &ThemeState,
        config: Rc<RefCell<AppConfig>>,
    ) -> Win32Result<HWND> {
        init_common_controls();
        let class_name = if preview {
            "OxiPlorerPreview_Desktop"
        } else {
            "Progman"
        };
        register_window_class(class_name, Some(desktop_wnd_proc))?;

        // SAFETY: Read-only virtual screen geometry metrics.
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(800),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(600),
            )
        };

        let cls = to_wide(class_name);
        let title = to_wide("Desktop");
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0);
        let ex_style = WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0);

        // SAFETY: Valid registered class name and screen coordinates.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(cls.as_ptr()),
                PCWSTR(title.as_ptr()),
                style,
                vx,
                vy,
                vw,
                vh,
                HWND::default(),
                HMENU::default(),
                current_hinstance(),
                None,
            )
        }?;

        let _ = set_accessible_name(hwnd, "Desktop");
        if !preview {
            register_shell_window(hwnd);
        }

        let hwnd_raw = hwnd.0 as usize;
        let icon_notify: Arc<dyn Fn(u32) + Send + Sync> = Arc::new(move |row| {
            // SAFETY: Asynchronous repaint hint to desktop UI thread.
            let _ = unsafe {
                PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_APP_DESKTOP_ICON,
                    WPARAM(row as usize),
                    LPARAM(0),
                )
            };
        });
        let icons = IconCache::new(icon_notify)?;
        let list = VirtualListView::create(hwnd, ID_DESKTOP_LIST, theme, &icons)?;
        list.set_view_mode(ViewMode::LargeIcons);
        let _ = set_accessible_name(list.hwnd(), "Desktop");

        let (watch_tx, watch_rx) = unbounded();
        let watchers = start_desktop_watchers(hwnd, watch_tx);

        let show_desktop = config.borrow().show_desktop;
        let state = Rc::new(RefCell::new(Self {
            hwnd,
            virtual_origin: (vx, vy),
            wallpaper: WallpaperRenderer::load_current(),
            config,
            list,
            icons,
            view: DirectoryView::new(Arc::new(EntryStore::new())),
            entry_dirs: Vec::new(),
            _watchers: watchers,
            watch_rx,
        }));

        {
            let mut s = state.borrow_mut();
            s.layout_primary_list();
            s.reload_desktop_items();
        }

        let ptr = Rc::into_raw(state);
        // SAFETY: Stores owned `Rc<RefCell<DesktopWindow>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let _ = SetWindowPos(
                hwnd,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(
                hwnd,
                if show_desktop {
                    SW_SHOWNOACTIVATE
                } else {
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE
                },
            );
        }

        Ok(hwnd)
    }

    /// Shows or hides the entire Desktop window live (when toggling "Hide Desktop" in Settings).
    pub fn set_visible(desktop_hwnd: HWND, visible: bool) {
        if desktop_hwnd.0.is_null() {
            return;
        }
        // SAFETY: Toggles visibility of owned Desktop HWND.
        unsafe {
            let _ = ShowWindow(
                desktop_hwnd,
                if visible {
                    SW_SHOWNOACTIVATE
                } else {
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE
                },
            );
        }
    }

    /// Toggles Show Desktop (`Win+D`): minimizes open windows or restores the previously minimized set.
    pub fn toggle_show_desktop() {
        MINIMIZED_BY_SHOW_DESKTOP.with(|slot| {
            let mut saved = slot.borrow_mut();
            let live_saved: Vec<HWND> = saved
                .iter()
                .copied()
                .filter(|&h| {
                    // SAFETY: Read-only window validity and minimized-state query.
                    unsafe { IsWindow(h).as_bool() && IsIconic(h).as_bool() }
                })
                .collect();
            if !live_saved.is_empty() {
                for h in live_saved {
                    // SAFETY: Restores previously minimized top-level window.
                    let _ = unsafe { ShowWindow(h, SW_RESTORE) };
                }
                saved.clear();
                return;
            }
            saved.clear();
            for win in enumerate_taskbar_windows() {
                if !win.is_minimized {
                    // SAFETY: Minimizes visible top-level window for Show Desktop.
                    let _ = unsafe { ShowWindow(win.hwnd, SW_MINIMIZE) };
                    saved.push(win.hwnd);
                }
            }
        });
    }

    fn layout_primary_list(&self) {
        let pm = primary_monitor_rect();
        let x = pm.left - self.virtual_origin.0 + 12;
        let y = pm.top - self.virtual_origin.1 + 12;
        let w = (pm.right - pm.left - 24).max(200);
        let h = (pm.bottom - pm.top - 72).max(200);
        // SAFETY: Positions owned primary-monitor virtual ListView inside Desktop window.
        unsafe {
            let _ = MoveWindow(self.list.hwnd(), x, y, w, h, true);
        }
    }

    fn reload_desktop_items(&mut self) {
        let mut store = EntryStore::new();
        self.entry_dirs.clear();
        for dir in desktop_directories() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.filter_map(Result::ok) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case("desktop.ini") {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let attrs = {
                    use std::os::windows::fs::MetadataExt;
                    meta.file_attributes()
                };
                if store.try_push(&name, meta.len(), 0, 0, attrs).is_some() {
                    self.entry_dirs.push(dir.clone());
                }
            }
        }
        let show_hidden = self.config.borrow().show_hidden;
        self.view.replace_store_and_configure(
            Arc::new(store),
            show_hidden,
            self.view.sort_spec(),
            self.view.filter().clone(),
        );
        self.list.set_item_count(self.view.visible_len());
        // SAFETY: Repaints updated desktop icons.
        unsafe {
            let _ = InvalidateRect(self.list.hwnd(), None, false);
        }
    }

    fn focused_target(&self) -> Option<(usize, PathBuf, String, bool)> {
        let row = self.list.focused_row()?;
        let idx = self.view.entry_index_at_row(row)? as usize;
        let entry = self.view.visible_entry(row)?;
        let dir = self.entry_dirs.get(idx)?.clone();
        Some((row, dir, entry.name.to_string(), entry.meta.is_dir()))
    }

    fn delete_focused(&mut self, permanent: bool) {
        let Some((_, dir, name, _)) = self.focused_target() else {
            return;
        };
        let path = dir.join(&name);
        if permanent
            && !crate::dialogs::confirm_destructive_action(
                self.hwnd,
                "Delete Permanently",
                &format!("Permanently delete {name}? This cannot be undone."),
            )
        {
            return;
        }
        let backend = WindowsShellOpBackend::new(self.hwnd);
        let res = if permanent {
            backend.delete_permanent(&[path])
        } else {
            backend.delete_to_recycle(&[path]).map(|_| ())
        };
        match res {
            Ok(()) => {
                self.reload_desktop_items();
                UiaAnnouncer::announce(
                    self.hwnd,
                    if permanent {
                        "Item permanently deleted"
                    } else {
                        "Item moved to Recycle Bin"
                    },
                );
            }
            Err(err) => UiaAnnouncer::announce(self.hwnd, &format!("Delete failed. {err}")),
        }
    }

    fn activate_focused(&self) {
        let Some(row) = self.list.focused_row() else {
            return;
        };
        let Some(idx) = self.view.entry_index_at_row(row) else {
            return;
        };
        let Some(entry) = self.view.visible_entry(row) else {
            return;
        };
        if let Some(dir) = self.entry_dirs.get(idx as usize) {
            let full = dir.join(entry.name);
            let _ = shell_execute(self.hwnd, &full, None, None);
        }
    }
}

fn desktop_directories() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(up) = std::env::var_os("USERPROFILE") {
        let p = PathBuf::from(up).join("Desktop");
        if p.is_dir() {
            dirs.push(p);
        }
    }
    if let Some(pub_dir) = std::env::var_os("PUBLIC") {
        let p = PathBuf::from(pub_dir).join("Desktop");
        if p.is_dir() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

fn start_desktop_watchers(hwnd: HWND, tx: Sender<WatchEvent>) -> Vec<DirectoryWatcher> {
    let raw = hwnd.0 as usize;
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        // SAFETY: Posts refresh message to desktop UI thread.
        let _ = unsafe {
            PostMessageW(
                HWND(raw as *mut _),
                WM_APP_DESKTOP_WATCH,
                WPARAM(0),
                LPARAM(0),
            )
        };
    });
    desktop_directories()
        .into_iter()
        .filter_map(|d| DirectoryWatcher::start(d, 200, tx.clone(), Some(Arc::clone(&wake))).ok())
        .collect()
}

fn clone_desktop_state(hwnd: HWND) -> Option<Rc<RefCell<DesktopWindow>>> {
    // SAFETY: Reads `Rc<RefCell<DesktopWindow>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<DesktopWindow>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state while this frame runs.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn desktop_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<DesktopWindow>>` from `GWLP_USERDATA` exactly once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            // SAFETY: Matches `Rc::into_raw` stored in `DesktopWindow::create`.
            unsafe {
                drop(Rc::from_raw(raw as *const RefCell<DesktopWindow>));
            }
        }
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_desktop_state(hwnd) {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                if let Ok(desk) = state_rc.try_borrow() {
                    let mut ps = PAINTSTRUCT::default();
                    // SAFETY: Standard Win32 `BeginPaint`/`EndPaint` pair.
                    unsafe {
                        let hdc = BeginPaint(hwnd, &mut ps);
                        desk.wallpaper.paint(hdc, desk.virtual_origin);
                        let _ = EndPaint(hwnd, &ps);
                    }
                    return LRESULT(0);
                }
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                    desk.wallpaper = WallpaperRenderer::load_current();
                    desk.list.apply_theme(&detect_theme());
                    desk.layout_primary_list();
                }
                // SAFETY: Repaints desktop wallpaper after display or theme change.
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            m if crate::preferences::changed(m) => {
                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                    if let Ok(updated) = AppConfig::try_load(&AppConfig::default_config_path()) {
                        let show_hidden = updated.show_hidden;
                        let changed_hidden = desk.view.show_hidden() != show_hidden;
                        *desk.config.borrow_mut() = updated;
                        if changed_hidden {
                            desk.reload_desktop_items();
                        }
                        // SAFETY: Refresh extension visibility immediately.
                        let _ = unsafe { InvalidateRect(desk.list.hwnd(), None, false) };
                    }
                }
                return LRESULT(0);
            }
            WM_APP_DESKTOP_WATCH => {
                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                    while desk.watch_rx.try_recv().is_ok() {}
                    desk.reload_desktop_items();
                }
                return LRESULT(0);
            }
            WM_APP_DESKTOP_ICON => {
                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                    for row in desk.icons.poll_ready_updates() {
                        desk.list.redraw_rows(row, row);
                    }
                }
                return LRESULT(0);
            }
            WM_NOTIFY if lparam.0 != 0 => {
                // SAFETY: `lparam` points to `NMHDR` during `WM_NOTIFY`.
                let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
                if hdr.idFrom == ID_DESKTOP_LIST {
                    match hdr.code {
                        LVN_GETDISPINFOW => {
                            if let Ok(mut desk) = state_rc.try_borrow_mut() {
                                // SAFETY: `LVN_GETDISPINFOW` payload is `NMLVDISPINFOW`.
                                let lvdi = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                                let dir = usize::try_from(lvdi.item.iItem)
                                    .ok()
                                    .and_then(|r| desk.view.entry_index_at_row(r))
                                    .and_then(|i| desk.entry_dirs.get(i as usize))
                                    .cloned()
                                    .unwrap_or_default();
                                let show_ext = desk.config.borrow().show_extensions;
                                let DesktopWindow {
                                    ref view,
                                    ref mut icons,
                                    ..
                                } = *desk;
                                VirtualListView::handle_get_disp_info_with_options(
                                    lvdi, view, icons, &dir, show_ext,
                                );
                            }
                            return LRESULT(0);
                        }
                        LVN_ODFINDITEMW => {
                            if let Ok(desk) = state_rc.try_borrow() {
                                // SAFETY: `LVN_ODFINDITEMW` payload is `NMLVFINDITEMW`.
                                let find = unsafe { &*(lparam.0 as *const NMLVFINDITEMW) };
                                return LRESULT(VirtualListView::handle_od_find_item(
                                    find, &desk.view,
                                ));
                            }
                        }
                        LVN_ENDLABELEDITW => {
                            // SAFETY: `LVN_ENDLABELEDITW` payload is `NMLVDISPINFOW`.
                            let lvdi = unsafe { &*(lparam.0 as *const NMLVDISPINFOW) };
                            if !lvdi.item.pszText.is_null() {
                                let new_name =
                                    unsafe { lvdi.item.pszText.to_string() }.unwrap_or_default();
                                if !new_name.is_empty() {
                                    let target = state_rc.try_borrow().ok().and_then(|desk| {
                                        let row = usize::try_from(lvdi.item.iItem).ok()?;
                                        let idx = desk.view.entry_index_at_row(row)? as usize;
                                        let entry = desk.view.visible_entry(row)?;
                                        let dir = desk.entry_dirs.get(idx)?.clone();
                                        Some((desk.hwnd, dir.join(entry.name)))
                                    });
                                    if let Some((owner, old_path)) = target {
                                        if old_path
                                            .file_name()
                                            .is_some_and(|n| n == std::ffi::OsStr::new(&new_name))
                                        {
                                            return LRESULT(0);
                                        }
                                        match WindowsShellOpBackend::new(owner)
                                            .rename(&old_path, &new_name)
                                        {
                                            Ok(_) => {
                                                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                                                    desk.reload_desktop_items();
                                                }
                                                UiaAnnouncer::announce(owner, "Item renamed");
                                                return LRESULT(1);
                                            }
                                            Err(err) => UiaAnnouncer::announce(
                                                owner,
                                                &format!("Rename failed. {err}"),
                                            ),
                                        }
                                    }
                                }
                            }
                            return LRESULT(0);
                        }
                        LVN_KEYDOWN => {
                            // SAFETY: `LVN_KEYDOWN` payload is `NMLVKEYDOWN`.
                            let kd = unsafe { &*(lparam.0 as *const NMLVKEYDOWN) };
                            let vk = kd.wVKey;
                            let shift = unsafe {
                                (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0
                            };
                            if vk == VK_RETURN.0 {
                                if let Ok(desk) = state_rc.try_borrow() {
                                    desk.activate_focused();
                                }
                            } else if vk == VK_F5.0 {
                                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                                    desk.reload_desktop_items();
                                }
                                UiaAnnouncer::announce(hwnd, "Desktop refreshed");
                            } else if vk == VK_DELETE.0 {
                                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                                    desk.delete_focused(shift);
                                }
                            } else if vk == VK_F2.0 {
                                let rename_info = state_rc.try_borrow().ok().and_then(|desk| {
                                    let (row, _, name, is_dir) = desk.focused_target()?;
                                    Some((desk.list.clone(), row, name, is_dir))
                                });
                                if let Some((list, row, name, is_dir)) = rename_info {
                                    list.begin_rename(row, &name, is_dir);
                                }
                            } else if vk == VK_APPS.0 || (shift && vk == VK_F10.0) {
                                let target = state_rc.try_borrow().ok().and_then(|desk| {
                                    let (row, dir, name, is_dir) = desk.focused_target()?;
                                    let mut pt = POINT { x: 40, y: 40 };
                                    unsafe {
                                        let _ = ClientToScreen(desk.list.hwnd(), &mut pt);
                                    }
                                    Some((desk.hwnd, desk.list.clone(), row, dir, name, is_dir, pt))
                                });
                                if let Some((owner, list, row, dir, name, is_dir, pt)) = target {
                                    handle_desktop_context_menu(
                                        &state_rc, owner, &list, row, &dir, &name, is_dir, pt,
                                    );
                                }
                            }
                            return LRESULT(0);
                        }
                        NM_DBLCLK => {
                            if let Ok(desk) = state_rc.try_borrow() {
                                desk.activate_focused();
                            }
                            return LRESULT(0);
                        }
                        NM_RCLICK => {
                            // SAFETY: `NM_RCLICK` payload is `NMITEMACTIVATE`.
                            let act = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
                            let mut pt = act.ptAction;
                            let target = state_rc.try_borrow().ok().and_then(|desk| {
                                // SAFETY: Converts client point to screen coordinates.
                                let _ = unsafe { ClientToScreen(desk.list.hwnd(), &mut pt) };
                                let (row, dir, name, is_dir) = desk.focused_target()?;
                                Some((desk.hwnd, desk.list.clone(), row, dir, name, is_dir))
                            });
                            if let Some((owner, list, row, dir, name, is_dir)) = target {
                                handle_desktop_context_menu(
                                    &state_rc, owner, &list, row, &dir, &name, is_dir, pt,
                                );
                            }
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[allow(clippy::too_many_arguments)]
fn handle_desktop_context_menu(
    state_rc: &Rc<RefCell<DesktopWindow>>,
    owner: HWND,
    list: &VirtualListView,
    row: usize,
    dir: &std::path::Path,
    name: &str,
    is_dir: bool,
    pt: POINT,
) {
    let full = dir.join(name);
    let Ok(result) = show_classic_context_menu(owner, dir, &[name.to_string()], pt, &[]) else {
        return;
    };
    if let ContextMenuResult::InterceptedVerb(verb) = result {
        match verb.as_str() {
            "open" => {
                let _ = shell_execute(owner, &full, None, None);
            }
            "properties" => {
                let _ = show_properties_dialog(owner, &full);
            }
            "rename" => list.begin_rename(row, name, is_dir),
            "copy" => {
                if clipboard_copy_files(owner, &[full], DropEffect::Copy).is_ok() {
                    UiaAnnouncer::announce(owner, "Copied 1 item");
                }
            }
            "cut" => {
                if clipboard_copy_files(owner, &[full], DropEffect::Move).is_ok() {
                    UiaAnnouncer::announce(owner, "Cut 1 item");
                }
            }
            "delete" => {
                if let Ok(mut desk) = state_rc.try_borrow_mut() {
                    desk.delete_focused(false);
                }
            }
            _ => {}
        }
    }
}
