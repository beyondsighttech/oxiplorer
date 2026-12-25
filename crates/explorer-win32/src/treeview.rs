//! Native `SysTreeView32` navigation pane (Quick Access, This PC, Drives, Recycle Bin, Network).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::POINT;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Controls::{
    HTREEITEM, TVGN_CARET, TVGN_CHILD, TVGN_NEXT, TVHITTESTINFO, TVHT_ONITEM, TVIF_CHILDREN,
    TVIF_IMAGE, TVIF_SELECTEDIMAGE, TVIF_TEXT, TVINSERTSTRUCTW, TVITEMW, TVI_FIRST, TVI_LAST,
    TVI_ROOT, TVM_DELETEITEM, TVM_GETNEXTITEM, TVM_HITTEST, TVM_INSERTITEMW, TVM_SELECTITEM,
    TVM_SETBKCOLOR, TVM_SETIMAGELIST, TVM_SETITEMW, TVM_SETTEXTCOLOR, TVSIL_NORMAL, TVS_HASBUTTONS,
    TVS_HASLINES, TVS_LINESATROOT, TVS_SHOWSELALWAYS,
};
use windows::Win32::UI::WindowsAndMessaging::GetMessagePos;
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

const MAX_PROBED_FOLDERS: usize = 512;
const MAX_PROBED_ENTRIES: usize = 2_000;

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
    drives: Vec<DriveNode>,
}

struct DriveNode {
    root: PathBuf,
    label: String,
    item: HTREEITEM,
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
            drives: Vec::new(),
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
        self.drives.clear();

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
        self.sync_drives(this_pc, folder_icon);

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
        self.sync_drives(this_pc, folder_icon);
    }

    fn next_item(&self, relation: u32, item: HTREEITEM) -> HTREEITEM {
        let found = unsafe {
            SendMessageW(
                self.hwnd,
                TVM_GETNEXTITEM,
                WPARAM(relation as usize),
                LPARAM(item.0),
            )
        };
        HTREEITEM(found.0)
    }

    fn remove_branch(&mut self, item: HTREEITEM) {
        let mut pending = vec![item];
        while let Some(current) = pending.pop() {
            self.nodes.remove(&current.0);
            self.expanded.remove(&current.0);
            let mut child = self.next_item(TVGN_CHILD, current);
            while child.0 != 0 {
                pending.push(child);
                child = self.next_item(TVGN_NEXT, child);
            }
        }
        unsafe {
            let _ = SendMessageW(self.hwnd, TVM_DELETEITEM, WPARAM(0), LPARAM(item.0));
        }
    }

    /// Moves the selection to the closest node already shown for `path`, without expanding any.
    pub fn select_path(&self, path: &Path) {
        let caret = self.next_item(TVGN_CARET, HTREEITEM(0));
        let depth_of = |kind: &TreeNodeKind| {
            let node = match kind {
                TreeNodeKind::Pinned(p)
                | TreeNodeKind::KnownFolder(p)
                | TreeNodeKind::Drive(p)
                | TreeNodeKind::Directory(p) => p.as_path(),
                TreeNodeKind::NetworkShare(share) => Path::new(share),
                _ => return None,
            };
            is_same_or_inside(path, node).then(|| node.components().count())
        };
        let best = self
            .nodes
            .iter()
            .filter_map(|(item, kind)| Some((depth_of(kind)?, *item == caret.0, *item)))
            .max();
        if let Some((_, false, item)) = best {
            self.select_item(HTREEITEM(item));
        }
    }

    /// Moves the selection to the first node whose kind equals `kind`.
    pub fn select_kind(&self, kind: &TreeNodeKind) {
        if self.selected_kind() == Some(kind) {
            return;
        }
        if let Some((item, _)) = self.nodes.iter().find(|(_, node)| *node == kind) {
            self.select_item(HTREEITEM(*item));
        }
    }

    /// Returns the selected node when the mouse is on its icon or name.
    #[must_use]
    pub fn clicked_selection(&self) -> Option<&TreeNodeKind> {
        let position = unsafe { GetMessagePos() };
        let mut hit = TVHITTESTINFO {
            pt: POINT {
                x: i32::from(position as u16 as i16),
                y: i32::from((position >> 16) as u16 as i16),
            },
            ..TVHITTESTINFO::default()
        };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut hit.pt);
            let _ = SendMessageW(
                self.hwnd,
                TVM_HITTEST,
                WPARAM(0),
                LPARAM(std::ptr::from_mut(&mut hit) as isize),
            );
        }
        let on_item = hit.flags.0 & TVHT_ONITEM.0 != 0;
        let selected = self.next_item(TVGN_CARET, HTREEITEM(0));
        (on_item && hit.hItem == selected)
            .then(|| self.kind_of(selected))
            .flatten()
    }

    fn select_item(&self, item: HTREEITEM) {
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                TVM_SELECTITEM,
                WPARAM(TVGN_CARET as usize),
                LPARAM(item.0),
            );
        }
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

        let folder_icon = icons.icon_index("", true, None, 0);

        let Ok(entries) = fs::read_dir(&path) else {
            return;
        };
        self.expanded.insert(item.0, true);
        let mut subdirs: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        subdirs.sort_by(|a, b| explorer_core::natural_cmp(&a.0, &b.0));
        if subdirs.is_empty() {
            self.mark_without_children(item);
        }

        for (index, (name, subpath)) in subdirs.into_iter().enumerate() {
            let has_child = index >= MAX_PROBED_FOLDERS || has_any_subdir(&subpath);
            self.insert_item(
                item,
                &name,
                folder_icon,
                has_child,
                TreeNodeKind::Directory(subpath),
            );
        }
    }

    fn mark_without_children(&self, item: HTREEITEM) {
        let mut node = TVITEMW {
            mask: TVIF_CHILDREN,
            hItem: item,
            ..TVITEMW::default()
        };
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                TVM_SETITEMW,
                WPARAM(0),
                LPARAM(std::ptr::from_mut(&mut node) as isize),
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

    fn sync_drives(&mut self, parent: HTREEITEM, folder_icon: i32) {
        let current: Vec<(PathBuf, String)> = enumerate_drives()
            .into_iter()
            .map(|drive| {
                let letter = drive.root.to_string_lossy();
                let letter = letter.trim_end_matches('\\');
                let label = if drive.label.is_empty() {
                    format!("Local Disk ({letter})")
                } else {
                    format!("{} ({letter})", drive.label)
                };
                (drive.root, label)
            })
            .collect();
        let known = std::mem::take(&mut self.drives);
        let (kept, gone): (Vec<DriveNode>, Vec<DriveNode>) = known.into_iter().partition(|node| {
            current
                .iter()
                .any(|(root, label)| *root == node.root && *label == node.label)
        });
        for node in gone {
            self.remove_branch(node.item);
        }
        let mut previous = TVI_FIRST;
        for (root, label) in current {
            let item = match kept.iter().find(|node| node.root == root) {
                Some(node) => node.item,
                None => self.insert_item_after(
                    parent,
                    previous,
                    &label,
                    folder_icon,
                    true,
                    TreeNodeKind::Drive(root.clone()),
                ),
            };
            previous = item;
            self.drives.push(DriveNode { root, label, item });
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
        self.insert_item_after(parent, TVI_LAST, text, icon, has_children, kind)
    }

    fn insert_item_after(
        &mut self,
        parent: HTREEITEM,
        after: HTREEITEM,
        text: &str,
        icon: i32,
        has_children: bool,
        kind: TreeNodeKind,
    ) -> HTREEITEM {
        let mut wide = to_wide(text);
        let mut tvis = TVINSERTSTRUCTW {
            hParent: parent,
            hInsertAfter: after,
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

fn is_same_or_inside(path: &Path, folder: &Path) -> bool {
    let mut parts = path.components();
    folder.components().all(|part| {
        parts.next().is_some_and(|own| {
            own.as_os_str().to_string_lossy().to_lowercase()
                == part.as_os_str().to_string_lossy().to_lowercase()
        })
    })
}

/// Looks for a subfolder. When a folder holds too many files to check quickly, it is shown as
/// expandable and corrected once the user expands it.
fn has_any_subdir(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for (index, entry) in entries.enumerate() {
        if index >= MAX_PROBED_ENTRIES {
            return true;
        }
        if entry
            .and_then(|e| e.file_type())
            .is_ok_and(|kind| kind.is_dir())
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subfolders_are_found_after_many_files_and_paths_match_by_component() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..100 {
            fs::write(dir.path().join(format!("a{index}.txt")), b"").unwrap();
        }
        assert!(!has_any_subdir(dir.path()));
        fs::create_dir(dir.path().join("zz")).unwrap();
        assert!(has_any_subdir(dir.path()));

        assert!(is_same_or_inside(
            Path::new(r"C:\Users\Ana"),
            Path::new(r"c:\users")
        ));
        assert!(!is_same_or_inside(
            Path::new(r"C:\Users2"),
            Path::new(r"C:\Users")
        ));
    }
}
