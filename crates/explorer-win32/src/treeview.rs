//! Native `SysTreeView32` navigation pane (Quick Access, This PC, Drives, Recycle Bin, Network).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    HTREEITEM, TVGN_CARET, TVGN_CHILD, TVIF_CHILDREN, TVIF_IMAGE, TVIF_SELECTEDIMAGE, TVIF_TEXT,
    TVINSERTSTRUCTW, TVI_LAST, TVI_ROOT, TVM_DELETEITEM, TVM_GETNEXTITEM, TVM_INSERTITEMW,
    TVM_SETBKCOLOR, TVM_SETIMAGELIST, TVM_SETTEXTCOLOR, TVSIL_NORMAL, TVS_HASBUTTONS, TVS_HASLINES,
    TVS_LINESATROOT, TVS_SHOWSELALWAYS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SendMessageW, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_TABSTOP,
    WS_VISIBLE,
};

use crate::icons::IconCache;
use crate::shell_ops::{enumerate_drives, enumerate_mapped_network_drives};
use crate::theme::{apply_control_theme, ThemeState};
use crate::uia::set_accessible_name;
use crate::window::{current_hinstance, to_wide};
use crate::Win32Result;

/// Semantic target attached to each node in the navigation tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeNodeKind {
    /// Quick Access root header.
    QuickAccess,
    /// User-pinned Quick Access folder.
    Pinned(PathBuf),
    /// Standard Windows known folder (Desktop, Documents, Downloads, etc.).
    KnownFolder(PathBuf),
    /// This PC root header.
    ThisPc,
    /// Mounted drive root (e.g. `C:\`).
    Drive(PathBuf),
    /// Windows Recycle Bin virtual view.
    RecycleBin,
    /// Network root header.
    Network,
    /// Saved or mapped UNC network share (e.g. `\\server\share`).
    NetworkShare(String),
    /// Lazily expanded filesystem subdirectory.
    Directory(PathBuf),
}

/// Native Win32 `SysTreeView32` navigation pane.
pub struct NavTreeView {
    hwnd: HWND,
    nodes: HashMap<isize, TreeNodeKind>,
    expanded: HashMap<isize, bool>,
    this_pc_item: Option<HTREEITEM>,
}

impl NavTreeView {
    /// Creates a `SysTreeView32` child control with accessible name `"Navigation pane"`.
    pub fn create(
        parent: HWND,
        id: usize,
        theme: &ThemeState,
        icons: &IconCache,
    ) -> Win32Result<Self> {
        let class = to_wide("SysTreeView32");
        let title = to_wide("Navigation pane");
        let style = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_TABSTOP.0
                | TVS_HASLINES
                | TVS_HASBUTTONS
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS,
        );

        // SAFETY: Valid NUL-terminated UTF-16 strings and parent HWND.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                style,
                0,
                0,
                220,
                400,
                parent,
                HMENU(id as *mut _),
                current_hinstance(),
                None,
            )
        }?;

        // SAFETY: Attaches shared system image list to TreeView.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                TVM_SETIMAGELIST,
                WPARAM(TVSIL_NORMAL as usize),
                LPARAM(icons.small_image_list().0),
            );
        }

        let tv = Self {
            hwnd,
            nodes: HashMap::new(),
            expanded: HashMap::new(),
            this_pc_item: None,
        };
        tv.apply_theme(theme);
        let _ = set_accessible_name(hwnd, "Navigation pane");
        Ok(tv)
    }

    /// Returns the underlying `SysTreeView32` handle.
    #[must_use]
    pub const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Applies Win 11 light/dark colors while strictly preserving Windows High Contrast.
    pub fn apply_theme(&self, theme: &ThemeState) {
        apply_control_theme(self.hwnd, theme);
        // SAFETY: `self.hwnd` is a valid TreeView handle; `-1` restores system High Contrast colors.
        unsafe {
            if !theme.use_custom_chrome() {
                let _ = SendMessageW(self.hwnd, TVM_SETBKCOLOR, WPARAM(0), LPARAM(-1));
                let _ = SendMessageW(self.hwnd, TVM_SETTEXTCOLOR, WPARAM(0), LPARAM(-1));
                return;
            }
            let _ = SendMessageW(
                self.hwnd,
                TVM_SETBKCOLOR,
                WPARAM(0),
                LPARAM(theme.colors.chrome_bg.0 as isize),
            );
            let _ = SendMessageW(
                self.hwnd,
                TVM_SETTEXTCOLOR,
                WPARAM(0),
                LPARAM(theme.colors.chrome_fg.0 as isize),
            );
        }
    }

    /// Populates root sections (Quick Access, This PC + Drives, Recycle Bin, Network).
    pub fn populate_root(
        &mut self,
        pinned: &[PathBuf],
        saved_network: &[String],
        icons: &mut IconCache,
    ) {
        // SAFETY: `TVI_ROOT` clears all items in the TreeView.
        unsafe {
            let _ = SendMessageW(self.hwnd, TVM_DELETEITEM, WPARAM(0), LPARAM(TVI_ROOT.0));
        }
        self.nodes.clear();
        self.expanded.clear();

        let folder_icon = icons.icon_index("", true, None, 0);

        let qa_root = self.insert_item(
            TVI_ROOT,
            "Quick Access",
            folder_icon,
            true,
            TreeNodeKind::QuickAccess,
        );
        for path in pinned {
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            self.insert_item(
                qa_root,
                &label,
                folder_icon,
                has_any_subdir(path),
                TreeNodeKind::Pinned(path.clone()),
            );
        }

        if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            for name in [
                "Desktop",
                "Documents",
                "Downloads",
                "Pictures",
                "Music",
                "Videos",
            ] {
                let p = home.join(name);
                if !pinned.contains(&p) && p.exists() {
                    self.insert_item(
                        qa_root,
                        name,
                        folder_icon,
                        true,
                        TreeNodeKind::KnownFolder(p),
                    );
                }
            }
        }

        let this_pc =
            self.insert_item(TVI_ROOT, "This PC", folder_icon, true, TreeNodeKind::ThisPc);
        self.this_pc_item = Some(this_pc);
        self.populate_drives_under(this_pc, folder_icon);

        self.insert_item(
            TVI_ROOT,
            "Recycle Bin",
            folder_icon,
            false,
            TreeNodeKind::RecycleBin,
        );

        let net_root = self.insert_item(
            TVI_ROOT,
            "Network",
            folder_icon,
            true,
            TreeNodeKind::Network,
        );
        for (local, remote) in enumerate_mapped_network_drives() {
            let label = format!("{local} ({remote})");
            self.insert_item(
                net_root,
                &label,
                folder_icon,
                false,
                TreeNodeKind::NetworkShare(remote),
            );
        }
        for unc in saved_network {
            self.insert_item(
                net_root,
                unc,
                folder_icon,
                false,
                TreeNodeKind::NetworkShare(unc.clone()),
            );
        }
    }

    /// Re-enumerates drives under "This PC" (e.g. on `WM_DEVICECHANGE`).
    pub fn refresh_drives(&mut self, icons: &mut IconCache) {
        let Some(this_pc) = self.this_pc_item else {
            return;
        };
        let folder_icon = icons.icon_index("", true, None, 0);
        loop {
            // SAFETY: Queries first child of `this_pc`.
            let child = unsafe {
                SendMessageW(
                    self.hwnd,
                    TVM_GETNEXTITEM,
                    WPARAM(TVGN_CHILD as usize),
                    LPARAM(this_pc.0),
                )
            }
            .0;
            if child == 0 {
                break;
            }
            self.nodes.remove(&child);
            self.expanded.remove(&child);
            // SAFETY: Deletes child item under `this_pc`.
            unsafe {
                let _ = SendMessageW(self.hwnd, TVM_DELETEITEM, WPARAM(0), LPARAM(child));
            }
        }
        self.populate_drives_under(this_pc, folder_icon);
    }

    /// Lazily expands a directory or drive node on `TVN_ITEMEXPANDINGW`.
    pub fn expand_node(&mut self, item: HTREEITEM, icons: &mut IconCache) {
        if self.expanded.get(&item.0).copied().unwrap_or(false) {
            return;
        }
        let path = match self.nodes.get(&item.0) {
            Some(
                TreeNodeKind::Drive(p)
                | TreeNodeKind::KnownFolder(p)
                | TreeNodeKind::Directory(p)
                | TreeNodeKind::Pinned(p),
            ) => p.clone(),
            _ => return,
        };

        self.expanded.insert(item.0, true);
        let folder_icon = icons.icon_index("", true, None, 0);

        let Ok(entries) = fs::read_dir(&path) else {
            return;
        };
        let mut subdirs: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .take(512)
            .collect();
        subdirs.sort_by(|a, b| explorer_core::natural_cmp(&a.0, &b.0));

        for (name, subpath) in subdirs {
            let has_child = has_any_subdir(&subpath);
            self.insert_item(
                item,
                &name,
                folder_icon,
                has_child,
                TreeNodeKind::Directory(subpath),
            );
        }
    }

    /// Returns the [`TreeNodeKind`] of the currently selected TreeView node.
    #[must_use]
    pub fn selected_kind(&self) -> Option<&TreeNodeKind> {
        // SAFETY: Queries current caret/selected item in TreeView.
        let raw = unsafe {
            SendMessageW(
                self.hwnd,
                TVM_GETNEXTITEM,
                WPARAM(TVGN_CARET as usize),
                LPARAM(0),
            )
        }
        .0;
        self.nodes.get(&raw)
    }

    /// Looks up the [`TreeNodeKind`] for a specific `HTREEITEM`.
    #[must_use]
    pub fn kind_of(&self, item: HTREEITEM) -> Option<&TreeNodeKind> {
        self.nodes.get(&item.0)
    }

    fn populate_drives_under(&mut self, parent: HTREEITEM, folder_icon: i32) {
        for drive in enumerate_drives() {
            let label = if drive.label.is_empty() {
                format!(
                    "Local Disk ({})",
                    drive.root.to_string_lossy().trim_end_matches('\\')
                )
            } else {
                format!(
                    "{} ({})",
                    drive.label,
                    drive.root.to_string_lossy().trim_end_matches('\\')
                )
            };
            self.insert_item(
                parent,
                &label,
                folder_icon,
                true,
                TreeNodeKind::Drive(drive.root),
            );
        }
    }

    fn insert_item(
        &mut self,
        parent: HTREEITEM,
        text: &str,
        icon: i32,
        has_children: bool,
        kind: TreeNodeKind,
    ) -> HTREEITEM {
        let mut wide = to_wide(text);
        let mut tvis = TVINSERTSTRUCTW {
            hParent: parent,
            hInsertAfter: TVI_LAST,
            ..TVINSERTSTRUCTW::default()
        };
        tvis.Anonymous.item.mask = TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_CHILDREN;
        tvis.Anonymous.item.pszText = PWSTR(wide.as_mut_ptr());
        tvis.Anonymous.item.iImage = icon;
        tvis.Anonymous.item.iSelectedImage = icon;
        tvis.Anonymous.item.cChildren =
            windows::Win32::UI::Controls::TVITEMEXW_CHILDREN(i32::from(has_children));

        // SAFETY: `tvis` and `wide` stay alive during synchronous `TVM_INSERTITEMW`.
        let raw = unsafe {
            SendMessageW(
                self.hwnd,
                TVM_INSERTITEMW,
                WPARAM(0),
                LPARAM(std::ptr::from_mut(&mut tvis) as isize),
            )
        }
        .0;
        let handle = HTREEITEM(raw);
        if raw != 0 {
            self.nodes.insert(raw, kind);
        }
        handle
    }
}

fn has_any_subdir(dir: &Path) -> bool {
    let Ok(mut rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.by_ref()
        .take(32)
        .filter_map(Result::ok)
        .any(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
}
