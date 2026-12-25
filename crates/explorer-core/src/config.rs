//! Persistent JSON configuration for `rexplorer` (pins, preferences, Run MRU).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::sort::SortSpec;
use crate::CoreResult;

/// Target launched by a pinned Start Menu or Taskbar item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppTarget {
    /// Classic Win32 executable or `.lnk` shortcut path.
    Win32Path(PathBuf),
    /// Packaged UWP/MSIX Application User Model ID (`FOLDERID_AppsFolder`).
    UwpAumid(String),
}

/// Pinned application entry stored in `config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedApp {
    /// Accessible display name shown on Start/Taskbar.
    pub name: String,
    /// Launch target (Win32 path or UWP AUMID).
    pub target: AppTarget,
}

/// File list view layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ViewMode {
    /// Multi-column details table (default, best for screen readers).
    #[default]
    Details,
    /// Compact multi-column list.
    List,
    /// Small system icons.
    SmallIcons,
    /// Large system icons.
    LargeIcons,
}

/// User-selectable Start Menu layout style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StartMenuStyle {
    /// Single-column Windows 11-inspired search + pinned/all apps menu.
    #[default]
    Win11,
    /// Beloved classic two-column Windows 7 Start Menu (left pinned/all apps + bottom search,
    /// right quick places: User, Documents, Downloads, Pictures, Music, Computer, Control Panel,
    /// Settings, Run, Shut down).
    ClassicWin7,
}

/// User-selectable Taskbar density / clutter mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TaskbarStyle {
    /// Full taskbar with Start, Run button, pinned apps, running windows, tray, and full OS status.
    #[default]
    Standard,
    /// Clean, uncluttered minimal taskbar (hides standalone Run button, trims redundant labels,
    /// compact height while preserving full screen-reader accessibility).
    Uncluttered,
}

/// Fine-grained visibility toggles for every Taskbar element (configured in Settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskbarElements {
    /// Show the standalone Run button next to Start.
    pub show_run_button: bool,
    /// Show pinned application buttons.
    pub show_pinned_apps: bool,
    /// Show running window buttons.
    pub show_running_windows: bool,
    /// Show third-party system tray icons (`TrayNotifyWnd`).
    pub show_system_tray: bool,
    /// Show the Volume indicator button.
    pub show_volume: bool,
    /// Show the Network indicator button.
    pub show_network: bool,
    /// Show the Battery/Power indicator button.
    pub show_battery: bool,
    /// Show the Keyboard layout / IME indicator button.
    pub show_keyboard: bool,
    /// Show the System Clock button.
    pub show_clock: bool,
    /// Show the far-right Show Desktop button.
    pub show_desktop_button: bool,
}

impl Default for TaskbarElements {
    fn default() -> Self {
        Self {
            show_run_button: true,
            show_pinned_apps: true,
            show_running_windows: true,
            show_system_tray: true,
            show_volume: true,
            show_network: true,
            show_battery: true,
            show_keyboard: true,
            show_clock: true,
            show_desktop_button: true,
        }
    }
}

/// Persisted user configuration for `OxiPlorer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Pinned Quick Access folders.
    pub quick_access: Vec<PathBuf>,
    /// Saved UNC network shortcuts (e.g. `\\server\share`).
    pub saved_network: Vec<String>,
    /// Saved remote FTP/SFTP/WebDAV URLs (without passwords).
    pub saved_remotes: Vec<String>,
    /// Pinned Start Menu entries.
    pub start_pins: Vec<PinnedApp>,
    /// Pinned Taskbar entries.
    pub taskbar_pins: Vec<PinnedApp>,
    /// Most-recently-used commands in the `Win+R` Run dialog.
    pub run_mru: Vec<String>,
    /// Whether hidden and system files are displayed.
    pub show_hidden: bool,
    /// Whether filename extensions are always displayed.
    pub show_extensions: bool,
    /// Check GitHub in the background at most once a day on launch, only when opted in.
    pub check_updates_on_start: bool,
    /// Active file list view mode.
    pub view_mode: ViewMode,
    /// Default directory sort specification.
    pub sort: SortSpec,
    /// Active Start Menu style (`Win11` or `ClassicWin7`).
    pub start_menu_style: StartMenuStyle,
    /// Active Taskbar density style (`Standard` or `Uncluttered`).
    pub taskbar_style: TaskbarStyle,
    /// Whether the Desktop icon surface is shown in `--shell` mode (`false` hides Desktop fully).
    pub show_desktop: bool,
    /// Per-element visibility toggles for the Taskbar.
    pub taskbar_elements: TaskbarElements,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            quick_access: Vec::new(),
            saved_network: Vec::new(),
            saved_remotes: Vec::new(),
            start_pins: Vec::new(),
            taskbar_pins: Vec::new(),
            run_mru: Vec::new(),
            show_hidden: false,
            show_extensions: true,
            check_updates_on_start: false,
            view_mode: ViewMode::Details,
            sort: SortSpec::default(),
            start_menu_style: StartMenuStyle::Win11,
            taskbar_style: TaskbarStyle::Standard,
            show_desktop: true,
            taskbar_elements: TaskbarElements::default(),
        }
    }
}

impl AppConfig {
    /// Loads configuration from `path`, returning defaults when missing or invalid.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        Self::try_load(path).unwrap_or_default()
    }

    /// Unlike startup, a live refresh must keep the existing settings if reading fails.
    pub fn try_load(path: &Path) -> CoreResult<Self> {
        let bytes = fs::read(path)?;
        Ok(serde_json::from_slice(&bytes)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?)
    }

    /// Saves configuration atomically as pretty-printed JSON.
    pub fn save(&self, path: &Path) -> CoreResult<()> {
        use std::io::Write;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        file.flush()?;
        file.as_file().sync_all()?;
        // Replace the previous file in one step. A failed save must leave it intact.
        file.persist(path).map_err(|err| err.error)?;
        Ok(())
    }

    /// Pushes a Run dialog command to the front of `run_mru`, deduplicating and capping at 25.
    pub fn push_run_mru(&mut self, cmd: String) {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        self.run_mru.retain(|x| !x.eq_ignore_ascii_case(trimmed));
        self.run_mru.insert(0, trimmed.to_string());
        self.run_mru.truncate(25);
    }

    /// Returns the default `%APPDATA%\oxiplorer\config.json` path.
    #[must_use]
    pub fn default_config_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("oxiplorer").join("config.json")
    }
}
