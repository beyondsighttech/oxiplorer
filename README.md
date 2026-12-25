# OxiPlorer

**A fast, screen-reader-first Windows File Explorer and Classic Start Menu companion written in Rust (`v0.2.1`).**

OxiPlorer (`oxiplorer.exe`) replaces **File Explorer** and optionally adds a **Classic Windows 7 / Windows 11 Start Menu** while keeping your stock **Windows Taskbar, `Alt+Tab`, `Win+B` Notification Area, hidden tray icons (`^`), Quick Settings, and Notifications 100% native**.

Built directly on Win32, ComCtl32 v6, COM, Shell, DWM, Windows Hello, and UI Automation APIs — no Electron, WebView, or XAML. Engineered to stay responsive with **1,000,000+ files** and work smoothly with **NVDA, JAWS, and Narrator**.

---

## Quick Start

### 1. Install (Recommended)
Download **`OxiPlorer-Setup-0.2.1.exe`** from [GitHub Releases](https://github.com/beyondsighttech/oxiplorer/releases) and run it (no admin required).

What Setup does:
- **Default File Explorer** (*optional, unchecked by default*): registers OxiPlorer for your user account, so folders, drives, and `Win+E` open in it. Uninstalling rolls this back.
- Cleans up any older `v0.1.0` / `v0.2.0` `Winlogon\Shell` override so Windows Taskbar, `Alt+Tab`, and `Win+B` stay native.
- **Start Menu companion** (*checked by default*): launches OxiPlorer's Classic Start Menu at sign-in via `HKCU\...\CurrentVersion\Run`.

### 2. Portable ZIP
Extract **`OxiPlorer-0.2.1-portable-x64.zip`** anywhere and run `oxiplorer.exe` (or `oxiplorer.exe --start-menu` for the Start Menu companion).

---

## Classic Windows 7 / Win 11 Start Menu Companion

OxiPlorer does **not** replace the Windows Taskbar or `explorer.exe`. That keeps `Alt+Tab` hold-and-cycle, `Win+B` Notification Area, the `Show hidden icons` chevron (`^`), multi-monitor taskbars, Quick Settings (`Win+A`), and Notifications (`Win+N`) 100% native.

- Press **`Win`** (bare tap) or **`Alt+Shift+S`** to open/close OxiPlorer's Start Menu above the Windows Taskbar.
- Every combo shortcut (`Win+E`, `Win+R`, `Win+B`, `Win+D`, `Win+L`, `Win+Tab`, `Win+A`, `Win+N`, `Win+V`, `Alt+Tab`) passes straight through to Windows untouched.
- Inside Start Menu, click **Classic Win 7 Style** or **Win 11 Style** to switch live anytime.
- Want Windows' default `Win` key back? Uncheck **"Open OxiPlorer Start Menu on Windows key"** in **Tools → OxiPlorer Settings...** (`Alt+Shift+S` still works).
- Press **`Alt+Shift+Q`** or run `oxiplorer.exe --stop-start-menu` to exit the companion cleanly.

---

## Roll Back Anytime

Uninstalling OxiPlorer automatically stops the companion and restores every per-user `HKCU` setting. Or run:

```powershell
oxiplorer.exe --uninstall-start-menu    # Disable Start Menu sign-in startup
oxiplorer.exe --unset-default-explorer  # Restore stock Windows File Explorer
oxiplorer.exe --restore-windows-shell   # Roll back everything (including legacy v0.1/v0.2 shells)
```

---

## Key Features

- **1,000,000+ File Engine**: Parallel natural sorting (`file2 < file10`, folders first), instant current-folder filtering (`ext:pdf`, `>5MB`, `kind:folder`, quoted phrases, `!exclude`), **`Enter` for parallel recursive subfolder search** (with junction/symlink loop protection), bitset selection, long-path (`\\?\`) support, and live watching.
- **Screen-Reader-First Accessibility**: Native Win32/ComCtl32 v6 controls, immediate focus on **File list**, UIA3 accessible names, O(1) `IGridProvider` on 1M virtual rows, live `UiaRaiseNotificationEvent` announcements, and automatic Windows **High Contrast** support.
- **Classic Full Right-Click Menus**: Native Windows `IContextMenu` extensions appear on the very first right-click or `Shift+F10` / `Menu` key — no *"Show more options"* detour.
- **Built-In Archives (no 7-Zip needed)**: Compress to `.zip` (optional AES-256 password), `.7z`, `.tar.zst`, `.tar.gz`, `.tar.xz`, `.tar.bz2`, `.tar`, or `.iso`. Extract `.zip`, `.7z`, `.rar`, `.iso`, `.tar.*`, and `.cab` with Zip-Slip, ADS, and reparse safety checks.
- **Existing `.oxivault` Unlock**: Existing `.oxivault` files remain unlockable via Windows Hello or password without overwriting existing files. (Creating new `.oxivault` files is intentionally not in the UI.)
- **Async FTP / FTPS / SFTP / WebDAV**: Open remote servers via **Tools → Connect FTP / SFTP / WebDAV Server...** or type `ftp://`, `ftps://`, `sftp://`, `dav://`, or `davs://` in the Address bar (`Alt+D`).
- **Command Search & Quick Access**: `Ctrl+Shift+P` searches and runs any Explorer command; reopen closed tabs from **File**; pin folders with `Ctrl+D`.
- **Verified Updates**: **Help → Check for Updates (GitHub)...** or `oxiplorer.exe --check-update` verifies installer size and SHA-256. Background checks are **off by default**.

---

## Keyboard Shortcuts

### File Explorer
| Shortcut | Action |
|---|---|
| `Tab` / `Shift+Tab` | Move between controls |
| `F6` / `Shift+F6` | Cycle panes (Tabs, Address bar, Search, Navigation pane, File list, Status bar) |
| `Alt+F / E / V / G / T / H` | Open File, Edit, View, Go, Tools, or Help menu |
| `Ctrl+Shift+P` | Command Search |
| `Ctrl+T` / `Ctrl+W` / `Ctrl+Shift+T` / `Ctrl+Tab` | New / Close / Reopen / Switch tabs |
| `Ctrl+N` | Open new Explorer window |
| `Alt+D` / `Ctrl+L` / `F4` | Focus Address bar |
| `Ctrl+F` / `Ctrl+E` | Filter current folder (`Enter` searches subfolders too; `Escape` clears) |
| `Alt+Left` / `Alt+Right` / `Alt+Up` / `Backspace` | Back / Forward / Up one folder |
| `Enter` | Open item (or unlock `.oxivault`), or open the folder selected in the Navigation pane |
| `F2` | Inline rename (selects name stem without extension) |
| `F5` | Refresh folder |
| `Shift+F10` / `Apps` (`Menu`) | Full classic context menu |
| `Alt+Enter` | Properties dialog |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` / `Ctrl+Shift+C` | Copy / Cut / Paste / Copy full paths |
| `Ctrl+A` / `Ctrl+Shift+N` | Select all / Create new folder |
| `Delete` / `Shift+Delete` | Recycle Bin / Permanent delete (with confirmation) |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo |
| `Escape` | While files are copied, moved, or deleted: stop the operation (asks first) |
| `Ctrl+H` | Show / hide hidden files |

### Start Menu Companion (`--start-menu`)
| Shortcut | Action |
|---|---|
| `Win` (bare tap, optional) / `Alt+Shift+S` | Open / close OxiPlorer Start Menu |
| `Down` / `Up` | Move between Search box and App list |
| `Enter` | Launch selected app or activate focused button |
| `Shift+F10` / `Apps` (`Menu`) | Open, Run as administrator, Open file location, Pin to or unpin from Start |
| `Escape` | Close Start Menu |
| `Alt+Shift+Q` | Exit Start Menu companion |

---

## CLI Commands

```powershell
oxiplorer.exe                         # Open File Explorer
oxiplorer.exe C:\Windows              # Open a specific folder
oxiplorer.exe /select,"C:\a\b.txt"    # Open folder and select a file
oxiplorer.exe --new-window --synthetic-1m
oxiplorer.exe --start-menu            # Run Start Menu companion
oxiplorer.exe --stop-start-menu       # Stop running Start Menu companion
oxiplorer.exe --install-start-menu    # Auto-launch Start Menu at sign-in
oxiplorer.exe --uninstall-start-menu  # Remove Start Menu auto-launch
oxiplorer.exe --set-default-explorer  # Handle folders, drives, and Win+E
oxiplorer.exe --unset-default-explorer
oxiplorer.exe --shell-status          # Check HKCU registration status
oxiplorer.exe --shell-uninstall       # Roll back legacy v0.1/v0.2 login shell
oxiplorer.exe --restore-windows-shell # Roll back everything & start explorer.exe
oxiplorer.exe --check-update          # Check GitHub Releases for updates
oxiplorer.exe --version
oxiplorer.exe --help
```

---

## Build & Test from Source

Requires Rust `1.80+` on Windows 10/11 (`x86_64-pc-windows-msvc`).

```powershell
cargo build --release
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1 --skip stress_1m_virtual
cargo test -p explorer-core --release --test stress_1m -- --nocapture
& "C:\Program Files\Inno Setup 7\ISCC.exe" installer\oxiplorer.iss
```

---

## License

MIT License — see [LICENSE](LICENSE). All code is a clean-room Rust implementation over public Windows SDK APIs and documented shell interop protocols.
