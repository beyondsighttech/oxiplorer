# OxiPlorer

**A fast, screen-reader-first, clean-room Rust rewrite of Windows File Explorer and the Windows Desktop Shell.**

`OxiPlorer` (`oxiplorer.exe`) is built directly on native Windows Win32, ComCtl32 v6, COM, Shell, DWM, WIC, Core Audio, and UI Automation APIs (`windows` crate 0.58) with zero WebView, Electron, or XAML overhead. It is engineered from the ground up so folders with **1,000,000+ files** open, scroll, sort, filter, and announce to screen readers without hanging the UI thread.

---

## Key Features

### 1,000,000+ File Zero-Hang Engine (`explorer-core`)
- **Structure-of-Arrays (`EntryStore`)**: 40-byte per-entry metadata records plus a contiguous UTF-8 string arena (~72.6 MiB total for 1,000,000 entries).
- **Parallel Natural Sort & Filtering**: `rayon`-powered Windows-style natural sort (`file2 < file10`, folders first) and compiled glob/substring/size/extension filter predicates.
- **Bitset Selection (`SelectionSet`)**: O(N/64) bulk `Select All` / invert / range selection (`~5 µs` on 1,000,000 rows).
- **Streaming Enumeration & Live Watch**: Background `FindFirstFileExW` with `\\?\` extended-length paths (`> 260` chars), atomic generation cancellation, debounced overlapped `ReadDirectoryChangesW`, and parallel recursive search with reparse-point loop protection.
- **Zero-Allocation Virtual Cell Formatting**: `LVS_OWNERDATA` virtual `SysListView32` queries only the ~30–50 visible rows via `LVN_GETDISPINFOW` into thread-local UTF-16 scratch buffers.

### First-Class Screen Reader & Keyboard Accessibility
- **100% Native Win32/ComCtl32 v6 Controls**: Virtual `SysListView32`, `SysTreeView32`, `SysTabControl32`, `Edit`, `msctls_statusbar32`, `ComboBox`, `ListBox`, and `Button` with embedded ComCtl32 v6, `PerMonitorV2` DPI, and `longPathAware` manifest.
- **Explicit Accessible Names & O(1) `IGridProvider`**: Every control exposes a clear UIA name (`"Tabs"`, `"Address bar"`, `"Search current folder"`, `"Navigation pane"`, `"File list"`, `"Status bar"`, `"Desktop"`, `"Taskbar"`, `"System tray"`, `"Search apps"`), and `VirtualListView` attaches a `ProviderOptions_OverrideProvider` exposing O(1) `IGridProvider` (`RowCount`, `ColumnCount`, `GetItem(row, col)`) even across 1,000,000 virtual rows.
- **Live Announcements (`UiaRaiseNotificationEvent`)**: Non-intrusive screen-reader feedback for NVDA, JAWS, and Narrator on folder load, sort, search, copy/cut/paste, delete, undo/redo, and shell toggles.
- **High Contrast & Theme Fidelity**: Automatically adapts to Windows 11 Light/Dark/Mica themes while disabling custom chrome whenever Windows High Contrast (`SPI_GETHIGHCONTRAST`) is active.

### Win 11 + Classic File Explorer
- **Tabbed Browsing** with per-tab Back/Forward/Up history, single-instance named-pipe IPC (`oxiplorer <path>` opens a new tab; `--new-window` opens a fresh window), and `/select,"<path>"` support.
- **Immediate Full Classic Right-Click Menus**: Full native Windows `IContextMenu` / `IContextMenu2` / `IContextMenu3` shell extensions on first right-click or `Shift+F10` / `Menu` key — no "Show more options" detour.
- **Complete File Operations**: Native `IFileOperation` copy/move/delete/rename with progress dialogs and Recycle Bin (`$I`/`$R` parser + Restore), multi-level Undo/Redo (`Ctrl+Z` / `Ctrl+Y`), built-in ZIP compress/extract with Zip-Slip path traversal protection, inline stem-selected rename (`F2`), Properties (`Alt+Enter`), clipboard `CF_HDROP`, OLE Drag & Drop, and network share mapping.

### Full Windows Shell Replacement (`--shell`)
- **Multi-Monitor Desktop Host**: WIC wallpaper renderer across all monitors plus virtual Desktop `SysListView32` icons and `Win+D` / `Win+M` Show Desktop.
- **Taskbar & System Tray**: `Shell_TrayWnd`, `AppBarManager` (`WM_COPYDATA` `APPBARDATA` + `SPI_SETWORKAREA`), `TrayNotifyWnd` (`SHELLTRAYDATA` / `NOTIFYICONDATAW32` v0–v4 + `TaskbarCreated` broadcast + callback forwarding), pinned apps, live window buttons, and built-in Core Audio Volume/Mute, Network, Battery, Keyboard/IME, and Clock indicators.
- **Live-Switchable Start Menu (Windows 11 & Classic Windows 7)**: Switch at any time between the clean Windows 11 Start Menu and the Classic Windows 7 two-column Start Menu (left programs list + bottom search, right User / Documents / Downloads / Pictures / Music / Computer / Control Panel / Settings / Run / Shut down), persisted in `config.json`.
- **Uncluttered Taskbar Mode**: Right-click the taskbar background to toggle **Uncluttered taskbar** (compact `40px` bar hiding redundant buttons/labels and desktop AC clutter), persisted in `config.json`.
- **Win+R Run Dialog & Win+X Quick Link Menu**: Accessible Run dialog with MRU history, Browse, and Run as Administrator, plus classic `Win+X` menu with mnemonics and power actions.
- **Safe Per-User Shell Switcher**: Modifies only per-user `HKCU` keys (`Winlogon\Shell` and optional `Folder`/`Directory`/`Drive` overrides) and automatically writes one-click `restore-windows-explorer.bat` and `restore-windows-explorer.reg` recovery files before making any change.

---

## Architecture

```text
oxiplorer (Cargo workspace)
├── crates/explorer-core   # Pure Rust 1M+ engine: EntryStore SoA, rayon sort/filter,
│                          # SelectionSet, zero-alloc UTF-16 formatters, async FS enum,
│                          # overlapped watcher, recursive search, tabs, Undo/Redo, ZIP,
│                          # Recycle Bin parser, AppBar/Tray/AppIndex/StartupApproved models
├── crates/explorer-win32  # Safe Win32/COM/UIA wrappers: DPI/ComCtl32, Light/Dark/HighContrast
│                          # theme, UiaAnnouncer + IAccPropServices, VirtualListView + O(1)
│                          # IGridProvider override, NavTreeView, classic IContextMenu,
│                          # IFileOperation, clipboard/OLE DnD, UWP AppsFolder, Core Audio/
│                          # Network/Battery sensors, WIC wallpaper, logon bootstrap, HKCU switcher
└── crates/explorer-app    # `oxiplorer.exe` binary: Tabbed ExplorerWindow, DesktopWindow,
                           # TaskbarWindow (Standard/Uncluttered), StartMenuWindow (Win 11 /
                           # Classic Win 7), RunDialog, QuickLink (Win+X), ShellSession, UIA tests
```

All code is a 100% clean-room MIT-licensed Rust implementation over public Windows SDK APIs and documented shell interop protocols.

---

## Keyboard Shortcuts

### File Explorer
| Shortcut | Action |
|---|---|
| `F6` / `Shift+F6` | Cycle focus across Tabs, Address bar, Search, Navigation pane, File list, Status bar |
| `Ctrl+T` / `Ctrl+W` / `Ctrl+Tab` / `Ctrl+Shift+Tab` | New tab / Close tab / Next tab / Previous tab |
| `Ctrl+N` | Open new Explorer window |
| `Alt+D` / `Ctrl+L` / `F4` | Focus Address bar |
| `Ctrl+F` / `Ctrl+E` | Focus Search box (`Escape` clears and returns to File list) |
| `Alt+Left` / `Alt+Right` / `Alt+Up` / `Backspace` | Back / Forward / Up one folder |
| `Enter` | Open selected file or folder |
| `F2` | Inline rename (auto-selects filename stem, excluding extension) |
| `F5` / `Ctrl+R` | Refresh current folder |
| `Shift+F10` / `Menu` (`Apps`) | Open full classic context menu at focused item |
| `Alt+Enter` | Open native Windows Properties dialog |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | Copy / Cut / Paste files |
| `Ctrl+Shift+C` | Copy full paths of selected items as text |
| `Ctrl+A` / `Ctrl+Shift+N` | Select all / Create new folder |
| `Delete` / `Shift+Delete` | Move to Recycle Bin / Permanent delete (with confirmation) |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo file operation |
| `Ctrl+H` | Toggle hidden files |

### Full Shell (`--shell`)
| Shortcut | Action |
|---|---|
| `Win` / `Ctrl+Esc` | Toggle Start Menu (Windows 11 or Classic Windows 7 style) |
| `Win+E` | Open `oxiplorer` File Explorer |
| `Win+R` | Open Run dialog |
| `Win+D` / `Win+M` | Toggle Show Desktop |
| `Win+T` / `Win+B` | Focus Taskbar strip / Focus System Tray |
| `Win+X` / Right-click Start | Open Quick Link menu |
| Right-click Taskbar background | Switch Start Menu style (`Windows 11` / `Classic Windows 7`) or toggle `Uncluttered taskbar` |

---

## Building & Testing

Requires Rust `1.80+` on Windows 10/11 (`x86_64-pc-windows-msvc`).

```powershell
# Build release binary (target\release\oxiplorer.exe)
cargo build --release

# Run formatting, Clippy (strict -D warnings), and full workspace unit/integration tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Run the 1,000,000-entry virtual benchmark (release mode)
cargo test -p explorer-core --release --test stress_1m -- --nocapture

# Run live Windows IUIAutomation accessibility + 1M-row UI tests (serialized)
cargo test -p explorer-app --test uia_accessibility -- --test-threads=1 --nocapture

# Optional: real NTFS 1,000,000-file disk stress benchmark (creates/cleans 1M temp files)
cargo test -p explorer-core --release --test fs_integration stress_real_disk_1m -- --ignored --nocapture
```

---

## Running & Safe Shell Switching

### 1. Standalone File Explorer
```powershell
.\target\release\oxiplorer.exe
.\target\release\oxiplorer.exe C:\Windows
.\target\release\oxiplorer.exe /select,"C:\Windows\notepad.exe"
.\target\release\oxiplorer.exe --new-window --synthetic-1m
```

### 2. Safe Side-by-Side Shell Preview (Recommended First)
Test Desktop, Taskbar, System Tray, Win 11 / Classic Win 7 Start Menu, Uncluttered Taskbar, Run, and Win+X **without touching the registry or stopping Windows `explorer.exe`**:

```powershell
.\target\release\oxiplorer.exe --shell --preview
```

### 3. Install / Rollback as Per-User Windows Shell (`HKCU` Only)
```powershell
# Check current shell registration status
.\target\release\oxiplorer.exe --shell-status

# Install oxiplorer as your per-user Windows shell (writes recovery scripts first)
.\target\release\oxiplorer.exe --shell-install

# Optional: also make oxiplorer the default handler for folders/drives
.\target\release\oxiplorer.exe --set-default-explorer

# Instant rollback at any time (restores Windows shell & restarts C:\Windows\explorer.exe)
.\target\release\oxiplorer.exe --restore-windows-shell
.\target\release\oxiplorer.exe --unset-default-explorer
```

Before writing `HKCU\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell`, `--shell-install` automatically generates two standalone recovery files in `%LOCALAPPDATA%\oxiplorer\`:
- `restore-windows-explorer.bat` — double-click or run from `Ctrl+Shift+Esc` -> Task Manager -> Run new task to restore stock `explorer.exe` even if `oxiplorer.exe` is moved or deleted.
- `restore-windows-explorer.reg` — standard Registry Editor rollback file.

---

## License

Licensed under the MIT License (see `Cargo.toml`).
