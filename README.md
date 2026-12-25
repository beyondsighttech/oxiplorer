# OxiPlorer

**A fast, screen-reader-first Windows File Explorer and Desktop Shell written in Rust (`v0.2.0`).**

OxiPlorer (`oxiplorer.exe`) uses native Windows Win32, ComCtl32 v6, COM, Shell, DWM, Core Audio, Windows Hello, and UI Automation APIs directly — with no Electron, WebView, or XAML. It stays responsive even in folders with **1,000,000+ files**, and is designed to work smoothly with **NVDA, JAWS, and Narrator**.

---

## Quick Start

### 1. Install (Recommended)
Download **`OxiPlorer-Setup-0.2.0.exe`** from [GitHub Releases](https://github.com/beyondsighttech/oxiplorer/releases) and run it (no admin required).

During setup, all Windows integration checkboxes are **optional and unchecked by default**:
- **Register OxiPlorer as per-user default folder handler** — replaces File Explorer when opening folders, drives, or pressing `Win+E` (`--set-default-explorer`). Does **not** replace your taskbar or Start menu.
- **Replace Windows Taskbar & Classic Start Menu with OxiPlorer** — enables OxiPlorer's Desktop, Taskbar, System Tray, and Start Menu (`--shell-install`). Sign out and back in to activate.
- **Add OxiPlorer to current user PATH** — lets you run `oxiplorer` from any terminal.

### 2. Portable ZIP
Extract **`OxiPlorer-0.2.0-portable-x64.zip`** anywhere and run `oxiplorer.exe`. No installation needed.

---

## Using the Classic Windows 7 Start Menu & Taskbar

Many users only enable *default folder handler* during setup and wonder why the Windows taskbar and Start menu didn't change. File Explorer replacement and Taskbar/Start Menu replacement are separate options.

### Step 1: Try Preview Mode First (Safest)
Preview runs OxiPlorer's taskbar and Start menu **side-by-side** with stock Windows Explorer without changing any registry keys:

```powershell
oxiplorer.exe --shell --preview
```

Or pick **Start taskbar preview** from the Start menu shortcut (`OxiPlorer (Shell Preview)`) or Explorer menu.

- Press **`Alt+Shift+S`** (or click **Start** / press **`Enter`** on it) to open the Start Menu.
- Press **`Alt+Shift+Q`** to exit Preview Mode cleanly.

### Step 2: Switch Between Windows 11 & Classic Windows 7 Start Menu
Inside the Start Menu:
- Click (or Tab to + press `Enter` on) **Classic Win 7 Style** to switch immediately to the two-column Classic Windows 7 Start Menu (left: apps + search box; right: User, Documents, Downloads, Pictures, Music, Computer, Control Panel, Settings, Run..., Shut down).
- Click **Win 11 Style** to switch back anytime.
- You can also switch in **Tools → OxiPlorer Settings...** or by right-clicking the Taskbar background.

Your choice is saved in `%APPDATA%\oxiplorer\config.json`.

### Step 3: Replace the Windows Shell (Optional, Reversible)
Once you like how Preview Mode works:
- Either check **Replace Windows Taskbar & Classic Start Menu with OxiPlorer** in the installer, **or** run:

```powershell
oxiplorer.exe --shell-install
```

- **Sign out and sign back in** for Windows to launch OxiPlorer as your shell.
- Only per-user `HKCU` registry keys are modified (never `HKLM`).

### Roll Back to Windows Explorer Anytime
Run the Start Menu shortcut **`OxiPlorer (Restore Windows Shell)`**, or run:

```powershell
oxiplorer.exe --restore-windows-shell
oxiplorer.exe --unset-default-explorer
```

Before changing `HKCU\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell`, `--shell-install` also writes two standalone recovery files inside `%LOCALAPPDATA%\oxiplorer\`:
- `restore-windows-explorer.bat` — run via Task Manager (`Ctrl+Shift+Esc` → *Run new task*) even if `oxiplorer.exe` is moved or deleted.
- `restore-windows-explorer.reg` — standard Registry Editor rollback file.

Uninstalling OxiPlorer also automatically rolls back its `HKCU` shell and folder-handler settings.

> **Note:** On some Windows 10/11 builds or managed PCs, Windows policy may ignore per-user `HKCU\...\Winlogon\Shell`. Always test `--shell --preview` first. The taskbar currently targets the **primary monitor** only.

---

## Key Features

- **1,000,000+ File Engine**: Parallel natural sorting (`file2 < file10`, folders first), fast compiled filters (`ext:pdf`, `>5MB`, `kind:folder`, quoted phrases, `!exclude`), bitset selection, long-path (`\\?\`) support, and live directory watching without freezing the UI.
- **Screen-Reader-First Accessibility**:
  - Native Win32/ComCtl32 v6 controls (`SysListView32`, `SysTreeView32`, `SysTabControl32`, `Edit`, `ListBox`, `Button`).
  - Focus opens directly on the **File list**; every control has a clear UIA3 accessible name.
  - O(1) UIA `IGridProvider` across 1,000,000 virtual rows.
  - Live `UiaRaiseNotificationEvent` announcements for navigation, sort, search, file ops, archives, remote transfers, and errors.
  - Full Windows **High Contrast** support (disables custom chrome automatically).
- **Classic Full Right-Click Menus**: Native Windows `IContextMenu` extensions appear immediately on right-click or `Shift+F10` / `Menu` key — no *"Show more options"* step.
- **Built-In Archives (no 7-Zip needed)**:
  - Compress to `.zip` (optional AES-256 password), `.7z`, `.tar.zst`, `.tar.gz`, `.tar.xz`, `.tar.bz2`, `.tar`, or `.iso`.
  - Extract `.zip`, `.7z`, `.rar`, `.iso`, `.tar.*`, and `.cab` with path-traversal (Zip-Slip), ADS, and symlink/reparse safety guards.
- **Existing `.oxivault` Unlock**: Existing `.oxivault` files can still be unlocked via Windows Hello or password without overwriting existing files. (Creating new `.oxivault` files is intentionally not in the UI.)
- **Async FTP / FTPS / SFTP / WebDAV**: Open remote servers from **Tools → Connect FTP / SFTP / WebDAV Server...** or type `ftp://`, `ftps://`, `sftp://`, `dav://`, or `davs://` in the Address bar (`Alt+D`).
- **Command Search & Quick Access**: Press `Ctrl+Shift+P` to search and run any Explorer command from the keyboard; reopen closed tabs from **Go**; pin folders to Quick Access.
- **Safe Updates**: **Help → Check for Updates (GitHub)...** or `oxiplorer.exe --check-update` verifies installer size and SHA-256 before prompting. Background update checks are **off by default** (opt-in inside Settings).

---

## Keyboard Shortcuts

### File Explorer
| Shortcut | Action |
|---|---|
| `Tab` / `Shift+Tab` | Move between controls |
| `F6` / `Shift+F6` | Cycle panes (Tabs, Address bar, Search, Navigation pane, File list, Status bar) |
| `Alt+F / E / V / G / T / H` | Open File, Edit, View, Go, Tools, or Help menu |
| `Ctrl+Shift+P` | Command Search |
| `Ctrl+T` / `Ctrl+W` / `Ctrl+Tab` / `Ctrl+1..9` | New tab / Close tab / Switch tabs |
| `Ctrl+N` | Open a new Explorer window |
| `Alt+D` / `Ctrl+L` / `F4` | Focus Address bar |
| `Ctrl+F` / `Ctrl+E` | Focus Search box (`Enter` searches subfolders; `Escape` clears and returns to File list) |
| `Alt+Left` / `Alt+Right` / `Alt+Up` / `Backspace` | Back / Forward / Up one folder |
| `Enter` | Open item (or unlock `.oxivault`) |
| `F2` | Inline rename (selects name stem without extension) |
| `F5` | Refresh folder |
| `Shift+F10` / `Apps` (`Menu`) | Open full classic context menu |
| `Alt+Enter` | Properties dialog |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` / `Ctrl+Shift+C` | Copy / Cut / Paste / Copy full paths |
| `Ctrl+A` / `Ctrl+Shift+N` | Select all / Create new folder |
| `Delete` / `Shift+Delete` | Recycle Bin / Permanent delete (with confirmation) |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo |
| `Ctrl+H` | Show / hide hidden files |

### Shell (`--shell`) & Preview (`--shell --preview`)
| Full Shell | Preview Mode | Action |
|---|---|---|
| `Win` / `Ctrl+Esc` | `Alt+Shift+S` (or `Ctrl+Alt+S`) | Open / close Start Menu |
| `Win+E` | `Alt+Shift+E` | Open OxiPlorer File Explorer |
| `Win+R` | `Alt+Shift+R` | Open Run dialog |
| `Win+D` / `Win+M` | — | Show / restore Desktop |
| `Win+T` / `Win+B` | `Alt+Shift+T` | Focus Taskbar (`Tab` moves between zones; `Left`/`Right` inside zone) |
| `Win+X` / Right-click Start | `Alt+Shift+X` | Quick Link menu |
| — | `Alt+Shift+Q` | Exit Preview Mode |

Inside the Start Menu: type to search, press `Down` to move into the app list, `Up` on the first app to return to Search, `Enter` to launch, `Shift+F10` / `Apps` for Pin/Run-as-Admin options, and `Escape` to close and return focus.

---

## Common CLI Commands

```powershell
oxiplorer.exe                         # Open File Explorer
oxiplorer.exe C:\Windows              # Open a specific folder
oxiplorer.exe /select,"C:\a\b.txt"    # Open folder and select a file
oxiplorer.exe --new-window --synthetic-1m
oxiplorer.exe --shell --preview       # Safe taskbar/Start preview
oxiplorer.exe --shell-status          # Check HKCU registration status
oxiplorer.exe --shell-install         # Register as per-user Windows shell
oxiplorer.exe --restore-windows-shell # Restore default Windows shell
oxiplorer.exe --set-default-explorer  # Handle folders/drives/Win+E
oxiplorer.exe --unset-default-explorer
oxiplorer.exe --check-update          # Check GitHub Releases for updates
oxiplorer.exe --version
oxiplorer.exe --help
```

---

## Project Layout

```text
oxiplorer (Cargo workspace)
├── crates/explorer-core   # 1M+ engine: EntryStore, sort/filter, selection, FS enum,
│                          # watcher, search, tabs, Undo/Redo, archives, vault, remote, updater
├── crates/explorer-win32  # Win32/COM/UIA wrappers: DPI, themes/High Contrast, UIA3 providers,
│                          # virtual ListView, TreeView, context menus, clipboard, HKCU switcher
├── crates/explorer-app    # oxiplorer.exe: Explorer, Settings, Desktop, Taskbar, Start Menu,
│                          # Run dialog, Quick Link, ShellSession, live UIA tests
├── installer/             # Inno Setup script (oxiplorer.iss)
└── .github/workflows/     # CI (ci.yml) and tagged Release workflow (release.yml)
```

---

## Build & Test from Source

Requires Rust `1.80+` on Windows 10/11 (`x86_64-pc-windows-msvc`).

```powershell
# Build release binary
cargo build --release

# Format check, strict Clippy, and workspace tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1 --skip stress_1m_virtual

# 1,000,000-entry virtual benchmark
cargo test -p explorer-core --release --test stress_1m -- --nocapture

# Build Windows installer (Inno Setup 6 or 7)
& "C:\Program Files\Inno Setup 7\ISCC.exe" installer\oxiplorer.iss
```

---

## License

MIT License — see [LICENSE](LICENSE). All code is a clean-room Rust implementation over public Windows SDK APIs and documented shell interop protocols.
