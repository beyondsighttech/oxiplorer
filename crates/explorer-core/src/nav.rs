//! Navigation locations, per-tab history stacks, and multi-tab management.

use std::path::PathBuf;

use crate::remote::RemoteUrl;
use crate::sort::SortSpec;

/// Logical navigation target displayed by an explorer tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// Filesystem directory or UNC share path.
    Path(PathBuf),
    /// Remote FTP, FTPS, SFTP, or WebDAV/WebDAVS directory.
    Remote(RemoteUrl),
    /// Virtual "This PC" view listing mounted drives.
    ThisPc,
    /// Virtual "Quick Access" view listing pinned folders.
    QuickAccess,
    /// Virtual Recycle Bin view aggregating `$Recycle.Bin` items.
    RecycleBin,
    /// Virtual Network view listing mapped drives and saved UNC shortcuts.
    Network,
    /// Live recursive search results rooted at `root`.
    Search {
        /// Base directory being searched.
        root: PathBuf,
        /// Raw query string entered by the user.
        query: String,
    },
}

impl Location {
    /// Human-readable short title suitable for tab labels and window titles.
    #[must_use]
    pub fn display_title(&self) -> String {
        match self {
            Self::Path(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| p.to_string_lossy().into_owned()),
            Self::Remote(r) => r.display_title(),
            Self::ThisPc => "This PC".to_string(),
            Self::QuickAccess => "Quick Access".to_string(),
            Self::RecycleBin => "Recycle Bin".to_string(),
            Self::Network => "Network".to_string(),
            Self::Search { query, .. } => format!("Search: {query}"),
        }
    }

    /// Address-bar string representation of this location.
    #[must_use]
    pub fn address_text(&self) -> String {
        match self {
            Self::Path(p) => p.to_string_lossy().into_owned(),
            Self::Remote(r) => r.display_url(),
            Self::ThisPc => "This PC".to_string(),
            Self::QuickAccess => "Quick Access".to_string(),
            Self::RecycleBin => "Recycle Bin".to_string(),
            Self::Network => "Network".to_string(),
            Self::Search { root, query } => format!("search:{query} in {}", root.display()),
        }
    }

    /// Returns the parent location when navigating "Up" (`Alt+Up`), or `None` at the top.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Path(p) => {
                if let Some(parent) = p.parent() {
                    if !parent.as_os_str().is_empty() && parent != p.as_path() {
                        return Some(Self::Path(parent.to_path_buf()));
                    }
                }
                Some(Self::ThisPc)
            }
            Self::Remote(r) => r.parent().map(Self::Remote).or(Some(Self::Network)),
            Self::Search { root, .. } => Some(Self::Path(root.clone())),
            Self::QuickAccess | Self::RecycleBin | Self::Network => Some(Self::ThisPc),
            Self::ThisPc => None,
        }
    }
}

/// Per-tab navigation and sort state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabState {
    /// Unique tab identifier within the owning [`TabManager`].
    pub id: u64,
    /// Current active location.
    pub location: Location,
    /// Back navigation history (most recent at the back).
    pub back_stack: Vec<Location>,
    /// Forward navigation history (most recent at the back).
    pub forward_stack: Vec<Location>,
    /// Active sort specification for this tab.
    pub sort: SortSpec,
    /// Optional filename to focus and scroll into view after the current load completes.
    pub pending_select: Option<String>,
}

impl TabState {
    fn new(id: u64, location: Location, sort: SortSpec) -> Self {
        Self {
            id,
            location,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            sort,
            pending_select: None,
        }
    }
}

/// Manages open tabs and navigation history for an Explorer window.
#[derive(Debug, Clone)]
pub struct TabManager {
    tabs: Vec<TabState>,
    closed: Vec<(usize, TabState)>,
    active_index: usize,
    next_id: u64,
    default_sort: SortSpec,
}

impl TabManager {
    /// Creates a tab manager with a single initial tab.
    #[must_use]
    pub fn new(initial: Location) -> Self {
        let default_sort = SortSpec::default();
        Self {
            tabs: vec![TabState::new(1, initial, default_sort)],
            closed: Vec::new(),
            active_index: 0,
            next_id: 2,
            default_sort,
        }
    }

    /// Sets the default sort spec used when opening new tabs.
    pub fn set_default_sort(&mut self, sort: SortSpec) {
        self.default_sort = sort;
    }

    /// Opens a new tab at `location`, activates it, and returns its unique ID.
    pub fn new_tab(&mut self, location: Location) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.tabs
            .push(TabState::new(id, location, self.default_sort));
        self.active_index = self.tabs.len() - 1;
        id
    }

    /// Closes the tab at `index`. Refuses to close the last remaining tab.
    pub fn close_tab(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return false;
        }
        let mut tab = self.tabs.remove(index);
        // Reopening should never keep credentials from a closed remote session in memory.
        let scrub = |loc: &mut Location| {
            if let Location::Remote(url) = loc {
                url.password = None;
            }
        };
        scrub(&mut tab.location);
        for location in tab
            .back_stack
            .iter_mut()
            .chain(tab.forward_stack.iter_mut())
        {
            scrub(location);
        }
        if self.closed.len() == 10 {
            self.closed.remove(0);
        }
        self.closed.push((index, tab));
        if self.active_index >= self.tabs.len() {
            self.active_index = self.tabs.len() - 1;
        } else if index < self.active_index {
            self.active_index -= 1;
        }
        true
    }

    /// Reopen the most recently closed tab at its old position, including its navigation history.
    pub fn reopen_closed(&mut self) -> bool {
        let Some((position, tab)) = self.closed.pop() else {
            return false;
        };
        self.active_index = position.min(self.tabs.len());
        self.tabs.insert(self.active_index, tab);
        true
    }

    #[must_use]
    pub fn can_reopen(&self) -> bool {
        !self.closed.is_empty()
    }

    /// Switches active tab to `index` if in bounds.
    pub fn switch_to(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        self.active_index = index;
        true
    }

    /// Advances to the next tab, wrapping around.
    pub fn next_tab(&mut self) {
        if !self.tabs.is_empty() {
            self.active_index = (self.active_index + 1) % self.tabs.len();
        }
    }

    /// Moves to the previous tab, wrapping around.
    pub fn prev_tab(&mut self) {
        if !self.tabs.is_empty() {
            self.active_index = if self.active_index == 0 {
                self.tabs.len() - 1
            } else {
                self.active_index - 1
            };
        }
    }

    /// Navigates the active tab to `target`, recording history and clearing forward history.
    pub fn navigate(&mut self, target: Location) {
        let tab = self.active_mut();
        if tab.location == target {
            return;
        }
        let prev = std::mem::replace(&mut tab.location, target);
        tab.back_stack.push(prev);
        if tab.back_stack.len() > 256 {
            tab.back_stack.remove(0);
        }
        tab.forward_stack.clear();
        tab.pending_select = None;
    }

    /// Navigates back in the active tab's history.
    pub fn go_back(&mut self) -> bool {
        let tab = self.active_mut();
        let Some(prev) = tab.back_stack.pop() else {
            return false;
        };
        let cur = std::mem::replace(&mut tab.location, prev);
        tab.forward_stack.push(cur);
        tab.pending_select = None;
        true
    }

    /// Navigates forward in the active tab's history.
    pub fn go_forward(&mut self) -> bool {
        let tab = self.active_mut();
        let Some(next) = tab.forward_stack.pop() else {
            return false;
        };
        let cur = std::mem::replace(&mut tab.location, next);
        tab.back_stack.push(cur);
        tab.pending_select = None;
        true
    }

    /// Navigates to the parent of the active tab's current location.
    pub fn go_up(&mut self) -> bool {
        let Some(parent) = self.active().location.parent() else {
            return false;
        };
        let prev_child_name = match &self.active().location {
            Location::Path(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()),
            _ => None,
        };
        self.navigate(parent);
        self.active_mut().pending_select = prev_child_name;
        true
    }

    /// Returns a reference to the active tab.
    #[must_use]
    pub fn active(&self) -> &TabState {
        &self.tabs[self.active_index]
    }

    /// Returns a mutable reference to the active tab.
    pub fn active_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_index]
    }

    /// Returns all open tabs in display order.
    #[must_use]
    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    /// Returns the index of the active tab.
    #[must_use]
    pub const fn active_index(&self) -> usize {
        self.active_index
    }
}
