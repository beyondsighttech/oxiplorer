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
    /// Intercept bare `Win` key taps in `--start-menu` companion mode (keeps `Win+*` & `Alt+Tab` native).
    pub intercept_win_key: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            quick_access: Vec::new(),
            saved_network: Vec::new(),
            saved_remotes: Vec::new(),
            start_pins: Vec::new(),
            run_mru: Vec::new(),
            show_hidden: false,
            show_extensions: true,
            check_updates_on_start: false,
            view_mode: ViewMode::Details,
            sort: SortSpec::default(),
            start_menu_style: StartMenuStyle::Win11,
            intercept_win_key: true,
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
