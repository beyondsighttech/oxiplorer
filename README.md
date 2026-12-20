# OxiPlorer

**A fast, screen-reader-first, clean-room Rust rewrite of Windows File Explorer and the Windows Desktop Shell (`v0.1.0`).**

`OxiPlorer` (`oxiplorer.exe`) is built directly on native Windows Win32, ComCtl32 v6, COM, Shell, DWM, WIC, Core Audio, WinRT Windows Hello, and UI Automation APIs (`windows` crate 0.58) with zero WebView, Electron, or XAML overhead. It is engineered from the ground up so folders with **1,000,000+ files** open, scroll, sort, filter, and announce to screen readers without hanging the UI thread.

---

## Key Features

### 1,000,000+ File Zero-Hang Engine (`explorer-core`)
- **Structure-of-Arrays (`EntryStore`)**: 40-byte per-entry metadata records plus a contiguous UTF-8 string arena (~72.6 MiB total for 1,000,000 entries).
- **Parallel Natural Sort & Filtering**: `rayon`-powered Windows-style natural sort (`file2 < file10`, folders first) offloaded off the UI thread for large folders, plus compiled glob/substring/size/extension filter predicates.
- **Bitset Selection (`SelectionSet`)**: O(N/64) bulk `Select All` / invert / range selection (`~3 µs` on 1,000,000 rows) with O(1) `LVM_GETSELECTEDCOUNT` status bar updates.
- **Streaming Enumeration & Live Watch**: Background `FindFirstFileExW` with `\\?\` extended-length paths (`> 260` chars), atomic generation cancellation, debounced overlapped `ReadDirectoryChangesW`, and parallel recursive search with reparse-point loop protection.
- **Zero-Allocation Virtual Cell Formatting**: `LVS_OWNERDATA` virtual `SysListView32` queries only visible rows via `LVN_GETDISPINFOW` into thread-local UTF-16 scratch buffers with local timezone timestamps and configurable file extension visibility.

### First-Class Screen Reader & Keyboard Accessibility
- **100% Native Win32/ComCtl32 v6 Controls**: Virtual `SysListView32`, `SysTreeView32`, `SysTabControl32`, `Edit`, `msctls_statusbar32`, `ComboBox`, `ListBox`, `Button`, and native Win32 menu bar with embedded ComCtl32 v6, `PerMonitorV2` DPI, and `longPathAware` manifest.
- **Immediate Focus & Full Keyboard Traversal**: Opens directly with focus on the **File list**; `Tab`/`Shift+Tab` moves across all controls and `F6`/`Shift+F6` cycles major panes; all modal dialogs and shell popups use `WS_EX_CONTROLPARENT`.
- **UIA3 Accessible Names & O(1) `IGridProvider`**: Every control and symbol button (`New tab`, `Close tab`, `Back`, `Forward`, `Up`, `Refresh`, `Show desktop`, `More power options`, `Rename item`) exposes human-readable UIA names via a `ProviderOptions_OverrideProvider` subclass, and `VirtualListView` exposes O(1) `IGridProvider` (`RowCount`, `ColumnCount`, `GetItem(row, col)`) even across 1,000,000 virtual rows.
- **Live Announcements (`UiaRaiseNotificationEvent`)**: Non-intrusive screen-reader feedback for NVDA, JAWS, and Narrator on folder load, sort, search, copy/cut/paste, delete, undo/redo, archive/vault operations, remote transfers, and shell toggles.
- **High Contrast & Theme Fidelity**: Adapts to Windows 11 Light/Dark/Mica themes while disabling custom chrome whenever Windows High Contrast (`SPI_GETHIGHCONTRAST`) is active.

### Clean File Explorer + Built-In Power Tools
- **Uncluttered Chrome + Native Menu Bar**: Clean Tab bar, Address/Search bar, Navigation tree, Virtual File list, Status bar, and standard 6-menu bar (`Alt+F` File, `Alt+E` Edit, `Alt+V` View, `Alt+G` Go, `Alt+T` Tools, `Alt+H` Help).
- **Immediate Full Classic Right-Click Menus**: Full native Windows `IContextMenu` / `IContextMenu2` / `IContextMenu3` shell extensions on first right-click or `Shift+F10` / `Menu` key — no "Show more options" detour.
- **Built-In Multi-Format Archive Manager** (no 7-Zip required):
  - **Compress (`Compress to Archive...`)**: Accessible dialog choosing format (`.zip`, `.7z`, `.tar.zst`, `.tar.gz`, `.tar.xz`, `.tar.bz2`, `.tar`, `.iso`), compression level (*Store / Fast / Normal / Maximum*), destination folder, and optional AES-256 password for `.zip`.
  - **Extract (`Extract Archive...`)**: Accessible dialog supporting `.zip` (including AES-256 password-protected), `.7z`, `.rar`, `.iso`, `.tar.*`, and `.cab` with Zip-Slip path traversal protection and *"Open extracted folder when complete"*.
- **Windows Hello File & Folder Vaults (`.oxivault`)**:
  - Protect any file or folder with authenticated **AES-256-GCM** encryption whose random 256-bit key is wrapped via Windows DPAPI (`CryptProtectData`).
  - Unlocking triggers the native Windows Security / **Windows Hello** prompt (PIN, fingerprint, face, or Windows password) via `IUserConsentVerifierInterop` — no separate per-file passwords to manage.
  - Pre-checks Windows Hello availability before locking, leaves *"Remove unencrypted original"* unchecked by default, and auto-renames on unlock collision so existing files are never overwritten.
- **Async FTP / FTPS / SFTP / WebDAV Client**:
  - Connect via **Tools → Connect FTP / SFTP / WebDAV Server...** or type `ftp://`, `ftps://`, `sftp://`, `dav://`, or `davs://` directly in the Address bar (`Alt+D`).
  - Browse remote folders, download files, and upload files (**Tools → Upload File to Current Remote Folder...**) asynchronously in the exact same File list UI with zero lag (stdin `curl -K -` auth for FTP/FTPS/WebDAV; OpenSSH key auth for SFTP).
- **Complete File Operations**: Native `IFileOperation` copy/move/delete/rename with progress dialogs and Recycle Bin (`$I`/`$R` parser + Restore), multi-level Undo/Redo (`Ctrl+Z` / `Ctrl+Y`), inline stem-selected rename (`F2` and immediately after `Ctrl+Shift+N`), Properties (`Alt+Enter`), clipboard `CF_HDROP`, OLE Drag & Drop, and network share mapping.

### Full Windows Shell Replacement (`--shell`) & Settings Dialog
- **OxiPlorer Settings Dialog** (**Tools → OxiPlorer Settings...** or right-click Taskbar → **OxiPlorer Settings...**): Customize Start Menu style (*Windows 11* / *Classic Windows 7*), Taskbar mode (*Standard* / *Uncluttered*), **Hide Desktop completely** (taskbar + apps only), individual visibility toggles for every Taskbar element (*Run button, Pinned apps, Running windows, System tray icons, Volume, Network, Battery, Keyboard layout, Clock, Show Desktop*), hidden files, and file extensions — saved in `%APPDATA%\oxiplorer\config.json` and applied live.
- **Multi-Monitor Desktop Host**: WIC wallpaper renderer across all monitors plus virtual Desktop `SysListView32` icons and `Win+D` / `Win+M` Show Desktop (can be hidden completely in Settings).
- **Grouped Accessible Taskbar & System Tray**: `Shell_TrayWnd`, `AppBarManager` (`WM_COPYDATA` `APPBARDATA` + `SPI_SETWORKAREA`), `TrayNotifyWnd` (`SHELLTRAYDATA` / `NOTIFYICONDATAW32` v0–v4 + `TaskbarCreated` broadcast + callback forwarding), pinned apps, live window buttons (diffed in-place to preserve focus), Core Audio Volume/Mute, Network, Battery, Keyboard/IME, and Clock. `Tab` switches logical Taskbar zones (*Start → Running applications → System tray → Show desktop*) and `Left`/`Right`/`Home`/`End` moves within each zone.
- **Live-Switchable Start Menu (Windows 11 & Classic Windows 7)**, **Win+R Run Dialog** (with MRU history, Browse, Run as Admin), and **Win+X Quick Link Menu**.
- **Safe Per-User Shell Switcher**: Modifies only per-user `HKCU` keys and automatically writes one-click `restore-windows-explorer.bat` and `restore-windows-explorer.reg` recovery files before any change.

### Versioning, GitHub Auto-Updater & Windows Installer
- **Native PE Version Info**: Embedded Win32 `VERSIONINFO` (`0.1.0`), `oxiplorer.exe --version`, and **Help → About OxiPlorer...**.
- **GitHub Releases Auto-Updater**: **Help → Check for Updates (GitHub)...** or `oxiplorer.exe --check-update` checks the latest GitHub Release asynchronously, downloads the HTTPS installer, and prompts to upgrade.
- **Inno Setup Installer**: `installer/oxiplorer.iss` compiles a per-user `OxiPlorer-Setup-<version>.exe` installer with Start Menu shortcuts, optional Desktop icon, optional PATH entry, optional reversible HKCU folder handler, and clean HKCU rollback on uninstall.

---

## Architecture

```text
oxiplorer (Cargo workspace)
├── crates/explorer-core   # Pure Rust 1M+ engine: EntryStore SoA, rayon sort/filter,
│                          # SelectionSet, zero-alloc UTF-16 formatters, async FS enum,
│                          # overlapped watcher, recursive search, tabs, Undo/Redo,
│                          # multi-format archives, AES-256-GCM vault, FTP/SFTP/WebDAV,
│                          # GitHub Releases updater, Recycle Bin & shell state models
├── crates/explorer-win32  # Safe Win32/COM/UIA wrappers: DPI/ComCtl32, Light/Dark/HighContrast
│                          # theme, UiaAnnouncer + UIA3 Name override provider, VirtualListView
│                          # + O(1) IGridProvider override, NavTreeView, classic IContextMenu,
│                          # IFileOperation, clipboard/OLE DnD, Windows Hello + DPAPI auth,
│                          # UWP AppsFolder, OS sensors, WIC wallpaper, HKCU shell switcher
├── crates/explorer-app    # `oxiplorer.exe` binary: Tabbed ExplorerWindow, SettingsDialog,
│                          # Compress/Extract/Vault/Remote dialogs, DesktopWindow, TaskbarWindow,
│                          # StartMenuWindow (Win 11 / Classic Win 7), RunDialog, QuickLink,
│                          # ShellSession, live IUIAutomation test suite
├── installer/             # Inno Setup script (`oxiplorer.iss`) for Windows installer
└── .github/workflows/     # CI (`ci.yml`) and tagged Release + Installer (`release.yml`)
```

All code is a 100% clean-room MIT-licensed Rust implementation over public Windows SDK APIs and documented shell interop protocols.

---

## Keyboard Shortcuts

### File Explorer
| Shortcut | Action |
|---|---|
| `Tab` / `Shift+Tab` | Move focus across all controls |
| `F6` / `Shift+F6` | Cycle major panes (Tabs, Address bar, Search, Navigation pane, File list, Status bar) |
| `Alt+F / E / V / G / T / H` | Open native Menu bar (File, Edit, View, Go, Tools, Help) |
| `Ctrl+T` / `Ctrl+W` / `Ctrl+Tab` / `Ctrl+1..9` | New tab / Close tab / Switch tabs (works from any pane) |
| `Ctrl+N` | Open new Explorer window |
| `Alt+D` / `Ctrl+L` / `F4` | Focus Address bar (supports local paths, UNC, `ftp://`, `ftps://`, `sftp://`, `dav://`, `davs://`) |
| `Ctrl+F` / `Ctrl+E` | Focus Search box (`Enter` for recursive search; `Escape` clears and returns to File list) |
| `Alt+Left` / `Alt+Right` / `Alt+Up` / `Backspace` | Back / Forward / Up one folder |
| `Enter` | Open selected file, folder, remote folder/file, or unlock `.oxivault` via Windows Hello |
| `F2` | Inline rename (auto-selects filename stem, excluding extension) |
| `F5` | Refresh current folder |
| `Shift+F10` / `Menu` (`Apps`) | Open full classic context menu (includes Compress, Extract, Windows Hello Protect/Unlock, Open in new tab, Copy as path) |
| `Alt+Enter` | Open native Windows Properties dialog |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` / `Ctrl+Shift+C` | Copy / Cut / Paste / Copy full paths |
| `Ctrl+A` / `Ctrl+Shift+N` | Select all / Create new folder (and enter inline rename) |
| `Delete` / `Shift+Delete` | Move to Recycle Bin / Permanent delete (with confirmation) |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo file operation |
| `Ctrl+H` | Toggle hidden files |

### Full Shell (`--shell`) & Preview (`--shell --preview`)
| Full Shell | Preview Mode | Action |
|---|---|---|
| `Win` / `Ctrl+Esc` | `Alt+Shift+S` (or `Ctrl+Alt+S`) | Toggle Start Menu (Windows 11 or Classic Windows 7) |
| `Win+E` | `Alt+Shift+E` | Open OxiPlorer File Explorer |
| `Win+R` | `Alt+Shift+R` | Open Run dialog |
| `Win+D` / `Win+M` | — | Toggle Show Desktop |
| `Win+T` / `Win+B` | `Alt+Shift+T` | Focus Taskbar (`Tab` switches zones; `Left`/`Right` moves within zone) |
| `Win+X` / Right-click Start | `Alt+Shift+X` | Open Quick Link menu |
| — | `Alt+Shift+Q` | Exit `--shell --preview` cleanly |
| Right-click Taskbar background | Right-click Taskbar background | Switch Start Menu style, toggle Uncluttered taskbar, or open **OxiPlorer Settings...** |

---

## Building, Testing & Packaging

Requires Rust `1.80+` on Windows 10/11 (`x86_64-pc-windows-msvc`).

```powershell
# Build release binary (target\release\oxiplorer.exe)
cargo build --release

# Run formatting, Clippy (strict -D warnings), and workspace unit/integration tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1 --skip stress_1m_virtual

# Run the 1,000,000-entry virtual benchmark (release mode)
cargo test -p explorer-core --release --test stress_1m -- --nocapture

# Run live Windows IUIAutomation accessibility + 1M-row UI tests
cargo test -p explorer-app --test uia_accessibility -- --test-threads=1 --nocapture

# Build Windows Installer with Inno Setup 6/7 (outputs target\installer\OxiPlorer-Setup-0.1.0.exe)
& "C:\Program Files\Inno Setup 7\ISCC.exe" installer\oxiplorer.iss
```

---

## Running & Safe Shell Switching

### 1. Standalone File Explorer & CLI
```powershell
.\target\release\oxiplorer.exe
.\target\release\oxiplorer.exe C:\Windows
.\target\release\oxiplorer.exe /select,"C:\Windows\notepad.exe"
.\target\release\oxiplorer.exe --new-window --synthetic-1m
.\target\release\oxiplorer.exe --help
.\target\release\oxiplorer.exe --version
.\target\release\oxiplorer.exe --check-update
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

# Install OxiPlorer as your per-user Windows shell (writes recovery scripts first)
.\target\release\oxiplorer.exe --shell-install

# Optional: also make OxiPlorer the default handler for folders/drives
.\target\release\oxiplorer.exe --set-default-explorer

# Instant rollback at any time (restores Windows shell & restarts C:\Windows\explorer.exe)
.\target\release\oxiplorer.exe --restore-windows-shell
.\target\release\oxiplorer.exe --unset-default-explorer
```

Before writing `HKCU\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell`, `--shell-install` automatically generates two standalone recovery files in `%LOCALAPPDATA%\oxiplorer\`:
- `restore-windows-explorer.bat` — double-click or run from `Ctrl+Shift+Esc` → Task Manager → Run new task to restore stock `explorer.exe` even if `oxiplorer.exe` is moved or deleted.
- `restore-windows-explorer.reg` — standard Registry Editor rollback file.

---

## License

Licensed under the MIT License (see [LICENSE](LICENSE)).
