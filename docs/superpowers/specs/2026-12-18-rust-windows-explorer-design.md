# Rust Windows Explorer (`rexplorer`) — Design Specification

**Date:** 2026-12-18
**Workspace:** `D:\aakash\explorer`
**Target OS:** Windows 10 (21H2+) & Windows 11 (x86_64 MSVC)

---

## 1. Intent & Why

Stock Windows 11 `explorer.exe` has three major pain points for power users and screen-reader users:

1. **Massive-directory hangs:** Opening, scrolling, selecting, or sorting folders containing 100,000–1,000,000+ files freezes the UI thread, burns excessive RAM, and blocks shell responsiveness.
2. **Screen-reader lag (NVDA/JAWS/Narrator):** Windows 11's XAML/WinUI 3 File Explorer adds noticeable UI Automation latency on large lists, inconsistent focus recovery, and cluttered navigation chrome.
3. **Two-stage context menus:** Windows 11 hides classic shell extensions and common actions behind "Show more options".

`rexplorer` is a ground-up Rust rewrite of the Windows shell (`explorer.exe` replacement) combining a familiar **Windows 11 + Classic Menus** experience, **O(1) virtualized 1,000,000+ file handling**, and **native Win32/UIA screen-reader-first accessibility**, shipped as a clean, thoroughly tested GitHub-ready repository.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **Zero-hang 1,000,000+ file engine:** Non-blocking streaming directory enumeration, compact memory footprint (~80–120 MB for 1M entries), O(1) virtualized UI list rendering, parallel off-thread sorting/filtering, O(N/64) bitset selection (`Ctrl+A` in <1 ms), and lazy viewport-only icon resolution.
- **Screen-reader-first accessibility (NVDA/JAWS/Narrator):** Real Win32 controls (`SysListView32` in `LVS_OWNERDATA` virtual mode, `SysTreeView32`, native Edit/Tab/Toolbar/StatusBar/Dialogs), explicit accessible names and keyboard landmarks (`F6` / `Shift+F6` pane cycling), `UiaRaiseNotificationEvent` live announcements for async state changes, Windows High Contrast respect, and 100% keyboard-operable workflows.
- **Full File Explorer feature set:** Multi-tab & multi-window browsing, Navigation Tree (Quick Access/Pinned, Known Folders, This PC/Drives, Recycle Bin, Network mapped drives & saved UNC shortcuts), breadcrumb + editable autocomplete address bar, Back/Forward/Up history, Details/List/Icons views (using fast system icons + async `.exe`/`.ico`/`.lnk`/`.cur` icons), sortable columns with Windows natural sorting, instant filter + cancelable recursive parallel search, real Windows clipboard (`CF_HDROP` + `Preferred DropEffect`) and OLE Drag & Drop, async Copy/Move/Rename/Delete/Recycle/Undo-Redo, ZIP extract/compress, live directory watcher (`ReadDirectoryChangesW`), native **classic full right-click context menus** (`IContextMenu` immediately), native Properties (`Alt+Enter`), `explorer.exe`-compatible `/select,<path>` CLI support, and opt-in per-user default folder handler registration (`set-default-explorer` / `unset-default-explorer`).
- **Full Windows Shell replacement (`--shell` mode):**
  - **Logon bootstrap:** Executes standard Windows startup items (`HKLM`/`HKCU\...\Run`, `RunOnce`, `WOW6432Node\...\Run`, User & Common `Startup` folders, respecting `StartupApproved` flags) with a once-per-logon-session guard so NVDA and tray utilities auto-start cleanly at sign-in without double-launching on shell restart, and signals logon shell-ready events (`ShellReadyEvent` / `Local\ShellStartupEvent`).
  - **Desktop surface:** Multi-monitor wallpaper rendering (`EnumDisplayMonitors`, `WM_DISPLAYCHANGE`) + auto-arranged virtualized Desktop file view (`%USERPROFILE%\Desktop` + `%PUBLIC%\Desktop` via `SysListView32` `LVS_OWNERDATA`), classic context menu, `Win+D` / `Win+M`.
  - **Taskbar (`Shell_TrayWnd`):** Primary-monitor bottom taskbar reserving screen work area directly via `SPI_SETWORKAREA` and hosting an AppBar server (`WM_COPYDATA` `dwData == 0`) so docked tools like Windows Magnifier share the work area cleanly. Includes Start button, Search/Run trigger, Pinned apps, live top-level window buttons (including UWP `ApplicationFrameWindow` unwrapping & `DWMWA_CLOAKED` filtering), System Tray, OS status indicators, Clock/Date, Show Desktop, and `Win+T` keyboard navigation.
  - **System Tray (`TrayNotifyWnd`):** Receives `WM_COPYDATA` (`NOTIFYICONDATAW` `NIM_ADD`/`NIM_MODIFY`/`NIM_DELETE`/`NIM_SETVERSION`/`NIM_SETFOCUS`) so third-party apps (especially NVDA) register tray icons, show tooltips, receive click/context callbacks, and are keyboard-accessible via `Win+B`. Also includes built-in live accessible OS status buttons for **Volume** (with mute toggle), **Network/Wi-Fi**, **Battery**, and **Keyboard Layout/IME** invoking native Windows controls/`ms-settings:` on activation.
  - **Start Menu (`Win` / `Ctrl+Esc`):** Win 11 + Classic hybrid popup with immediate search focus indexing both Win32 `.lnk`/`.exe` shortcuts and **UWP/MSIX packaged apps** (`FOLDERID_AppsFolder` / AUMID launched via `IApplicationActivationManager`), Pinned apps, All Apps list, and Power actions (Lock, Sign Out, Sleep, Restart, Shutdown).
  - **Shell utilities:** Accessible `Win+R` Run dialog with MRU history, `Win+X` Quick Link power-user menu, global shell hotkeys (`Win+E/R/D/M/T/B/X` + `SetTaskmanWindow` `HSHELL_TASKMAN` for solo `Win` / `Ctrl+Esc` even over elevated windows).
  - **Safe shell switching & preview mode:** Side-by-side preview mode (`--shell --preview`) without colliding with Windows `explorer.exe`, plus safe per-user HKCU shell switcher (`shell-install` / `shell-uninstall` / `shell-status` / `--restore-windows-shell`) with auto-generated one-click rollback script.
- **Comprehensive automated verification:** Unit tests, real-filesystem integration tests, 1,000,000-entry stress/latency tests, live Win32 UI Automation (`IUIAutomation`) accessibility tests, and GitHub Actions CI.

### Non-Goals
- Re-implementing Windows OS/UWP system components: Settings app (`ms-settings:`), Control Panel applets, UAC prompts, Lock Screen (`Win+L`), kernel `Alt+Tab` / `Win+Tab` DWM switchers, Windows Toast Notification Broker, or cloud-sync filter drivers (we invoke Windows native dialogs/settings where appropriate and display cloud/reparse attributes).
- Modifying or replacing `C:\Windows\explorer.exe` on disk (Windows File Protection / TrustedInstaller); shell replacement uses the official per-user `Winlogon\Shell` registry entry.
- Hosting arbitrary third-party `IShellView` namespace extensions inside the list view (MTP phones, virtual Control Panel folders); standard filesystem paths, UNC shares, mapped drives, This PC, Quick Access, Recycle Bin, and Search results render natively.
- Multi-monitor secondary taskbars (`Shell_SecondaryTrayWnd`), free spatial drag-to-position Desktop icon coordinates, and photo/video media thumbnail generation in Icons view (all explicitly deferred from v1).
- Legacy/slow LAN WS-Discovery network scanning (Network shows mapped drives + saved UNC shortcuts + supports direct `\\server\share` navigation).
- Controlling elevated (Administrator) windows across Windows UIPI (minimize/close via Taskbar or `Win+D` requires EV code-signed `uiAccess="true"` or a privileged service, which is out of scope; activating/focusing elevated windows and `Win`/`Ctrl+Esc` Start Menu still work).
- Cross-platform (Linux/macOS) support; Windows-only native APIs by design.

### Anti-Goals (Failure Conditions)
- Any UI-thread stall during directory loading, sorting, filtering, icon extraction, or file copying.
- Screen reader announcing unlabeled controls, dropping focus on folder refresh/sort/tab switch, or hanging on 1M-row views.
- Memory blowup (>300 MB for 1M entries) or GDI/COM handle leaks across repeated navigations.
- Risky shell installation that can strand the user without a working Windows shell or leave NVDA/startup apps unlaunched at sign-in.

---

## 3. Approaches Considered

| Approach | Summary | Trade-offs |
|---|---|---|
| **A. Pure Native Win32 (`windows` crate) + Modular Rust Engine (Chosen)** | Safe multi-threaded Rust core driving real Win32 controls (`SysListView32` `LVS_OWNERDATA`, `SysTreeView32`, native chrome) + Win11 DWM Mica/dark-mode/rounded-corners + real shell HWNDs (`Shell_TrayWnd`, Desktop, Start, `IContextMenu`). | Best-in-class NVDA/UIA performance, O(1) UI memory at 1M+ rows, ~15–30 MB idle RAM, direct tray/shell/context-menu interop. Visuals use Win11 DWM + clean custom tabs/toolbar rather than XAML Fluent animations; requires disciplined `unsafe` FFI wrappers. |
| **B. WinUI 3 (Windows App SDK) + Rust Core** | Same Rust core with WinUI 3 XAML for Explorer/Start Menu, dropping to Win32 for Desktop/Taskbar/Tray/Context Menus. | Pixel-exact Fluent animations, but heavier RAM/startup, fragile Rust-to-WinUI glue/runtime deployment, and XAML UIA virtualization is the root cause of NVDA lag in stock Win 11 Explorer. |
| **C. Custom GPU Rust UI (`egui`/`iced`) + AccessKit + Win32 Shell** | GPU-rendered UI with AccessKit bridging to UIA, plus Win32 HWNDs for shell hosting. | AccessKit lacks mature virtualized 1M-row table semantics for NVDA, misses native High Contrast/IME fidelity, doesn't match Windows Explorer UX, and still requires Win32 shell code. |

*(WebView2/Tauri was disqualified early: Chromium multi-process memory overhead and DOM/UIA scaling directly violate lightweight boot-shell and 1M-row NVDA responsiveness goals.)*

**Selected Approach:** **Approach A — Pure Native Win32 + Modular Rust Core Engine** (chosen by user).

---

## 4. Architecture & Workspace Layout

```
D:\aakash\explorer\
├── Cargo.toml                  # Workspace manifest (edition 2021, MSRV 1.80+)
├── .gitignore
├── LICENSE                     # MIT (architect call)
├── README.md
├── .github/workflows/ci.yml    # windows-latest: fmt, clippy, test, build
├── docs/superpowers/specs/     # Design specification
└── crates/
    ├── explorer-core/          # Core engine: SoA arena, fast enum, sort/filter, watcher, search, ops, undo, recycle, archive, config, shell state models (incl. StartupApproved parser, AUMID/Win32 app index, AppBar layout math, TrayModel)
    ├── explorer-win32/         # Isolated safe wrappers: Win32 windowing, DWM/theme, virtual ListView, TreeView, IconCache, IContextMenu, CF_HDROP, IFileOperation, UIA notifications, AppsFolder/UWP activation, OS tray sensors (Core Audio/Power/Net/IME), Shell_TrayWnd/AppBar server/Hotkeys/Logon runner/Winlogon+Folder switcher
    └── explorer-app/           # Binary `rexplorer.exe`: CLI modes, Explorer window, Desktop, Taskbar, Tray, Start Menu, Run dialog, Win+X menu, embedded Win32 manifest (ComCtl32 v6 + PerMonitorV2 + longPathAware)
```

### Key Design Decisions (User-Decided vs. Architect Calls)

**User-decided:**
- Full Windows `explorer.exe` shell replacement (File Explorer + Desktop + Taskbar + System Tray + Start Menu + shell tools).
- **Win 11 + Classic Menus** UI style: tabbed Win 11 light/dark styling with immediate full classic right-click context menus.
- Architecture: Pure Native Win32 + Rust Engine.
- Workspace location: `D:\aakash\explorer`, initialized with `git init`, tested thoroughly, ready to publish to GitHub.
- Opt-in system-wide default folder handler (`set-default-explorer` / `unset-default-explorer` + `/select,<path>`) with per-user `HKCU\Software\Classes` registration, rollback, and virtual CLSID (`::{...}`) fallback.
- Primary-monitor taskbar only in v1, with multi-monitor wallpaper rendering.
- Auto-arranged virtual Desktop (`LVS_OWNERDATA`), no free drag-to-position X/Y icon coordinates.
- Icons view uses fast system file-type icons + async `.exe`/`.ico`/`.lnk`/`.cur` icons only (no media thumbnails in v1).

**Architect calls (documented here for user verification):**
1. **Binary name `rexplorer.exe`:** Avoids collision with `C:\Windows\explorer.exe`, `taskkill /im explorer.exe`, and AV heuristics; enables safe side-by-side runs and clean HKCU shell switching.
2. **Per-user HKCU registration only:** `shell-install` writes `HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell` and `set-default-explorer` writes `HKCU\Software\Classes\Folder`/`Directory`/`Drive` (never `HKLM`), generating `%LOCALAPPDATA%\rust-explorer\restore-windows-explorer.bat` + `.reg` for one-click recovery, plus `rexplorer --restore-windows-shell`.
3. **Logon bootstrap in `--shell` mode:** Runs `HKLM`/`HKCU\...\Run`, `RunOnce`, `WOW6432Node\...\Run`, and User/Common `Startup` folders (respecting `StartupApproved` flags) guarded by a logon-session-scoped kernel event so restarting `rexplorer` never double-launches apps, and signals `ShellReadyEvent` / `Local\ShellStartupEvent` so Windows sign-in does not stall and NVDA auto-starts reliably.
4. **UWP / MSIX app support:** Start Menu indexes both `Start Menu\Programs` `.lnk`/`.exe` files and `FOLDERID_AppsFolder` packaged apps (AUMIDs), launches UWP apps via `IApplicationActivationManager::ActivateApplication`, and Taskbar unwraps `ApplicationFrameWindow` and filters `DWMWA_CLOAKED` windows.
5. **Built-in OS Tray indicators:** System Tray includes live accessible status buttons for Volume (Core Audio `IAudioEndpointVolume` + mute toggle), Network/Wi-Fi (`INetworkListManager`/WLAN), Battery (`GetSystemPowerStatus`/`WM_POWERBROADCAST`), and Keyboard Layout/IME (`GetKeyboardLayout`), invoking native `sndvol.exe` / `ms-settings:` on activation.
6. **`Shell_TrayWnd` AppBar server:** Taskbar sets its own work area directly via `SPI_SETWORKAREA` (avoiding `SHAppBarMessage` self-send) and handles `WM_COPYDATA` (`dwData == 0`: `ABM_GETTASKBARPOS`, `ABM_GETSTATE`, `ABM_NEW`, `ABM_QUERYPOS`, `ABM_SETPOS`, `ABM_REMOVE`, `ABN_POSCHANGED` + dead-client cleanup) so docked tools such as Windows Magnifier interoperate properly.
7. **Network pane & Pin storage:** Network pane lists mapped network drives + saved UNC shortcuts + supports direct `\\server\share` navigation with interactive auth prompts (`WNetUseConnectionW`), skipping WS-Discovery LAN scans. Quick Access, Start, and Taskbar pins live cleanly in `config.json` (seeded once from Windows Known Folders and existing `User Pinned\TaskBar` shortcuts, avoiding undocumented `start2.bin` / `AutomaticDestinations` binary formats).
8. **UIPI / Medium-integrity security boundary:** Runs unsigned at standard Medium integrity (no EV code-signed `uiAccess="true"` or privileged service); Taskbar can activate/focus elevated windows and `SetTaskmanWindow` (`HSHELL_TASKMAN`) ensures solo `Win`/`Ctrl+Esc` still opens Start over elevated windows, while minimizing/closing elevated windows respects Windows UIPI.
9. **Single-instance IPC:** Launching `rexplorer.exe <path>` while an instance is running opens a new tab in the active Explorer window over a local named pipe (`\\.\pipe\rexplorer-<user-sid>`), unless `--new-window` is passed.
10. **Live screen-reader feedback via `UiaRaiseNotificationEvent`:** Uses Windows 10/11's native UIA notification event on the active window HWND so NVDA/JAWS/Narrator announce async events politely without stealing focus.
11. **1,000,000-entry testing split & CI:** Default `cargo test` runs deterministic synthetic 1M-entry engine + virtual-provider latency/memory tests (~1–3s), real-filesystem tests (up to 10k real files), and live `IUIAutomation` accessibility tests; creating 1,000,000 real files on NTFS is an explicit `#[ignore]` test (`cargo test -- --ignored`). Ships with MIT license and GitHub Actions CI on `windows-latest`.

---

## 5. High-Performance 1,000,000+ File Engine (`explorer-core`)

### 5.1 Compact Memory Layout (`EntryStore`)
Allocating 1,000,000 Rust `String`/`PathBuf` objects costs ~150–300 MB in allocator overhead alone and hurts cache locality. Instead, `EntryStore` uses a **Structure-of-Arrays (SoA) + String Arena** design:
- `name_utf8: Vec<u8>` (contiguous byte arena) with ASCII-fast-path case folding for sorting/filtering.
- `entries: Vec<FileMeta>` where `FileMeta` is compact (~40 bytes, `Copy`):
  - `name_offset: u32`, `name_len: u16`, `ext_offset: u16` (relative offset of extension inside name for O(1) extension lookup without re-scanning)
  - `size: u64`
  - `modified_ft: u64` (raw Windows `FILETIME` — zero parsing during enumeration; formatted lazily only for visible rows)
  - `created_ft: u64`
  - `attributes: u32` (Win32 `FILE_ATTRIBUTE_*` flags: directory, hidden, system, readonly, reparse, offline/cloud)
  - `flags: u16` (pinned/dir/symlink/hidden quick bitmask)
- **Memory budget:** ~40 bytes struct + ~32 bytes average filename = **~72 MB for 1,000,000 files**, with ~2 heap allocations total instead of 2,000,000+.

### 5.2 Streaming Non-Blocking Enumeration (`fs_enum`)
- Uses `FindFirstFileExW` with `FindExInfoBasic` (skips costly 8.3 short-name lookups) and `FIND_FIRST_EX_LARGE_FETCH` (large kernel directory buffer — dramatically faster on NTFS/SMB), or optional `NtQueryDirectoryFile` (`FileDirectoryInformation` with 256 KB buffer) behind a safe iterator abstraction, supporting long paths (`\\?\` + `<longPathAware>true</longPathAware>`).
- Runs on a dedicated background worker pool with an `AtomicU64` **generation token**: switching folders increments the generation and cancels any in-flight scan immediately.
- Streams batches (first batch of 512 entries posted within milliseconds so the UI shows items immediately; subsequent batches of 8,192 entries) via a bounded channel + `PostMessageW(hwnd, WM_APP_ENUM_BATCH, ...)`.
- Virtual `SysListView32` updates item count with `LVM_SETITEMCOUNT(count, LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL)` so scrolling and focus are never disrupted while the rest of the 1,000,000 items stream in.
- Once streaming completes, an off-thread `rayon` sort runs on a `Vec<u32>` index table and swaps atomically onto the UI thread while preserving the focused/selected entry identity.

### 5.3 Virtualized View, Natural Sorting & Filtering (`DirectoryView`)
- `visible_indices: Vec<u32>` maps visible virtual list row `0..M` to `EntryStore` index (only 4 MB for 1M items).
- **Windows-compatible natural sort:** Pure-Rust natural comparator (ASCII case-insensitive fast path, full Unicode fallback, numeric digit-run comparison so `file2.txt` < `file10.txt`), folders grouped first (configurable). Runs in parallel via `rayon::par_sort_unstable_by` off the UI thread.
- **Instant filtering (`Ctrl+F`):** Filters `EntryStore` in parallel across chunks (substring, glob `*`/`?`, `ext:pdf`, `>10MB` size filters) and posts the new `visible_indices` without re-reading disk.
- **Type-ahead prefix jump (`LVN_ODFINDITEMW`):** O(log N) binary search when sorted by Name ascending; fast early-exit linear scan otherwise — pressing `r` `e` `a` jumps instantly in 1M rows.
- **Selection bitset (`SelectionSet`):** `Vec<u64>` (~125 KB for 1M items) supporting O(1) check/set, O(N/64) `Ctrl+A` select-all / clear / invert, plus cached selected count and lazy background selected-bytes calculation.

### 5.4 Lazy Formatting & Viewport-Only Icon Cache
- File sizes (`1.42 MB`), localized timestamps, and file type descriptions are formatted **only for visible rows** inside `LVN_GETDISPINFOW` (roughly 20–50 rows at a time), using thread-local reusable UTF-16 scratch buffers — zero allocations per paint.
- `IconCache` binds to the shared Windows system image lists (`SHGetImageList` for Small/Large/ExtraLarge) and caches system icon indices (`SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES`) by file extension in a fast `HashMap` (O(1) with zero disk I/O for 99% of files). Per-file unique icons (`.exe`, `.ico`, `.lnk`, `.cur`) resolve asynchronously on a low-priority worker strictly for the currently visible viewport range (`LVN_ODCACHEHINT`) and invalidate only those visible rows when ready.

### 5.5 Live Watcher, Search, File Operations, Recycle Bin & Archives
- **Live watcher (`ReadDirectoryChangesW`):** Monitors active tab directory asynchronously; debounces bursts (150 ms) into incremental store updates (add/remove/rename/metadata update) and gracefully triggers a background refresh if the kernel buffer overflows.
- **Recursive Search:** Parallel directory walker (`crossbeam` / `rayon` with junction-loop protection, hidden/system toggle, cancelable generation token) streaming hits directly into a virtual `EntryStore` displaying full relative paths.
- **File Operations & Undo:** `FileOpBackend` trait:
  - Production: `WindowsShellOpBackend` using `IFileOperation` + `IFileOperationProgressSink` on a background STA worker (native Windows progress, overwrite/merge conflict dialogs, UAC elevation prompts, Recycle Bin integration, shell change notifications, and post-op item capture for Undo).
  - Headless/Tests: `StdFsOpBackend` for deterministic, fast automated tests without modal dialogs.
  - `UndoStack` (`Ctrl+Z` / `Ctrl+Y`) records reversible operations (rename, move, create folder/file, copy cleanup, Recycle Bin restore).
- **Clipboard & Drag-and-Drop:** Real `CF_HDROP` + `Preferred DropEffect` (`DROPEFFECT_COPY` / `DROPEFFECT_MOVE`), plus `Ctrl+Shift+C` Copy Path(s). Full `IDropTarget` / `IDropSource` on the list view, nav tree, tab strip, and desktop.
- **Recycle Bin (`recycle`):** Reads `$Recycle.Bin\<SID>\$I*` binary metadata files across mounted local volumes (both Vista/Win7 v1 and Win10/11 v2 header formats) to show Original Path, Deletion Date, and Size inside a virtual Recycle Bin view, supporting Restore Selected and Empty Recycle Bin.
- **Network (`nav`):** Lists currently mapped network drives (`WNetGetConnectionW`) and saved/pinned UNC shortcuts in `config.json`, while supporting direct `\\server\share` navigation in the address bar with interactive SMB authentication (`WNetUseConnectionW` `CONNECT_INTERACTIVE`) when credentials are required.
- **ZIP Archives (`archive`):** Fast streaming compress ("Compress to ZIP") and extract ("Extract Here" / "Extract to folder...") executed off the UI thread with progress + UIA completion announcement.

---

## 6. Screen-Reader Accessibility Design (NVDA / JAWS / Narrator)

Accessibility is a core architectural invariant, not an afterthought:

1. **Real Win32 Standard Controls (ComCtl32 v6):**
   - File list: `SysListView32` with `LVS_OWNERDATA | LVS_REPORT | LVS_SHOWSELALWAYS` and `LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_INFOTIP`. Native MSAA/UIA provider automatically exposes item name, columns (Size, Date Modified, Type), selection state, "X of 1,000,000" position, and inline rename edits with zero virtualization bugs.
   - Navigation pane: `SysTreeView32` with native expand/collapse (`Right`/`Left`), level announcement, and lazy child loading.
   - Editable address bar, search box, Run dialog, tab bar, toolbar, and status bar: native Win32 controls (or explicit MSAA/UIA-annotated custom chrome where Win 11 tab styling is drawn) with clear accessible names (`"Address bar"`, `"Search current folder"`, `"Navigation pane"`, `"File list"`, `"Tabs"`, `"Status bar"`).
2. **Exact Familiar Keyboard Map:**
   - Pane cycling: `F6` / `Shift+F6` cycles deterministically: Tab bar → Address bar → Search box → Navigation tree → File list → Status bar.
   - Explorer shortcuts: `Alt+Left`/`Right`/`Up`, `Backspace`, `Alt+D`/`Ctrl+L`/`F4` (address bar), `Ctrl+F`/`Ctrl+E` (search), `Ctrl+T`/`Ctrl+W`/`Ctrl+Tab`/`Ctrl+Shift+Tab`/`Ctrl+1..9` (tabs), `Ctrl+N` (new window), `F2` (inline rename selecting stem), `F5` (refresh), `Delete` / `Shift+Delete`, `Ctrl+C`/`X`/`V`/`Z`/`Y`/`A`, `Ctrl+Shift+N` (new folder), `Ctrl+Shift+C` (copy path), `Alt+Enter` (properties), `Shift+F10` / `Apps` key (immediate classic context menu), `Ctrl+H` (toggle hidden files).
   - Shell shortcuts: `Win` / `Ctrl+Esc` (Start Menu), `Win+E` (Explorer), `Win+R` (Run), `Win+D` (Show Desktop), `Win+M` (Minimize all), `Win+T` (Taskbar focus), `Win+B` (System Tray focus), `Win+X` (Quick Link menu).
3. **Focus Integrity:**
   - Never steal focus when background enumeration finishes, a watcher update arrives, or a background icon resolves.
   - Preserve focused item identity across re-sorts and refreshes (falling back to nearest valid index if the focused file was deleted).
   - On folder open, focus lands cleanly on the File List (row 0 with `LVIS_FOCUSED` so NVDA immediately speaks the first item on arrival, or announces `"Empty folder"` when 0 items).
   - When invoked with `/select,<path>`, navigates to the parent folder, focuses and selects the target entry, scrolls it into view, and announces it once loaded.
4. **Live Announcements (`UiaRaiseNotificationEvent`):**
   - Fires non-intrusive polite notifications via `UiaRaiseNotificationEvent` for: directory load progress (>500 ms scans) & completion (`"Downloads, 1,000,000 items"`), filter result counts (`"42 matching items"`), sort order changes (`"Sorted by Date modified, descending"`), tab switches (`"Tab 2 of 3, Projects"`), clipboard actions (`"Copied 3 items"`), and file operation completion/errors.
5. **High Contrast & Theme Respect:**
   - Checks `SPI_GETHIGHCONTRAST` (`HCF_HIGHCONTRASTON`). When active, disables custom Win 11 dark/light overrides and Mica backdrops and strictly honors system `GetSysColor` / High Contrast palette.

---

## 7. Full Windows Shell Components (`--shell` Mode)

### 7.1 Process, CLI & Shell-Switcher Model
- `rexplorer.exe [path] [--new-window] [/select,<path>]` — Standalone / single-instance File Explorer window. Supports `explorer.exe`-compatible `/select,<path>` (and `/e,`) so external apps can reveal files directly. Virtual Windows CLSID paths (`::{...}`) gracefully delegate to `C:\Windows\explorer.exe`.
- `rexplorer.exe --shell` — Full shell session: runs logon bootstrap (once per logon session), initializes Desktop, Taskbar (`Shell_TrayWnd`), AppBar server, System Tray (`TrayNotifyWnd`), OS indicators, Start Menu, Run dialog, global hotkeys (`RegisterHotKey` + `SetTaskmanWindow`), and hosts File Explorer windows (in-process or warm child process for crash isolation) so `Win+E` opens in <30 ms.
- `rexplorer.exe --shell --preview` — Safe side-by-side preview mode: uses `RexplorerPreview_*` window classes instead of `Shell_TrayWnd` / `Progman`, skips logon startup execution, skips `SPI_SETWORKAREA` override, and skips conflicting global `Win+*` hotkeys so the user can test Desktop/Taskbar/Start Menu safely while Windows `explorer.exe` is running.
- `rexplorer.exe shell-install | shell-uninstall | shell-status | --restore-windows-shell` — Manages per-user `HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell`, writes a recovery script (`%LOCALAPPDATA%\rust-explorer\restore-windows-explorer.bat` + `.reg`), and provides instant fallback to `C:\Windows\explorer.exe`.
- `rexplorer.exe set-default-explorer | unset-default-explorer` — Opt-in per-user registration under `HKCU\Software\Classes\Folder`, `Directory`, and `Drive` (also included in the recovery rollback script) so external apps' "Open Folder" / "Show in Folder" actions open in `rexplorer.exe`, while virtual CLSIDs fall back safely to Windows.

### 7.2 Logon Startup Bootstrap (`--shell` Mode)
- Creates/checks a logon-session-scoped named kernel event (`Local\RexplorerStartupCompleted`) so restarting `rexplorer --shell` mid-session never re-launches startup applications.
- On initial logon run, executes enabled entries from:
  - `HKLM\Software\Microsoft\Windows\CurrentVersion\Run` and `RunOnce`
  - `HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run`
  - `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` and `RunOnce`
  - `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup` and `%ProgramData%\Microsoft\Windows\Start Menu\Programs\Startup`
- Respects Windows' `StartupApproved\Run`, `StartupApproved\Run32`, and `StartupApproved\StartupFolder` disabled binary flags (first byte odd = disabled).
- Signals Windows logon shell-readiness events (`ShellReadyEvent` / `Local\ShellStartupEvent`) on shell initialization so Windows logon completes promptly.

### 7.3 Desktop Surface
- Borderless desktop host behind all normal windows (`HWND_BOTTOM`, `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`, registered via `SetShellWindow` when not in `--preview`).
- Renders user wallpaper across all connected monitors (`EnumDisplayMonitors`, `SPI_GETDESKWALLPAPER` + style from `HKCU\Control Panel\Desktop`: Fill/Fit/Stretch/Tile/Center/Span + solid color fallback, refreshing on `WM_DISPLAYCHANGE` and `WM_SETTINGCHANGE`).
- Hosts a transparent-background, auto-arranged virtual `SysListView32` (`LVS_OWNERDATA | LVS_ICON` or `LVS_REPORT` accessible view) on the primary monitor's work area merging `%USERPROFILE%\Desktop` and `%PUBLIC%\Desktop`, backed by the same `explorer-core` engine + live watcher + classic shell context menu.
- `Win+D` toggles minimizing/restoring normal windows and focusing the Desktop list view.

### 7.4 Taskbar (`Shell_TrayWnd`), AppBar Server & System Tray (`TrayNotifyWnd`)
- **Taskbar (`Shell_TrayWnd`):** Registered with class `Shell_TrayWnd` (in `--shell` mode) and docked at the bottom of the primary monitor by directly calling `SystemParametersInfoW(SPI_SETWORKAREA, ...)`.
  - **AppBar server (`WM_COPYDATA`, `dwData == 0`):** Answers `ABM_GETTASKBARPOS` / `ABM_GETSTATE` and arbitrates third-party AppBar registrations (`ABM_NEW`, `ABM_QUERYPOS`, `ABM_SETPOS`, `ABM_REMOVE`, `ABN_POSCHANGED`, dead-HWND reclamation) so docked accessibility tools like Windows Magnifier share screen edges cleanly.
  - **Layout (Win 11 + Classic):** Start button, Search/Run trigger, Pinned apps (from `config.json`), Running application window buttons (tracked via `RegisterShellHookWindow` + initial `EnumWindows` snapshot; handles `HSHELL_WINDOWCREATED`, `HSHELL_WINDOWDESTROYED`, `HSHELL_WINDOWACTIVATED`, `HSHELL_REDRAW`, `HSHELL_FLASH`, unwraps `ApplicationFrameWindow`, and filters `DWMWA_CLOAKED` / other-virtual-desktop windows), System Tray area, OS status indicators, Clock/Date button, Show Desktop button.
  - **Keyboard access:** `Win+T` focuses taskbar strip, Left/Right moves across buttons, `Enter`/`Space` activates or toggles minimize, `Shift+F10` opens window menu (Restore/Minimize/Maximize/Close/Pin).
- **System Tray (`TrayNotifyWnd` child of `Shell_TrayWnd`):**
  - Broadcasts `RegisterWindowMessageW("TaskbarCreated")` on startup so running apps (including NVDA) register their tray icons automatically.
  - Receives `WM_COPYDATA` (`dwData == 1` `SHELLTRAYDATA` on `Shell_TrayWnd`, plus `dwData == 3` `Shell_NotifyIconGetRect`), decoding the canonical Windows wire `NOTIFYICONDATAW` payload (`NIM_ADD`, `NIM_MODIFY`, `NIM_DELETE`, `NIM_SETVERSION`, `NIM_SETFOCUS`).
  - Renders tray icons as accessible buttons with tooltip text (`szTip`) as accessible `Name`, forwards `uCallbackMessage` (`WM_LBUTTONDOWN`/`UP`, `WM_RBUTTONDOWN`/`UP`, `WM_LBUTTONDBLCLK`, `WM_CONTEXTMENU`, `NIN_SELECT`, `NIN_KEYSELECT`) back to the owning app HWND, and supports `Win+B` keyboard navigation + `Enter`/`Space`/`Shift+F10`.
- **Built-in OS Status Indicators (accessible under `Win+B`):**
  - **Volume:** Core Audio (`IMMDeviceEnumerator` + `IAudioEndpointVolume` + live `IAudioEndpointVolumeCallback`), accessible name `"Speakers: 65%"` / `"Speakers: Muted"`, `Space`/`Enter` opens `sndvol.exe` or `ms-settings:sound`, `M` / context menu toggles mute.
  - **Network/Wi-Fi:** `INetworkListManager` / WLAN status, accessible name `"Network: Connected"` / `"No internet access"`, opens `ms-settings:network`.
  - **Battery (shown when battery present):** `GetSystemPowerStatus` + `WM_POWERBROADCAST`, accessible name `"Battery: 82%, plugged in"`, opens `ms-settings:batterysaver`.
  - **Keyboard Layout/IME:** `GetKeyboardLayout` + `WM_INPUTLANGCHANGE`, accessible name `"Keyboard: English (US)"`, switches or opens `ms-settings:regionlanguage`.

### 7.5 Start Menu, Run Dialog & Quick Link (`Win+X`)
- **Start Menu (`Win` / `Ctrl+Esc` via `SetTaskmanWindow` `HSHELL_TASKMAN`):** Win 11-styled popup anchored above the taskbar with immediate focus on the Search input (`Edit` control):
  - Indexes both Win32 `.lnk`/`.exe` entries from `%ProgramData%\Microsoft\Windows\Start Menu\Programs` + `%APPDATA%\Microsoft\Windows\Start Menu\Programs` AND **UWP/MSIX packaged apps** from `FOLDERID_AppsFolder` (`PKEY_AppUserModel_ID`), refreshed via `ReadDirectoryChangesW` / on demand.
  - Launches Win32 apps via `ShellExecuteExW` and UWP/MSIX apps via `IApplicationActivationManager::ActivateApplication`.
  - Instant fuzzy/prefix search as you type; `Down` moves into results list; `Enter` launches; `Shift+F10` offers Open / Run as Administrator (Win32) / Open File Location (Win32) / Pin to Start / Pin to Taskbar.
  - Pinned section (`config.json`) + All Apps list + Power menu (`Lock`, `Sign Out`, `Sleep`, `Restart`, `Shutdown` with confirmation for destructive power actions).
- **Run Dialog (`Win+R`):** Native dialog with ComboBox MRU history (`config.json`), Browse button (`GetOpenFileNameW`), "Run as administrator" checkbox (`runas` verb), `Enter` to execute, `Escape` to cancel.
- **Quick Link Menu (`Win+X`):** Classic accessible popup menu with accelerator keys: Terminal / PowerShell, Task Manager, Settings (`ms-settings:`), File Explorer, Run, Device Manager, Disk Management, Event Viewer, Shutdown/Restart submenu.

---

## 8. Win 11 + Classic Visual Styling

- **Theme engine:** Reads `AppsUseLightTheme` & `SystemUsesLightTheme` from `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`, reacts live to `WM_SETTINGCHANGE`, and automatically yields to Windows High Contrast (`SPI_GETHIGHCONTRAST`).
- **DWM Win 11 integration:** `DwmSetWindowAttribute` sets `DWMWA_USE_IMMERSIVE_DARK_MODE`, `DWMWA_SYSTEMBACKDROP_TYPE` (`DWMSBT_MAINWINDOW` Mica / `DWMSBT_TABBEDWINDOW` Mica Alt with graceful Windows 10 fallback), and `DWMWA_WINDOW_CORNER_PREFERENCE` (`DWMWCP_ROUND`).
- **Controls theming:** Applies Win 11 dark/light visual styles (`SetWindowTheme(hwnd, "DarkMode_Explorer", NULL)` / `"Explorer"` + optional `uxtheme.dll` dark-menu/control support with graceful fallback + `NM_CUSTOMDRAW` header/status styling), Segoe UI Variable / Segoe UI DPI-scaled fonts (`PerMonitorV2`), clean tab strip with close buttons & `+` button, modern icon+label command bar (New, Cut, Copy, Paste, Rename, Delete, Sort, View), and immediate **classic** shell context menu (`IContextMenu`).

---

## 9. Testing, Benchmarking & Verification Strategy

1. **Unit Tests (`explorer-core`):**
   - `EntryStore` arena compactness, UTF-8/UTF-16 slicing, extension offsets, attribute flags.
   - Natural sorting parity (`file1`, `file2`, `file10`, Unicode case folding, folders-first, all sort columns & directions).
   - Filter parser & parallel matcher (substring, glob, `ext:`, size predicates).
   - `SelectionSet` bitset correctness (single, range, toggle, select-all, invert, count at 1,000,000 items).
   - Navigation history (Back/Forward/Up, tab lifecycle), Undo/Redo stack, config JSON persistence, CLI `/select,` & CLSID parser.
   - Recycle Bin `$I` binary header parser (v1 & v2 formats).
   - System Tray `SHELLTRAYDATA` / `NOTIFYICONDATAW` wire-format decoder, AppBar work-area layout math, `StartupApproved` binary flag parser.
   - Start Menu app index ranking & fuzzy matching across Win32 + UWP/AUMID entries.
2. **Real-Filesystem Integration Tests:**
   - Streaming `FindFirstFileExW` enumerator against real temporary directories (nested folders, Unicode names, long paths, hidden files, empty folders, cancellation mid-scan).
   - File operations (Copy, Move, Rename, Delete, New Folder, Undo/Redo), live `ReadDirectoryChangesW` watcher events, parallel recursive search, and ZIP compress/extract round-trips.
   - Safe HKCU shell-switcher & default-folder-handler tests targeting an isolated test registry subkey (`HKCU\Software\rust-explorer-test\...`) so the user's real Windows shell keys are never touched during `cargo test`.
3. **1,000,000-Entry Stress & Performance Suite:**
   - **Standard CI/local test (`stress_1m_virtual`):** Populates `EntryStore` with **1,000,000 realistic entries**, verifies memory footprint (<180 MB for store+view), parallel natural sort latency, filter latency, `Ctrl+A` selection (<5 ms), type-ahead binary search (<1 ms), and 10,000 simulated viewport `LVN_GETDISPINFOW` row reads (<20 ms total).
   - **Real NTFS disk stress test (`stress_real_disk_10k` in default tests + `#[ignore] stress_real_disk_1m`):** Creates real files in a temp directory, benchmarks streaming `FindFirstFileExW` throughput and first-batch latency (<100 ms), and cleans up automatically.
4. **Live Win32 & UI Automation (UIA) Accessibility Tests (`uia_accessibility`):**
   - Launches a real `explorer_window` pointing at a test folder (and a 1,000,000-entry synthetic virtual dataset hook), serialized so desktop focus doesn't flake across parallel test threads.
   - Connects via Windows `IUIAutomation` COM client from a test thread and asserts:
     - Every primary pane exposes the expected UIA `ControlType` (`Tab`, `Edit`, `Tree`, `List`, `StatusBar`) and non-empty `Name`.
     - Virtual `SysListView32` reports exact item count (`IGridProvider::RowCount` = 1,000,000!) and returns accurate row names/columns via UIA without hanging.
     - Keyboard navigation (`F6`, arrows, `Ctrl+A`, `Ctrl+T`/`Ctrl+W`, `Alt+D`) moves UIA keyboard focus deterministically without focus traps.
     - Window closes cleanly with zero leaks/panics.

---

## 10. Left to the Builder

- Exact Rust crate versions (`windows`, `rayon`, `crossbeam-channel`, `serde`/`serde_json`, `zip`, `tracing`, `thiserror`, `anyhow`, `tempfile`) chosen from current crates.io compatible with latest stable Rust MSVC.
- Exact pixel spacing, command-bar icon glyphs (Segoe Fluent Icons / Segoe MDL2 Assets fallback on Win 10), and splitter drag ergonomics.
- Exact `NtQueryDirectoryFile` vs. `FindFirstFileExW(FIND_FIRST_EX_LARGE_FETCH)` default selection (builder may implement `FindFirstFileExW` large-fetch first and benchmark `NtQueryDirectoryFile` as an optional fast path if measurable gain justifies the extra FFI).
- Exact sequencing of implementation milestones in the execution plan.
