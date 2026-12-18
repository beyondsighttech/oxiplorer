# Rust Windows Explorer (`rexplorer`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `rexplorer.exe`, a native Rust Windows 11 + Classic full `explorer.exe` shell replacement with O(1) virtualized 1,000,000+ file browsing, first-class NVDA/UIA screen-reader accessibility, safe HKCU shell switching, and comprehensive automated tests.

**Architecture:** Three-crate Cargo workspace (`explorer-core`, `explorer-win32`, `explorer-app`). `explorer-core` owns the compact Structure-of-Arrays (SoA) `EntryStore`, parallel natural sort/filter/selection/search, streaming `FindFirstFileExW` enumeration, `ReadDirectoryChangesW` watcher, Recycle Bin/ZIP/file ops, and pure shell state models. `explorer-win32` isolates all `unsafe` Win32/COM/DWM/UIA/Shell wrappers, and `explorer-app` composes the tabbed File Explorer, Desktop, Taskbar (`Shell_TrayWnd`), System Tray, OS status indicators, Start Menu, Run dialog, and `Win+X` menu into `rexplorer.exe`.

**Tech Stack:** Rust (stable `x86_64-pc-windows-msvc`, edition 2021, MSRV 1.80+), `windows` crate (Win32/COM/DWM/UIA/Shell), `rayon`, `crossbeam-channel`, `serde`/`serde_json`, `zip`, `tracing`/`tracing-subscriber`, `thiserror`, `anyhow`, `winresource`, `tempfile`.

**Spec:** [docs/superpowers/specs/2026-12-18-rust-windows-explorer-design.md](../specs/2026-12-18-rust-windows-explorer-design.md)

## Global Constraints

- Workspace root: `D:\aakash\explorer`, git-initialized, MIT licensed, GitHub Actions CI on `windows-latest` (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release`).
- Binary name: `rexplorer.exe` (never modifies `C:\Windows\explorer.exe` or `HKLM`).
- Target OS: Windows 10 (21H2+) & Windows 11 (`x86_64-pc-windows-msvc`), manifest with ComCtl32 v6 (`6.0.0.0`), `PerMonitorV2` DPI, and `longPathAware=true`.
- Performance budgets at 1,000,000 entries: `EntryStore` + `DirectoryView` < 180 MB RAM (anti-goal > 300 MB), `Ctrl+A` < 5 ms, binary type-ahead < 1 ms, 10,000 simulated `LVN_GETDISPINFOW` row reads < 20 ms, first real-disk batch < 100 ms.
- Accessibility invariant: native Win32 controls (`SysListView32` `LVS_OWNERDATA`, `SysTreeView32`, native Edit/Tab/Toolbar/StatusBar/Dialogs), explicit accessible names (`"Address bar"`, `"Search current folder"`, `"Navigation pane"`, `"File list"`, `"Tabs"`, `"Status bar"`), `UiaRaiseNotificationEvent` live announcements, zero focus theft on async events, strict `SPI_GETHIGHCONTRAST` respect.
- Safety invariant: every `unsafe` block carries a `// SAFETY:` comment; all registry tests operate strictly on isolated `HKCU\Software\rust-explorer-test\<uuid>` subkeys and clean up on drop.

## Review Focus

1. **Unicode, dot-only, and long-path (`>260` chars) filenames:** `EntryStore`, natural sort, and `FindFirstFileExW` (`\\?\` prefix) must exclude `.`/`..`, handle `.gitignore`/`foo.`/non-ASCII Devanagari & emoji without corrupting offsets or panicking, and enumerate paths deeper than `MAX_PATH`. *(Pinned in Task 2 & Task 4.)*
2. **Stale generation races & focus preservation across streaming/re-sort/deletion:** Switching folders mid-scan must drop stale batches via `AtomicU64` generation tokens, and sorting or deleting the focused item must keep focus anchored to the same filename or nearest valid row (never out-of-bounds). *(Pinned in Task 3 & Task 4.)*
3. **Malformed/truncated Windows binary payloads (`$Recycle.Bin` `$I*`, `SHELLTRAYDATA`/`NOTIFYICONDATAW`, `StartupApproved`):** Corrupt headers, unknown versions, or truncated buffers must return errors or safe defaults without panicking or out-of-bounds reads. *(Pinned in Task 6.)*
4. **Virtual CLSIDs (`::{...}`) & quoted `/select,` paths in external-app launches:** External callers passing `/select,"C:\a, b\file.txt"` or `::{20D04FE0-...}` must parse accurately and delegate unknown virtual CLSIDs to `C:\Windows\explorer.exe` without crashing or looping. *(Pinned in Task 5.)*
5. **Shell-switch guardrails & empty-folder / 1M-row UIA resilience:** `shell-install` must reject non-existent binary paths, `shell-uninstall` must leave unrelated HKCU keys intact, and UIA on both empty folders (`RowCount == 0`) and 1,000,000 virtual rows (`RowCount == 1_000_000`) must stay O(1) and focus-trap-free under `F6`. *(Pinned in Task 10 & Task 13.)*

---

## File Structure

- `Cargo.toml`, `.gitignore`, `LICENSE`, `README.md`, `.github/workflows/ci.yml` — Workspace manifest, MIT license, docs, Windows CI.
- `crates/explorer-core/src/`:
  - `lib.rs` — Public re-exports and `CoreError`.
  - `model.rs` — Compact SoA `EntryStore`, `FileMeta` (≤48B), `FileFlags`, `EntryRef`.
  - `sort.rs` — Windows-compatible natural comparator (`natural_cmp`), `SortColumn`, `SortDirection`, `SortSpec`.
  - `selection.rs` — Compact `Vec<u64>` bitset `SelectionSet` with O(N/64) bulk ops and anchor/caret.
  - `format.rs` — Reusable-buffer lazy UTF-16 formatters (`format_size_utf16`, `format_filetime_utf16`, `format_type_utf16`).
  - `filter.rs` — Query parser (`substring`, `*`/`?` glob, `ext:`, `>10MB`/`<5KB`) and matcher.
  - `view.rs` — `DirectoryView` (`visible_indices: Vec<u32>`, parallel `rayon` sort/filter, type-ahead `find_prefix`, focus preservation).
  - `fs_enum.rs` — Streaming `FindFirstFileExW(FindExInfoBasic | FIND_FIRST_EX_LARGE_FETCH)` background enumerator with generation cancellation and `\\?\` long paths.
  - `watcher.rs` — Async `ReadDirectoryChangesW` watcher with 150 ms debounce and overflow rescan.
  - `search.rs` — Parallel cancelable recursive directory search with junction-loop guard.
  - `nav.rs` — `Location`, `TabState`, `TabManager` (Back/Forward/Up history, tabs).
  - `config.rs` — `AppConfig` JSON persistence (Quick Access/Start/Taskbar pins, Run MRU, view prefs).
  - `cli.rs` — `CliCommand` parser (`/select,`, `/e,`, `--shell`, `--preview`, `shell-install`, `set-default-explorer`, CLSID detection).
  - `ops.rs` — `FileOpBackend` trait, `StdFsOpBackend`, `UndoStack` (`Ctrl+Z`/`Ctrl+Y`).
  - `archive.rs` — Streaming ZIP compress and extract with progress/cancel callbacks.
  - `recycle.rs` — `$Recycle.Bin` `$I*` v1/v2 binary parser and volume enumerator.
  - `shell_model.rs` — `TrayRegistry` & `SHELLTRAYDATA`/`NOTIFYICONDATAW` wire decoder, `AppBarManager` layout math, `AppIndex` (Win32 + UWP AUMID ranking), `is_startup_approved`.
- `crates/explorer-win32/src/`:
  - `lib.rs`, `window.rs` — COM STA init guard, Win32 class registration, UTF-16 helpers, PerMonitorV2 DPI scaling.
  - `theme.rs` — Light/Dark detection, `SPI_GETHIGHCONTRAST`, DWM dark titlebar/Mica/rounded corners, `SetWindowTheme` + optional `uxtheme` dark-menu ordinals.
  - `uia.rs` — `UiaAnnouncer` (`UiaHostProviderFromHwnd` + `UiaRaiseNotificationEvent`).
  - `icons.rs` — `IconCache` (`SHGetImageList` + extension `HashMap` + async viewport resolver for `.exe`/`.ico`/`.lnk`/`.cur`).
  - `ipc.rs` — Local named pipe `\\.\pipe\rexplorer-<sid>` single-instance IPC.
  - `listview.rs` — Virtual `SysListView32` (`LVS_OWNERDATA`) wrapper (`LVN_GETDISPINFOW`, `LVN_ODCACHEHINT`, `LVN_ODFINDITEMW`, `LVN_COLUMNCLICK`, `LVN_ODSTATECHANGED`, `F2` stem rename, Details/List/Icons).
  - `treeview.rs` — `SysTreeView32` navigation pane with lazy expansion and `WM_DEVICECHANGE`.
  - `context_menu.rs` — Classic `IContextMenu`/`IContextMenu2`/`IContextMenu3` host with custom `rexplorer` items and canonical verb interception.
  - `clipboard.rs`, `dnd.rs` — `CF_HDROP` + `Preferred DropEffect` clipboard, Copy Path, `IDropTarget`/`IDropSource`.
  - `shell_ops.rs` — `WindowsShellOpBackend` (`IFileOperation` + `IFileOperationProgressSink`), `SHObjectProperties`, `ShellExecuteExW`, drive/network-drive enumeration, `WNetUseConnectionW`.
  - `uwp.rs` — `FOLDERID_AppsFolder` enumeration, `IApplicationActivationManager`, Start Menu `.lnk` enumeration.
  - `sensors.rs` — Live OS tray sensors (Core Audio `IAudioEndpointVolume` + mute, `INetworkListManager`, `GetSystemPowerStatus`, `GetKeyboardLayout`).
  - `shell_hooks.rs` — `RegisterShellHookWindow`, `SetShellWindow`, `SetTaskmanWindow`, `TaskbarCreated`, `EnumWindows` with `ApplicationFrameWindow` unwrapping, `DWMWA_CLOAKED`, and `IVirtualDesktopManager` filtering.
  - `wallpaper.rs` — Multi-monitor `EnumDisplayMonitors` + `SPI_GETDESKWALLPAPER` renderer.
  - `logon.rs` — Once-per-session `Run`/`RunOnce`/`Startup` launcher (`StartupApproved`-aware), `ShellReadyEvent` signaling, power actions.
  - `shell_switch.rs` — Safe parameterized HKCU `Winlogon\Shell` & `Classes\Folder`/`Directory`/`Drive` switcher + `restore-windows-explorer.bat`/`.reg` writer.
- `crates/explorer-app/`:
  - `build.rs`, `assets/rexplorer.manifest` — Embedded ComCtl32 v6 + PerMonitorV2 + longPathAware manifest.
  - `src/explorer_window.rs`, `tab_bar.rs`, `address_bar.rs`, `command_bar.rs`, `dialogs.rs` — Complete tabbed File Explorer UI.
  - `src/desktop_window.rs`, `taskbar_window.rs`, `start_menu.rs`, `run_dialog.rs`, `quick_link.rs`, `shell_session.rs`, `main.rs` — Full shell session (`--shell` and `--shell --preview`) and CLI entry point.

---

### Task 1: Install Rust MSVC Toolchain, Initialize Git Repo & Workspace Scaffold

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `LICENSE`, `.github/workflows/ci.yml`
- Create: `crates/explorer-core/Cargo.toml`, `crates/explorer-core/src/lib.rs`
- Create: `crates/explorer-win32/Cargo.toml`, `crates/explorer-win32/src/lib.rs`
- Create: `crates/explorer-app/Cargo.toml`, `crates/explorer-app/build.rs`, `crates/explorer-app/assets/rexplorer.manifest`, `crates/explorer-app/src/main.rs`

**Interfaces:**
- Produces: Compiling 3-crate Rust workspace (`explorer-core`, `explorer-win32`, `explorer-app` producing `rexplorer.exe`), git repository initialized on `main`, embedded Win32 manifest with ComCtl32 v6 + `PerMonitorV2` + `longPathAware`.

- [ ] **Step 1: Install stable Rust (`x86_64-pc-windows-msvc`) via `winget` / `rustup`**

Run: `winget install --id Rustlang.Rustup -e --accept-source-agreements --accept-package-agreements` (or `rustup-init.exe -y --default-toolchain stable --default-host x86_64-pc-windows-msvc`), then verify `rustc --version` and `cargo --version` resolve (adding `~/.cargo/bin` to `PATH` in command shells as needed).
Expected: `rustc 1.8x+` and `cargo 1.8x+` targeting `x86_64-pc-windows-msvc`.

- [ ] **Step 2: Initialize git repository in `D:\aakash\explorer`**

Run: `git init -b main`
Expected: Initialized empty Git repository in `D:/aakash/explorer/.git/`.

- [ ] **Step 3: Create workspace manifests, `.gitignore`, MIT `LICENSE`, CI workflow, and stub crates**

Write:
- Root `Cargo.toml` with `[workspace]` (`resolver = "2"`, `members = ["crates/explorer-core", "crates/explorer-win32", "crates/explorer-app"]`) and `[workspace.dependencies]` pinning current compatible crates (`windows`, `windows-core`, `rayon`, `crossbeam-channel`, `serde`, `serde_json`, `zip`, `tracing`, `tracing-subscriber`, `thiserror`, `anyhow`, `tempfile`, `winresource`).
- `.gitignore` ignoring `/target`, `**/*.rs.bk`, `*.pdb`, `*.log`.
- `LICENSE` (MIT).
- `.github/workflows/ci.yml` targeting `windows-latest`: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release`.
- `crates/explorer-app/assets/rexplorer.manifest` declaring `Microsoft.Windows.Common-Controls` `6.0.0.0`, `<dpiAwareness>PerMonitorV2</dpiAwareness>`, `<longPathAware>true</longPathAware>`, and Windows 10/11 compatibility GUIDs, embedded via `crates/explorer-app/build.rs` using `winresource::WindowsResource`.
- Minimal `lib.rs` / `main.rs` stubs with `[[bin]] name = "rexplorer"` in `crates/explorer-app/Cargo.toml`.

- [ ] **Step 4: Verify workspace builds cleanly**

Run: `cargo check --workspace` and `cargo test --workspace`
Expected: `Finished` with 0 errors and 0 warnings.

- [ ] **Step 5: Commit spec, plan, and workspace scaffold**

```bash
git add .gitignore LICENSE Cargo.toml Cargo.lock .github docs crates
git commit -m "chore: initialize rexplorer Rust workspace, manifest, and CI"
```

---

### Task 2: `explorer-core` Compact SoA `EntryStore`, Natural Sort, `SelectionSet` & Lazy Formatters

**Files:**
- Create: `crates/explorer-core/src/model.rs`
- Create: `crates/explorer-core/src/sort.rs`
- Create: `crates/explorer-core/src/selection.rs`
- Create: `crates/explorer-core/src/format.rs`
- Modify: `crates/explorer-core/src/lib.rs`

**Interfaces:**
- Produces:
  - `model`: `FileFlags` (`DIR`, `HIDDEN`, `SYSTEM`, `READONLY`, `REPARSE`, `OFFLINE`), `FileMeta` (`Copy`, `size_of::<FileMeta>() <= 48`), `EntryRef<'a>`, `EntryStore` (`new`, `with_capacity`, `push(&mut self, name: &str, size: u64, modified_ft: u64, created_ft: u64, attributes: u32) -> u32`, `len`, `is_empty`, `get(idx: u32) -> Option<EntryRef<'_>>`, `name(idx: u32) -> &str`, `ext(idx: u32) -> &str`, `meta(idx: u32) -> &FileMeta`, `memory_bytes(&self) -> usize`, `clear`).
  - `sort`: `SortColumn` (`Name`, `Modified`, `Type`, `Size`, `Attributes`), `SortDirection` (`Ascending`, `Descending`), `SortSpec { column, direction, folders_first: bool }`, `natural_cmp(a: &str, b: &str) -> Ordering`, `compare_entries(store: &EntryStore, a: u32, b: u32, spec: SortSpec) -> Ordering`.
  - `selection`: `SelectionSet` (`new(len: usize)`, `resize`, `len`, `selected_count`, `is_selected(idx: usize) -> bool`, `set(idx: usize, selected: bool)`, `toggle(idx: usize)`, `select_only(idx: usize)`, `select_range(a: usize, b: usize, clear_others: bool)`, `select_all()`, `clear()`, `invert()`, `caret() -> Option<usize>`, `set_caret(Option<usize>)`, `anchor() -> Option<usize>`, `set_anchor(Option<usize>)`, `selected_indices() -> impl Iterator<Item = usize>`).
  - `format`: `format_size_utf16(size: u64, is_dir: bool, out: &mut Vec<u16>)`, `format_filetime_utf16(ft: u64, out: &mut Vec<u16>)`, `format_type_utf16(ext: &str, is_dir: bool, out: &mut Vec<u16>)`, `format_attrs_utf16(attrs: u32, out: &mut Vec<u16>)`.

- [ ] **Step 1: Write failing unit tests for `EntryStore`, natural sort, `SelectionSet`, and formatters**

In `model.rs`, `sort.rs`, `selection.rs`, and `format.rs` `#[cfg(test)]` modules:
- `test_file_meta_size_budget`: asserts `std::mem::size_of::<FileMeta>() <= 48`.
- `test_entry_store_unicode_dot_edge_cases` *(Review Focus #1)*: inserts `".gitignore"`, `"foo."`, `"README"`, `"दस्तावेज़.txt"`, `"🚀report.tar.gz"`, `"a.b.c"` and asserts exact `name()` and `ext()` (`""`, `""`, `""`, `"txt"`, `"gz"`, `"c"`), zero panics, and accurate `memory_bytes()`.
- `test_natural_cmp_parity`: asserts `["file1.txt", "file2.txt", "file10.txt", "File11.txt", "file100.txt"]` sorts in natural numeric order, handles leading zeros (`"001"` vs `"1"`), and orders folders before files when `folders_first == true`.
- `test_selection_set_1m_bulk_ops`: creates `SelectionSet::new(1_000_000)`, calls `select_all()` (asserts `selected_count() == 1_000_000` and elapsed `< 5 ms`), `toggle(500_000)` (`999_999`), `invert()` (`1`, only `500_000`), `select_range(10, 20, true)` (`11`).
- `test_lazy_utf16_formatters`: asserts `"1.50 MB"`, `"0 B"`, empty string for dir size, non-empty ISO/localized date for non-zero `FILETIME`, and `"TXT File"` / `"File folder"`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-core`
Expected: FAIL (missing modules/types).

- [ ] **Step 3: Implement `model.rs`, `sort.rs`, `selection.rs`, `format.rs` and export in `lib.rs`**

- `EntryStore`: contiguous `name_utf8: Vec<u8>` arena + `entries: Vec<FileMeta>`. Store `ext_offset` as relative byte offset past the last `.` (excluding leading dot at index 0 and trailing dot at `len - 1`; `u16::MAX` sentinel when no extension).
- `natural_cmp`: ASCII fast-path byte scan with digit-run numeric comparison (length of non-zero digits then lexicographic digit comparison so arbitrary-length numbers never overflow `u64`!) and lowercase Unicode fallback for non-ASCII bytes.
- `SelectionSet`: `bits: Vec<u64>` with trailing-mask cleanup on `select_all()`/`invert()` so `selected_count` stays exact in O(1) via maintained counter.
- `format.rs`: clears and writes directly into caller's reusable `Vec<u16>` (zero heap allocation per call once warmed).

- [ ] **Step 4: Run tests and verify pass**

Run: `cargo test -p explorer-core`
Expected: PASS (all unit tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-core
git commit -m "feat(core): add compact SoA EntryStore, natural sort, SelectionSet, and lazy formatters"
```

---

### Task 3: `explorer-core` Virtual `DirectoryView`, Parallel Filter, Type-Ahead & 1,000,000-Entry Stress Suite

**Files:**
- Create: `crates/explorer-core/src/filter.rs`
- Create: `crates/explorer-core/src/view.rs`
- Create: `crates/explorer-core/tests/stress_1m.rs`
- Modify: `crates/explorer-core/src/lib.rs`

**Interfaces:**
- Consumes: `EntryStore`, `SortSpec`, `compare_entries`, `SelectionSet`, `format_*_utf16`.
- Produces:
  - `filter`: `SizePredicate` (`Gt(u64)`, `Lt(u64)`, `Ge(u64)`, `Le(u64)`), `FilterQuery` (`parse(raw: &str) -> Self`, `is_empty(&self) -> bool`, `matches(&self, entry: EntryRef<'_>) -> bool`).
  - `view`: `DirectoryView` (`new(store: Arc<EntryStore>) -> Self`, `set_store(&mut self, store: Arc<EntryStore>)`, `set_show_hidden(&mut self, show: bool)`, `set_sort(&mut self, spec: SortSpec)`, `set_filter(&mut self, query: FilterQuery)`, `rebuild(&mut self)`, `visible_len(&self) -> usize`, `visible_entry(&self, row: usize) -> Option<EntryRef<'_>>`, `entry_index_at_row(&self, row: usize) -> Option<u32>`, `find_prefix(&self, prefix: &str, start_row: usize) -> Option<usize>`, `selection(&self) -> &SelectionSet`, `selection_mut(&mut self) -> &mut SelectionSet`, `focused_name(&self) -> Option<&str>`, `row_of_name(&self, name: &str) -> Option<usize>`, `memory_bytes(&self) -> usize`).

- [ ] **Step 1: Write failing unit tests and 1M-entry stress test**

In `filter.rs`, `view.rs`, and `crates/explorer-core/tests/stress_1m.rs`:
- `test_filter_query_predicates`: tests plain substring (case-insensitive), wildcard glob (`report_*.pdf`, `a?c.txt`), `ext:rs`, `>10MB`, `<5KB`, and combined tokens (`invoice ext:pdf >1MB`).
- `test_directory_view_preserves_focus_across_sort_and_delete` *(Review Focus #2)*: populates 5 entries, focuses `"charlie.txt"`, reverses sort order and asserts `caret()` tracks `"charlie.txt"` at its new row; then rebuilds store without `"charlie.txt"` and asserts `caret()` clamps cleanly to nearest valid row (and `None` when store becomes empty).
- `test_find_prefix_binary_and_linear`: verifies O(log N) binary path when sorted by Name ascending and linear wrap-around scan when sorted by Size.
- `stress_1m_virtual` (in `tests/stress_1m.rs`): builds 1,000,000 realistic entries, asserts:
  - `store.memory_bytes() + view.memory_bytes() < 180 * 1024 * 1024`
  - Parallel natural sort completes cleanly and first/last order is verified
  - `FilterQuery::parse("ext:pdf >5MB")` filters 1M entries accurately
  - `view.selection_mut().select_all()` takes `< 5 ms`
  - `view.find_prefix("file_500000", 0)` takes `< 1 ms` and hits exact row
  - 10,000 simulated `LVN_GETDISPINFOW` row reads (name + size + time + type into reusable UTF-16 buffers) take `< 20 ms`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-core --test stress_1m`
Expected: FAIL (missing `filter` / `view`).

- [ ] **Step 3: Implement `filter.rs` and `view.rs`**

- `FilterQuery`: splits whitespace tokens; recognizes `ext:<e>`, `>N[B|KB|MB|GB]`, `<N[...]`, glob (`*`/`?`), or ASCII-fast-path case-insensitive substring.
- `DirectoryView::rebuild`: captures currently focused filename before recomputing; filters `0..store.len()` in parallel via `rayon` (respecting `show_hidden` and `FilterQuery`), sorts `visible_indices` with `par_sort_unstable_by(|&a, &b| compare_entries(&store, a, b, sort_spec))`, resizes `SelectionSet`, and restores caret to the focused filename (or clamped previous row).
- `find_prefix`: uses `partition_point` binary search when sorted by `SortColumn::Name` + `Ascending` (searching folders segment then files segment if `folders_first`), else linear wrap-around scan.

- [ ] **Step 4: Run tests in release/dev and verify 1M stress budgets pass**

Run: `cargo test -p explorer-core` and `cargo test -p explorer-core --release --test stress_1m -- --nocapture`
Expected: PASS within all memory and latency budgets (`<180 MB`, `Ctrl+A < 5 ms`, prefix `< 1 ms`, 10k reads `< 20 ms`).

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-core
git commit -m "feat(core): add virtual DirectoryView, parallel filter, type-ahead, and 1M stress suite"
```

---

### Task 4: `explorer-core` Streaming Fast Enumerator (`FindFirstFileExW`), Live Watcher & Parallel Recursive Search

**Files:**
- Create: `crates/explorer-core/src/fs_enum.rs`
- Create: `crates/explorer-core/src/watcher.rs`
- Create: `crates/explorer-core/src/search.rs`
- Create: `crates/explorer-core/tests/fs_integration.rs`
- Modify: `crates/explorer-core/src/lib.rs`, `crates/explorer-core/Cargo.toml`

**Interfaces:**
- Consumes: `EntryStore`, `FilterQuery`.
- Produces:
  - `fs_enum`: `GenerationCounter` (wraps `Arc<AtomicU64>` with `next() -> u64`, `current() -> u64`), `EnumEntry { name: String, size: u64, modified_ft: u64, created_ft: u64, attributes: u32 }`, `EnumEvent` (`Batch { gen: u64, entries: Vec<EnumEntry> }`, `Finished { gen: u64, total: usize }`, `Error { gen: u64, message: String }`), `to_extended_path(path: &Path) -> Vec<u16>`, `spawn_directory_enum(dir: PathBuf, gen: u64, counter: GenerationCounter, tx: Sender<EnumEvent>, on_notify: Option<Arc<dyn Fn() + Send + Sync>>)`.
  - `watcher`: `WatchEvent` (`Changed(Vec<PathBuf>)`, `RescanRequired`), `DirectoryWatcher` (`start(dir: PathBuf, debounce_ms: u64, tx: Sender<WatchEvent>, on_notify: Option<Arc<dyn Fn() + Send + Sync>>) -> Result<Self>`, `stop(self)`).
  - `search`: `SearchHit { rel_path: String, full_path: PathBuf, size: u64, modified_ft: u64, attributes: u32 }`, `SearchEvent` (`Hits { gen: u64, hits: Vec<SearchHit> }`, `Finished { gen: u64, total: usize }`), `spawn_recursive_search(root: PathBuf, query: FilterQuery, show_hidden: bool, gen: u64, counter: GenerationCounter, tx: Sender<SearchEvent>, on_notify: Option<Arc<dyn Fn() + Send + Sync>>)`.

- [ ] **Step 1: Write failing integration tests for enumeration, long paths, cancellation, watcher, recursive search, and 10k/1M disk stress**

In `crates/explorer-core/tests/fs_integration.rs`:
- `test_enum_unicode_and_long_paths` *(Review Focus #1)*: creates temp dir with Devanagari/emoji filenames, `.gitignore`, hidden file, and a nested path >280 chars; runs `spawn_directory_enum`; asserts `.` and `..` are excluded and all Unicode + long-path files are returned.
- `test_enum_generation_cancellation_drops_stale_batches` *(Review Focus #2)*: creates 2,000 temp files, starts scan at gen 1, immediately bumps `GenerationCounter` to gen 2; verifies scan terminates early and caller filtering on `gen == counter.current()` rejects all gen 1 events.
- `test_watcher_detects_create_rename_delete`: starts `DirectoryWatcher` with 50 ms debounce on temp dir, creates, renames, and deletes a file, asserts `WatchEvent` arrives within 1s, then stops watcher cleanly without hanging.
- `test_recursive_search_finds_nested_and_skips_reparse_loops`: creates nested files matching `ext:log` and verifies `spawn_recursive_search` returns relative paths and never recurses into directory reparse points/junctions.
- `stress_real_disk_10k`: creates 10,000 real empty files in temp dir, asserts first batch (`<= 512`) arrives in `< 100 ms` and total count is `10_000`.
- `#[ignore] stress_real_disk_1m`: opt-in 1,000,000 real NTFS file benchmark (run via `cargo test -- --ignored`).

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-core --test fs_integration`
Expected: FAIL (missing modules).

- [ ] **Step 3: Implement `fs_enum.rs`, `watcher.rs`, and `search.rs`**

- `fs_enum.rs`: calls `FindFirstFileExW` with `FindExInfoBasic`, `FIND_FIRST_EX_LARGE_FETCH`, and `\\?\` extended path prefix (handling UNC `\\server\share` -> `\\?\UNC\server\share`). First batch size `512`, subsequent batches `8_192`. Checks `counter.current() != gen` every 256 entries for instant cancellation. Every `unsafe` Win32 call has a `// SAFETY:` block and RAII `FindClose` guard.
- `watcher.rs`: opens directory with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED`, uses `ReadDirectoryChangesW` with a cancelable `CreateEventW` stop handle + `WaitForMultipleObjects`, debounces bursts (default 150 ms), and emits `WatchEvent::RescanRequired` on `ERROR_NOTIFY_ENUM_DIR` overflow.
- `search.rs`: work-stealing `rayon` / bounded worker traversal using `fs_enum` primitives, skipping `FILE_ATTRIBUTE_REPARSE_POINT` directories to prevent junction cycles, checking `GenerationCounter` continuously.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p explorer-core --test fs_integration -- --nocapture`
Expected: PASS (including `stress_real_disk_10k` with first batch `< 100 ms`).

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-core
git commit -m "feat(core): add streaming FindFirstFileExW enumerator, ReadDirectoryChangesW watcher, and parallel search"
```

---

### Task 5: `explorer-core` Navigation, Tabs, Config, CLI Parser, File Ops, Undo/Redo & ZIP Archives

**Files:**
- Create: `crates/explorer-core/src/nav.rs`
- Create: `crates/explorer-core/src/config.rs`
- Create: `crates/explorer-core/src/cli.rs`
- Create: `crates/explorer-core/src/ops.rs`
- Create: `crates/explorer-core/src/archive.rs`
- Modify: `crates/explorer-core/src/lib.rs`

**Interfaces:**
- Consumes: `SortSpec`.
- Produces:
  - `nav`: `Location` (`Path(PathBuf)`, `ThisPc`, `QuickAccess`, `RecycleBin`, `Network`, `Search { root: PathBuf, query: String }`), `TabState` (`id: u64`, `location`, `back_stack`, `forward_stack`, `sort`, `pending_select: Option<String>`), `TabManager` (`new(initial: Location)`, `new_tab`, `close_tab`, `switch_to`, `next_tab`, `prev_tab`, `navigate`, `go_back`, `go_forward`, `go_up`, `active`, `active_mut`, `tabs`, `active_index`).
  - `config`: `PinnedApp { name: String, target: AppTarget }`, `AppTarget` (`Win32Path(PathBuf)`, `UwpAumid(String)`), `ViewMode` (`Details`, `List`, `SmallIcons`, `LargeIcons`), `AppConfig` (`quick_access: Vec<PathBuf>`, `saved_network: Vec<String>`, `start_pins: Vec<PinnedApp>`, `taskbar_pins: Vec<PinnedApp>`, `run_mru: Vec<String>`, `show_hidden: bool`, `show_extensions: bool`, `view_mode: ViewMode`, `sort: SortSpec`, `load(path: &Path) -> Self`, `save(&self, path: &Path) -> Result<()>`, `default_config_path() -> PathBuf`).
  - `cli`: `CliCommand` (`Open { location: Option<PathBuf>, select: Option<PathBuf>, new_window: bool, synthetic_1m: bool }`, `DelegateClsid(String)`, `Shell { preview: bool }`, `ShellInstall`, `ShellUninstall`, `ShellStatus`, `RestoreWindowsShell`, `SetDefaultExplorer`, `UnsetDefaultExplorer`), `parse_cli_args<I: IntoIterator<Item = String>>(args: I) -> CliCommand`, `is_virtual_clsid(arg: &str) -> bool`.
  - `ops`: `FileOpError`, `FileOpOutcome`, `UndoRecord` (`Rename { from, to }`, `Move { items: Vec<(PathBuf, PathBuf)> }`, `CreateDir(PathBuf)`, `CreateFile(PathBuf)`, `CopyCreated(Vec<PathBuf>)`, `Recycled { original: PathBuf, recycle_path: PathBuf }`), `FileOpBackend` trait (`copy`, `move_items`, `rename`, `delete_to_recycle`, `delete_permanent`, `create_dir`, `create_file`, `restore_recycled`), `StdFsOpBackend`, `UndoStack` (`push`, `undo(&mut self, backend: &dyn FileOpBackend)`, `redo(&mut self, backend: &dyn FileOpBackend)`, `can_undo`, `can_redo`).
  - `archive`: `compress_to_zip(sources: &[PathBuf], dest_zip: &Path, cancel: &AtomicBool, on_progress: &mut dyn FnMut(usize, usize)) -> Result<usize>`, `extract_zip(zip_path: &Path, dest_dir: &Path, cancel: &AtomicBool, on_progress: &mut dyn FnMut(usize, usize)) -> Result<usize>`.

- [ ] **Step 1: Write failing unit tests for nav, config, CLI, ops/undo, and ZIP**

- `test_tab_manager_history_and_up`: tests `navigate`, `go_back`, `go_forward`, `go_up` (from `C:\a\b` -> `C:\a` -> `C:\` -> `Location::ThisPc`), tab switch/close bounds.
- `test_config_json_roundtrip`: saves/loads `AppConfig` with Quick Access, UWP + Win32 pins, Run MRU, and view mode to a temp file.
- `test_cli_parse_select_quotes_commas_and_clsid_delegation` *(Review Focus #4)*: parses `["rexplorer.exe", "/select,C:\\a, b\\c.txt"]`, `["rexplorer.exe", "/e,", "D:\\work"]`, `["rexplorer.exe", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"]`, `["rexplorer.exe", "shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}"]`, `["rexplorer.exe", "--shell", "--preview"]`, `["rexplorer.exe", "set-default-explorer"]`; asserts exact `CliCommand` variants and CLSID delegation without panic.
- `test_ops_and_undo_redo_roundtrip`: uses `StdFsOpBackend` + `UndoStack` in temp dir to create folder, rename, move, copy, undo each back to original state, and redo forward.
- `test_zip_compress_extract_and_zipslip_guard`: compresses nested files, extracts to fresh dir, asserts identical bytes, and asserts a malicious `../escape.txt` zip entry is rejected cleanly!

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-core`
Expected: FAIL.

- [ ] **Step 3: Implement `nav.rs`, `config.rs`, `cli.rs`, `ops.rs`, and `archive.rs`**

- `cli.rs`: handles `/select,<path>` (both `/select,path` in one arg and `/select,` followed by next arg), strips surrounding quotes, detects `::{...}` and `shell:::{...}` virtual CLSIDs via `is_virtual_clsid`.
- `archive.rs`: uses `zip` crate with `enclosed_name()` Zip-Slip protection on extraction and cooperative `AtomicBool` cancel checks.
- `ops.rs`: `StdFsOpBackend` implements recursive directory copy/move/delete/rename; `UndoStack` caps history at 100 records and moves undone records to redo stack (clearing redo on new push).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p explorer-core`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-core
git commit -m "feat(core): add tab/nav state, config, CLI parser, file ops + undo stack, and ZIP archive support"
```

---

### Task 6: `explorer-core` Shell Data Models (`RecycleBin` `$I` Parser, `TrayModel`, `AppBarLayout`, `StartIndex`, `StartupApproved`)

**Files:**
- Create: `crates/explorer-core/src/recycle.rs`
- Create: `crates/explorer-core/src/shell_model.rs`
- Modify: `crates/explorer-core/src/lib.rs`

**Interfaces:**
- Consumes: `AppTarget`, `PinnedApp`.
- Produces:
  - `recycle`: `RecycleItem { recycle_data_path: PathBuf, recycle_meta_path: PathBuf, original_path: PathBuf, file_size: u64, deleted_ft: u64 }`, `parse_recycle_i_file(bytes: &[u8]) -> Result<(PathBuf, u64, u64)>`, `enumerate_recycle_bin_dir(sid_dir: &Path) -> Vec<RecycleItem>`.
  - `shell_model`:
    - `TrayIconKey { hwnd: u32, uid: u32 }`, `TrayIconState { key, callback_msg: u32, hicon: u32, tooltip: String, version: u32, hidden: bool, guid: Option<[u8; 16]> }`, `TrayAction` (`Add(TrayIconState)`, `Modify(TrayIconState)`, `Delete(TrayIconKey)`, `SetVersion(TrayIconKey, u32)`, `SetFocus(TrayIconKey)`), `decode_shell_tray_data(bytes: &[u8]) -> Result<TrayAction>`, `TrayRegistry` (`apply`, `items`, `remove_for_hwnd`).
    - `AppBarEdge` (`Left`, `Top`, `Right`, `Bottom`), `ScreenRect { left: i32, top: i32, right: i32, bottom: i32 }`, `AppBarManager` (`new(monitor: ScreenRect, taskbar_edge: AppBarEdge, taskbar_thickness: i32)`, `register`, `unregister`, `query_pos`, `set_pos`, `work_area(&self) -> ScreenRect`, `taskbar_rect(&self) -> ScreenRect`, `prune_dead(&mut self, is_alive: impl Fn(usize) -> bool)`).
    - `AppEntry { display_name: String, target: AppTarget, keywords: String, is_uwp: bool }`, `AppIndex` (`new(entries: Vec<AppEntry>)`, `search(&self, query: &str, limit: usize) -> Vec<&AppEntry>`).
    - `is_startup_approved(blob: &[u8]) -> bool` (returns `true` if approved/even first byte or empty, `false` if disabled/odd first byte like `0x03`).

- [ ] **Step 1: Write failing unit tests covering valid + malformed binary payloads**

- `test_recycle_parse_v1_v2_and_malformed` *(Review Focus #3)*: parses constructed Vista/Win7 v1 (`version == 1`, fixed 520-byte UTF-16 path) and Win10/11 v2 (`version == 2`, `u32` char-count + UTF-16 path) `$I` buffers; asserts empty, 10-byte truncated, unknown version `99`, and length-overflow buffers return `Err` without panic.
- `test_tray_decode_truncated_and_v1_v4_payloads` *(Review Focus #3)*: constructs canonical 32-bit wire `SHELLTRAYDATA` (`dwSignature == 0x34753423`, `dwMessage == NIM_ADD/NIM_MODIFY/NIM_DELETE`, `NOTIFYICONDATAW32` with UTF-16 `szTip = "NVDA"`); asserts decoded tooltip/callback/key, and asserts truncated or bad-signature buffers return `Err` without panic.
- `test_startup_approved_malformed_blobs` *(Review Focus #3)*: asserts `[0x02, 0, ...]` -> `true`, `[0x03, 0, ...]` -> `false`, `[0x06, ...]` -> `true`, `[]` -> `true` (fail-open default for missing/empty), `[0x01]` -> `false`.
- `test_appbar_manager_stacking_and_removal`: reserves bottom 48px taskbar on 1920x1080, docks a top 120px Windows Magnifier AppBar, asserts work area becomes `(0, 120, 1920, 1032)`, removes Magnifier and asserts `(0, 0, 1920, 1032)`.
- `test_app_index_win32_and_uwp_ranking`: indexes Win32 `"Notepad++"` and UWP `"Notepad"` (`Microsoft.WindowsNotepad_...`), searches `"note"`, asserts exact prefix match ranks above substring match.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-core`
Expected: FAIL.

- [ ] **Step 3: Implement `recycle.rs` and `shell_model.rs`**

- `recycle.rs`: strictly bounds-checked `u64::from_le_bytes` / `u32::from_le_bytes` parsing of `$I` v1 (header 24B + 260 UTF-16 code units) and v2 (header 28B + `u32` len UTF-16 code units).
- `shell_model.rs`: strictly bounds-checked `SHELLTRAYDATA` decoder matching Windows' 32-bit wire `NOTIFYICONDATAW` structure (used on 64-bit Windows for both 32-bit and 64-bit `Shell_NotifyIconW` callers); clean `AppBarManager` edge-reservation geometry; prefix + subsequence fuzzy scorer in `AppIndex`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p explorer-core`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-core
git commit -m "feat(core): add Recycle Bin parser, Tray/AppBar/Start models, and StartupApproved decoder"
```

---

### Task 7: `explorer-win32` Windowing, Theme/DWM Mica/High Contrast, UIA Live Announcements & Lazy `IconCache`

**Files:**
- Create: `crates/explorer-win32/src/window.rs`
- Create: `crates/explorer-win32/src/theme.rs`
- Create: `crates/explorer-win32/src/uia.rs`
- Create: `crates/explorer-win32/src/icons.rs`
- Create: `crates/explorer-win32/src/ipc.rs`
- Modify: `crates/explorer-win32/src/lib.rs`, `crates/explorer-win32/Cargo.toml`

**Interfaces:**
- Consumes: `explorer_core::cli::CliCommand`.
- Produces:
  - `window`: `ComStaGuard` (RAII `CoInitializeEx(COINIT_APARTMENTTHREADED)` / `OleInitialize` + `CoUninitialize`), `to_wide(s: &str) -> Vec<u16>`, `from_wide(buf: &[u16]) -> String`, `scale_dpi(px: i32, dpi: u32) -> i32`, `window_dpi(hwnd: HWND) -> u32`, `create_ui_font(dpi: u32, pt: i32, bold: bool) -> HFONT`.
  - `theme`: `ThemeColors`, `ThemeState { dark_mode: bool, high_contrast: bool, colors: ThemeColors }`, `detect_theme() -> ThemeState`, `apply_window_theme(hwnd: HWND, theme: &ThemeState, use_mica: bool)` (calls `DwmSetWindowAttribute` for `DWMWA_USE_IMMERSIVE_DARK_MODE`, `DWMWA_SYSTEMBACKDROP_TYPE`, `DWMWA_WINDOW_CORNER_PREFERENCE`; disables custom overrides when `theme.high_contrast`), `apply_control_theme(hwnd: HWND, theme: &ThemeState)` (`SetWindowTheme` `"DarkMode_Explorer"`/`"Explorer"`), `init_app_dark_mode_menus(dark: bool)` (dynamic `GetProcAddress` on `uxtheme.dll` ordinals #135/#136 with silent fallback).
  - `uia`: `UiaAnnouncer` (`announce(hwnd: HWND, message: &str)` calling `UiaHostProviderFromHwnd` + `UiaRaiseNotificationEvent` with `NotificationKind_ActionCompleted` / `NotificationProcessing_ImportantMostRecent`).
  - `icons`: `IconCache` (`new(on_icon_ready: Arc<dyn Fn(u32) + Send + Sync>) -> Result<Self>`, `small_image_list() -> HIMAGELIST`, `large_image_list() -> HIMAGELIST`, `icon_index(&mut self, ext: &str, is_dir: bool, full_path: Option<&Path>, row_hint: u32) -> i32`, `poll_ready_updates(&mut self) -> Vec<u32>`).
  - `ipc`: `IpcMessage` (`OpenPath { path: Option<PathBuf>, select: Option<PathBuf>, new_window: bool }`), `pipe_name_for_current_user(preview: bool) -> String`, `try_send_to_existing(pipe_name: &str, msg: &IpcMessage) -> bool`, `start_ipc_server(pipe_name: String, on_message: Arc<dyn Fn(IpcMessage) + Send + Sync>) -> Result<IpcServerHandle>`.

- [ ] **Step 1: Write failing tests for theme, `IconCache`, `UiaAnnouncer`, and named-pipe IPC**

In `crates/explorer-win32/src/` test modules:
- `test_detect_theme_returns_valid_palette`: calls `detect_theme()`, verifies non-zero palette and respects High Contrast invariants.
- `test_icon_cache_extension_lookup`: initializes `ComStaGuard` + `IconCache`, asserts folder and `".txt"` return valid non-negative system image list indices and second lookup hits cache.
- `test_ipc_named_pipe_roundtrip`: starts `start_ipc_server` on a unique test pipe name `\\.\pipe\rexplorer-test-<pid>`, sends `IpcMessage::OpenPath`, asserts server callback receives exact message within 1s, shuts down server cleanly.
- `test_uia_announce_on_hidden_hwnd`: creates a hidden message window, calls `UiaAnnouncer::announce(hwnd, "Test announcement")`, destroys window without error or panic.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-win32`
Expected: FAIL.

- [ ] **Step 3: Implement `window.rs`, `theme.rs`, `uia.rs`, `icons.rs`, `ipc.rs`**

- Document every `unsafe` block with `// SAFETY:`.
- `icons.rs`: uses `SHGetImageList(SHIL_SMALL / SHIL_LARGE)` and `SHGetFileInfoW(..., SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)` cached in `HashMap<String, i32>` by lowercase extension; dispatches per-file `.exe`/`.ico`/`.lnk`/`.cur` path lookups onto a single background worker channel bounded to viewport requests.
- `ipc.rs`: uses `CreateNamedPipeW` with length-prefixed JSON `IpcMessage` over `\\.\pipe\rexplorer-<user>` (and `-preview` suffix in preview mode).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p explorer-win32`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-win32
git commit -m "feat(win32): add window/DPI, Win11 DWM+HighContrast theme, UIA announcer, IconCache, and IPC"
```

---

### Task 8: `explorer-win32` Virtual `SysListView32`, `SysTreeView32`, Native `IContextMenu`, Clipboard, Drag-Drop & `WindowsShellOpBackend`

**Files:**
- Create: `crates/explorer-win32/src/listview.rs`
- Create: `crates/explorer-win32/src/treeview.rs`
- Create: `crates/explorer-win32/src/context_menu.rs`
- Create: `crates/explorer-win32/src/clipboard.rs`
- Create: `crates/explorer-win32/src/dnd.rs`
- Create: `crates/explorer-win32/src/shell_ops.rs`
- Modify: `crates/explorer-win32/src/lib.rs`

**Interfaces:**
- Consumes: `DirectoryView`, `EntryStore`, `SortColumn`, `ViewMode`, `FileOpBackend`, `UndoRecord`, `ThemeState`, `IconCache`.
- Produces:
  - `listview`: `VirtualListView` (`create(parent: HWND, id: usize, theme: &ThemeState, icons: &IconCache) -> Result<Self>`, `hwnd() -> HWND`, `set_item_count(count: usize)` via `LVM_SETITEMCOUNT` + `LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL`, `set_view_mode(mode: ViewMode)`, `set_columns(cols: &[(&str, i32, bool)])`, `set_focus_and_select(row: usize, ensure_visible: bool)`, `begin_inline_rename_stem(row: usize)`, `handle_get_disp_info(lvdi: &mut NMLVDISPINFOW, view: &DirectoryView, icons: &mut IconCache, dir: &Path)`, `handle_od_find_item(find: &NMLVFINDITEMW, view: &DirectoryView) -> isize`, `sync_selection_from_set(set: &SelectionSet)`).
  - `treeview`: `TreeNodeKind` (`QuickAccess`, `Pinned(PathBuf)`, `KnownFolder(PathBuf)`, `ThisPc`, `Drive(PathBuf)`, `RecycleBin`, `Network`, `NetworkShare(String)`, `Directory(PathBuf)`), `NavTreeView` (`create`, `hwnd`, `populate_root`, `expand_node`, `selected_kind`, `refresh_drives`).
  - `context_menu`: `CustomMenuAction { id: u32, label: String }`, `ContextMenuResult` (`None`, `Custom(u32)`, `InterceptedVerb(String)`, `ShellInvoked`), `show_classic_context_menu(owner: HWND, folder: &Path, items: &[String], screen_pt: POINT, custom_items: &[CustomMenuAction]) -> Result<ContextMenuResult>`.
  - `clipboard`: `DropEffect` (`Copy`, `Move`), `clipboard_copy_files(owner: HWND, paths: &[PathBuf], effect: DropEffect) -> Result<()>`, `clipboard_read_files(owner: HWND) -> Result<Option<(Vec<PathBuf>, DropEffect)>>`, `clipboard_copy_text(owner: HWND, text: &str) -> Result<()>`.
  - `dnd`: `DropCallback`, `register_drop_target(hwnd: HWND, on_drop: DropCallback) -> Result<()>` (COM `IDropTarget` reading `CF_HDROP`).
  - `shell_ops`: `DriveInfo { root: PathBuf, label: String, fs_name: String, total_bytes: u64, free_bytes: u64, drive_type: u32 }`, `WindowsShellOpBackend` (implements `FileOpBackend` via `IFileOperation` + `IFileOperationProgressSink` on background STA), `show_properties_dialog(owner: HWND, path: &Path) -> Result<()>`, `shell_execute(owner: HWND, target: &Path, verb: Option<&str>, args: Option<&str>) -> Result<()>`, `enumerate_drives() -> Vec<DriveInfo>`, `enumerate_mapped_network_drives() -> Vec<(String, String)>`, `connect_network_share_interactive(owner: HWND, unc: &str) -> Result<()>`.

- [ ] **Step 1: Write failing tests for clipboard, drives, and virtual ListView 1M-row O(1) count**

- `test_clipboard_hdrop_roundtrip`: writes 2 temp paths with `DropEffect::Copy` and reads them back via `clipboard_read_files` (serialized via test mutex so clipboard tests don't collide); also tests `DropEffect::Move`.
- `test_enumerate_drives_finds_system_drive`: asserts `enumerate_drives()` returns at least `C:\` with non-zero `total_bytes`.
- `test_virtual_listview_accepts_1m_items_instantly`: creates hidden parent + `VirtualListView`, sets `set_item_count(1_000_000)`, asserts `LVM_GETITEMCOUNT == 1_000_000` in `< 10 ms`, destroys cleanly.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-win32`
Expected: FAIL.

- [ ] **Step 3: Implement `listview.rs`, `treeview.rs`, `context_menu.rs`, `clipboard.rs`, `dnd.rs`, and `shell_ops.rs`**

- `listview.rs`: sets `LVS_OWNERDATA | LVS_REPORT | LVS_SHOWSELALWAYS | LVS_EDITLABELS` and `LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_INFOTIP`; exposes accessible name `"File list"`; uses thread-local UTF-16 scratch buffer in `handle_get_disp_info` (copying up to `cchTextMax - 1` + NUL into `pszText`); on `F2`, calls `LVM_EDITLABELW` and selects `0..stem_len` in the returned edit HWND.
- `context_menu.rs`: binds `IShellFolder` via `SHParseDisplayName` + `SHBindToParent` -> `GetUIObjectOf(..., IID_IContextMenu)` (upgrading to `IContextMenu2`/`IContextMenu3` so owner-drawn shell submenus like 7-Zip/Tortoise work via `HandleMenuMsg2` subclass hook), appends custom items in range `0x8000..`, intercepts canonical verbs (`"open"`, `"delete"`, `"rename"`, `"cut"`, `"copy"`, `"paste"`, `"properties"`) via `GetCommandStringW(GCS_VERBW)` so `rexplorer` executes them in-tab / via `UndoStack`, and invokes all third-party verbs via `InvokeCommand`.
- `shell_ops.rs`: implements `IFileOperation` with a custom COM `IFileOperationProgressSink` (`#[implement(IFileOperationProgressSink)]`) to record `PostCopyItem`/`PostMoveItem`/`PostRenameItem`/`PostDeleteItem` (including `psiNewlyCreated` Recycle Bin path) for `UndoStack`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p explorer-win32`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-win32
git commit -m "feat(win32): add virtual SysListView32, SysTreeView32, classic IContextMenu, clipboard, DnD, and IFileOperation"
```

---

### Task 9: `explorer-win32` Shell Primitives (UWP/AppsFolder, OS Tray Sensors, Shell Hooks, Wallpaper & Logon Bootstrap)

**Files:**
- Create: `crates/explorer-win32/src/uwp.rs`
- Create: `crates/explorer-win32/src/sensors.rs`
- Create: `crates/explorer-win32/src/shell_hooks.rs`
- Create: `crates/explorer-win32/src/wallpaper.rs`
- Create: `crates/explorer-win32/src/logon.rs`
- Modify: `crates/explorer-win32/src/lib.rs`

**Interfaces:**
- Consumes: `AppEntry`, `AppTarget`, `ScreenRect`, `is_startup_approved`.
- Produces:
  - `uwp`: `enumerate_uwp_apps() -> Vec<AppEntry>` (`FOLDERID_AppsFolder` + `PKEY_AppUserModel_ID`), `activate_uwp_app(aumid: &str) -> Result<u32>` (`IApplicationActivationManager`), `enumerate_start_menu_shortcuts() -> Vec<AppEntry>` (User + Common `Start Menu\Programs` `.lnk`/`.exe`), `enumerate_taskbar_pinned_seed() -> Vec<PinnedApp>`.
  - `sensors`: `SystemStatusSnapshot { volume_percent: Option<u8>, muted: bool, network_connected: bool, battery_percent: Option<u8>, battery_charging: bool, keyboard_layout: String }`, `SystemSensors` (`new() -> Self`, `snapshot(&self) -> SystemStatusSnapshot`, `toggle_mute(&self) -> Result<bool>`, `adjust_volume(&self, delta_percent: i8) -> Result<u8>`).
  - `shell_hooks`: `TaskbarWindowInfo { hwnd: HWND, title: String, is_minimized: bool, is_active: bool, is_flashing: bool }`, `enumerate_taskbar_windows() -> Vec<TaskbarWindowInfo>` (filters `WS_VISIBLE`, `WS_EX_TOOLWINDOW`, `DWMWA_CLOAKED`, non-current `IVirtualDesktopManager` windows, unwraps `ApplicationFrameWindow`), `set_work_area(rect: ScreenRect) -> Result<()>`, `primary_monitor_rect() -> ScreenRect`, `broadcast_taskbar_created()`, `register_shell_window(desktop_hwnd: HWND)`, `register_taskman_window(taskbar_hwnd: HWND)`, `register_shell_hook(hwnd: HWND) -> u32` (returns `WM_SHELLHOOKMESSAGE`), `activate_or_toggle_window(hwnd: HWND)`, `send_window_syscommand(hwnd: HWND, cmd: usize)` (gracefully ignores UIPI `ERROR_ACCESS_DENIED`).
  - `wallpaper`: `MonitorRect { rect: ScreenRect, is_primary: bool }`, `enumerate_monitors() -> Vec<MonitorRect>`, `WallpaperRenderer` (`load_current() -> Self`, `paint(&self, hdc: HDC, virtual_origin: (i32, i32))`).
  - `logon`: `StartupItem { name: String, command: String, is_run_once: bool }`, `PowerAction` (`Lock`, `SignOut`, `Sleep`, `Restart`, `Shutdown`), `collect_startup_items_from_subkey(root_hkcu: bool, subkey: &str, approved_subkey: &str) -> Vec<StartupItem>`, `run_logon_startup_once() -> usize` (guarded by `Local\RexplorerStartupCompleted`), `signal_shell_ready_events()`, `execute_power_action(action: PowerAction) -> Result<()>`.

- [ ] **Step 1: Write failing tests for UWP enumeration, OS sensors, window tracker, monitors, and isolated startup collection**

- `test_enumerate_apps_finds_entries`: asserts `enumerate_start_menu_shortcuts().len() + enumerate_uwp_apps().len() > 0` on Windows.
- `test_system_sensors_snapshot_non_empty_layout`: asserts `SystemSensors::new().snapshot().keyboard_layout` is non-empty and never panics.
- `test_enumerate_monitors_has_primary`: asserts `enumerate_monitors()` has ≥1 monitor with `is_primary == true`.
- `test_collect_startup_items_respects_startup_approved`: creates an isolated `HKCU\Software\rust-explorer-test\<uuid>` key with 1 approved item and 1 disabled (`[0x03, ...]`) item, asserts `collect_startup_items_from_subkey` returns only the approved item, and cleans up the test key.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p explorer-win32`
Expected: FAIL.

- [ ] **Step 3: Implement `uwp.rs`, `sensors.rs`, `shell_hooks.rs`, `wallpaper.rs`, and `logon.rs`**

- `uwp.rs`: binds `SHGetKnownFolderItem(FOLDERID_AppsFolder)` -> `IShellItem2` enum -> reads `PKEY_ItemNameDisplay` and `PKEY_AppUserModel_ID`; uses `CLSID_ApplicationActivationManager` (`ActivateApplication`) to launch UWP apps cleanly without spawning `explorer.exe`.
- `sensors.rs`: uses `IMMDeviceEnumerator` + `IAudioEndpointVolume` (Core Audio), `INetworkListManager` (with safe fallback), `GetSystemPowerStatus`, and `GetKeyboardLayoutNameW` / `GetLocaleInfoEx`.
- `shell_hooks.rs`: uses `SetShellWindow`, `SetTaskmanWindow` (dynamic `GetProcAddress` from `user32.dll` for `SetShellWindow`/`SetTaskmanWindow`), `RegisterShellHookWindow`, `RegisterWindowMessageW("SHELLHOOK")`, `DwmGetWindowAttribute(DWMWA_CLOAKED)`, and `IVirtualDesktopManager::IsWindowOnCurrentVirtualDesktop`.
- `wallpaper.rs`: loads wallpaper image via Windows Imaging Component (`IWICImagingFactory` supporting PNG/JPEG/BMP/WebP) into a cached DIB per monitor style (`Fill`/`Fit`/`Stretch`/`Tile`/`Center`/`Span`) with `GetSysColor(COLOR_BACKGROUND)` fallback.
- `logon.rs`: checks `CreateEventW(Local\RexplorerStartupCompleted)` (`GetLastError() == ERROR_ALREADY_EXISTS` skips launch), executes enabled `Run`/`RunOnce`/WOW6432Node/Startup entries via `CreateProcessW`/`ShellExecuteExW`, and opens+sets `ShellReadyEvent` / `Local\ShellStartupEvent` if present.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p explorer-win32`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-win32
git commit -m "feat(win32): add UWP/AppsFolder, OS tray sensors, shell hooks, multi-monitor wallpaper, and logon runner"
```

---

### Task 10: `explorer-win32` Safe HKCU Shell Switcher, Default Folder Handler & Recovery Script Generator

**Files:**
- Create: `crates/explorer-win32/src/shell_switch.rs`
- Create: `crates/explorer-win32/tests/shell_switch_registry.rs`
- Modify: `crates/explorer-win32/src/lib.rs`

**Interfaces:**
- Produces:
  - `ShellRegistryPaths { winlogon_subkey: String, classes_prefix: String, recovery_dir: PathBuf }` (`production_defaults() -> Self` pointing to `HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon`, `Software\Classes`, `%LOCALAPPDATA%\rust-explorer`).
  - `ShellSwitchStatus { shell_value: Option<String>, is_rexplorer_shell: bool, is_default_explorer: bool, recovery_bat: PathBuf, recovery_reg: PathBuf }`.
  - `install_shell(paths: &ShellRegistryPaths, exe_path: &Path) -> Result<ShellSwitchStatus>` (verifies `exe_path.is_file()`, writes recovery `.bat` + `.reg` BEFORE writing registry, sets `Shell` to `"<exe_path>" --shell`).
  - `uninstall_shell(paths: &ShellRegistryPaths) -> Result<()>` (deletes `Shell` value only, leaving other Winlogon values intact).
  - `set_default_explorer(paths: &ShellRegistryPaths, exe_path: &Path) -> Result<()>` (writes `Folder`, `Directory`, `Drive` `shell\open\command` to `"<exe_path>" "%1"` after verifying `exe_path.is_file()` and refreshing recovery scripts).
  - `unset_default_explorer(paths: &ShellRegistryPaths) -> Result<()>` (removes only our `rexplorer` HKCU class overrides).
  - `query_shell_status(paths: &ShellRegistryPaths) -> Result<ShellSwitchStatus>`.
  - `restore_windows_shell(paths: &ShellRegistryPaths) -> Result<()>` (calls `uninstall_shell` + `unset_default_explorer` and launches `C:\Windows\explorer.exe`).

- [ ] **Step 1: Write failing isolated registry integration tests**

In `crates/explorer-win32/tests/shell_switch_registry.rs`:
- `test_shell_switcher_isolated_registry_roundtrip_and_rollback` *(Review Focus #5)*:
  - Uses unique `HKCU\Software\rust-explorer-test\<pid>-<ts>` paths + temp `recovery_dir` + an RAII guard that deletes the entire test subkey on drop.
  - Pre-seeds an unrelated value `"KeepMe" = "1"` under the test Winlogon key.
  - Verifies `install_shell` with a non-existent exe path returns `Err` and touches nothing.
  - Calls `install_shell` with `std::env::current_exe()`, asserts `query_shell_status().is_rexplorer_shell == true`, verifies `restore-windows-explorer.bat` and `restore-windows-explorer.reg` exist and reference `Winlogon` + `explorer.exe`.
  - Calls `set_default_explorer`, asserts `is_default_explorer == true`.
  - Calls `uninstall_shell` + `unset_default_explorer`, asserts both flags are `false` AND `"KeepMe" == "1"` is untouched!

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p explorer-win32 --test shell_switch_registry`
Expected: FAIL.

- [ ] **Step 3: Implement `shell_switch.rs`**

Strictly per-user `HKEY_CURRENT_USER` APIs (`RegCreateKeyExW`, `RegSetValueExW`, `RegDeleteValueW`, `RegDeleteTreeW` only on our `shell\open` subkeys). Always writes `restore-windows-explorer.bat` (clears HKCU `Winlogon\Shell` + `Classes\Folder`/`Directory`/`Drive` overrides and starts `C:\Windows\explorer.exe`) and `restore-windows-explorer.reg` before mutating the registry.

- [ ] **Step 4: Run test to verify pass**

Run: `cargo test -p explorer-win32 --test shell_switch_registry`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-win32
git commit -m "feat(win32): add safe HKCU shell switcher, default folder handler, and recovery script generator"
```

---

### Task 11: `explorer-app` Tabbed File Explorer Window (Win 11 + Classic Chrome, Accessibility & Full Workflows)

**Files:**
- Create: `crates/explorer-app/src/tab_bar.rs`
- Create: `crates/explorer-app/src/address_bar.rs`
- Create: `crates/explorer-app/src/command_bar.rs`
- Create: `crates/explorer-app/src/dialogs.rs`
- Create: `crates/explorer-app/src/explorer_window.rs`
- Modify: `crates/explorer-app/src/main.rs`

**Interfaces:**
- Consumes: `explorer-core` (`EntryStore`, `DirectoryView`, `TabManager`, `Location`, `AppConfig`, `FilterQuery`, `spawn_directory_enum`, `DirectoryWatcher`, `spawn_recursive_search`, `UndoStack`, `recycle`, `archive`) and `explorer-win32` (`ThemeState`, `UiaAnnouncer`, `IconCache`, `VirtualListView`, `NavTreeView`, `show_classic_context_menu`, `clipboard_*`, `register_drop_target`, `WindowsShellOpBackend`, `show_properties_dialog`, `shell_execute`, `enumerate_drives`, `enumerate_mapped_network_drives`, `connect_network_share_interactive`).
- Produces:
  - `ExplorerWindow` (`create(initial_location: Location, select_item: Option<String>, synthetic_1m: bool, config: Rc<RefCell<AppConfig>>, on_new_window: Rc<dyn Fn(Location)>) -> Result<HWND>`, `open_tab_in_window(hwnd: HWND, location: Location, select_item: Option<String>)`).
  - Complete Win 11 + Classic Explorer window exposing UIA panes with exact accessible names: `"Tabs"` (`SysTabControl32` + accessible New Tab `+` / Close Tab buttons), `"Address bar"` (breadcrumb bar + editable `Edit` with `SHAutoComplete` activated by `Alt+D`/`Ctrl+L`/`F4`), `"Search current folder"` (`Edit` activated by `Ctrl+F`/`Ctrl+E`, instant in-memory filter as you type + `Enter` for recursive parallel search), `"Navigation pane"` (`SysTreeView32`), `"File list"` (`VirtualListView`), `"Status bar"` (`msctls_statusbar32`), and command bar buttons (Back, Forward, Up, New Folder, Cut, Copy, Paste, Rename, Delete, Sort, View).

- [ ] **Step 1: Implement `tab_bar.rs`, `address_bar.rs`, `command_bar.rs`, and `dialogs.rs`**

- `tab_bar.rs`: native `SysTabControl32` (so UIA exposes `ControlType::Tab` + `TabItem` cleanly to NVDA!) paired with accessible `+` New Tab and `×` Close Tab buttons, `Ctrl+T`/`W`/`Tab`/`Shift+Tab`/`1..9`, middle-click close, and tab context menu (Duplicate Tab, Close Tab, Close Other Tabs).
- `address_bar.rs`: Back/Forward/Up buttons + breadcrumb segment buttons switching on click or `Alt+D`/`Ctrl+L`/`F4` into an editable Win32 `Edit` control with `SHAutoComplete(SHACF_FILESYS_DIRS)` and accessible name `"Address bar"`.
- `command_bar.rs`: native `ToolbarWindow32` / accessible buttons for New Folder, New File, Cut, Copy, Paste, Rename, Delete, Sort menu, View menu (Details/List/Small Icons/Large Icons, Show Hidden, Show Extensions), ZIP Compress/Extract, and Recycle Bin Restore/Empty (context-sensitive).
- `dialogs.rs`: accessible native dialogs/prompts for New File name, Extract To folder (`IFileOpenDialog` `FOS_PICKFOLDERS`), and confirmation for permanent delete (`Shift+Delete`) / Empty Recycle Bin.

- [ ] **Step 2: Implement `explorer_window.rs` wiring the entire async 1M-file engine, accessibility, and keyboard map**

- Custom `WM_APP_*` message marshaling (`WM_APP_ENUM_BATCH`, `WM_APP_SORT_DONE`, `WM_APP_WATCH_EVENT`, `WM_APP_SEARCH_BATCH`, `WM_APP_ICON_READY`, `WM_APP_OP_DONE`, `WM_APP_OPEN_TAB`) so worker threads NEVER touch Win32 controls directly.
- Full keyboard map: `F6`/`Shift+F6` pane cycle (`Tabs -> Address bar -> Search -> Navigation pane -> File list -> Status bar`), `Alt+Left`/`Right`/`Up`, `Backspace`, `Alt+D`/`Ctrl+L`/`F4`, `Ctrl+F`/`Ctrl+E`, `Ctrl+T`/`W`/`Tab`/`Shift+Tab`/`1..9`, `Ctrl+N`, `F2` stem rename, `F5`, `Delete`, `Shift+Delete`, `Ctrl+C`/`X`/`V`/`Z`/`Y`/`A`, `Ctrl+Shift+N`, `Ctrl+Shift+C`, `Alt+Enter`, `Shift+F10`/`Apps`, `Ctrl+H`.
- Supports all `Location` views: filesystem/UNC paths, `ThisPc` (drives with free/total space), `QuickAccess` (pinned folders from `config.json`), `RecycleBin` (parsed `$I*` entries with Original Location & Date Deleted columns + Restore/Empty), `Network` (mapped drives + saved UNC shortcuts + interactive auth), and `Search` (streaming recursive results with Relative Path column + "Open File Location").
- Handles `--synthetic-1m` mode by populating `EntryStore` with 1,000,000 synthetic entries on startup for live UIA/NVDA stress verification.
- Calls `UiaAnnouncer::announce` on folder load completion (`"<Folder>, <N> items"` / `"Empty folder"`), filter counts, sort order changes, tab switches, clipboard actions, and file-op completions without stealing focus.
- Responds to `WM_SETTINGCHANGE` (live Light/Dark/High-Contrast switching), `WM_DPICHANGED`, `WM_DEVICECHANGE` (refreshing drives), and `WM_SIZE` (resizable nav/list splitter).

- [ ] **Step 3: Wire standalone `ExplorerWindow` launch in `main.rs` and verify compile**

Run: `cargo check --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`
Expected: 0 errors, 0 warnings.

- [ ] **Step 4: Smoke-test launching `rexplorer.exe` on a real folder**

Run a quick timed smoke check (`cargo build -p explorer-app`) verifying `rexplorer.exe` builds cleanly as a Windows subsystem/console-capable binary without linker errors.
Expected: `target/debug/rexplorer.exe` produced cleanly.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-app
git commit -m "feat(app): implement Win11 + Classic tabbed File Explorer window with virtual ListView and full keyboard/UIA support"
```

---

### Task 12: `explorer-app` Full Windows Shell (`--shell` & `--shell --preview`: Desktop, Taskbar, System Tray, OS Indicators, Start Menu, Run, Win+X & CLI Main)

**Files:**
- Create: `crates/explorer-app/src/desktop_window.rs`
- Create: `crates/explorer-app/src/taskbar_window.rs`
- Create: `crates/explorer-app/src/start_menu.rs`
- Create: `crates/explorer-app/src/run_dialog.rs`
- Create: `crates/explorer-app/src/quick_link.rs`
- Create: `crates/explorer-app/src/shell_session.rs`
- Modify: `crates/explorer-app/src/main.rs`

**Interfaces:**
- Consumes: `explorer-core` (`cli`, `config`, `shell_model`, `EntryStore`, `DirectoryView`, `fs_enum`, `watcher`) and `explorer-win32` (`uwp`, `sensors`, `shell_hooks`, `wallpaper`, `logon`, `shell_switch`, `ipc`, `theme`, `uia`, `listview`, `context_menu`) and `explorer_window`.
- Produces:
  - `DesktopWindow` (`create(preview: bool, theme: &ThemeState, config: Rc<RefCell<AppConfig>>) -> Result<HWND>`, `toggle_show_desktop()`).
  - `TaskbarWindow` (`create(preview: bool, theme: &ThemeState, config: Rc<RefCell<AppConfig>>, callbacks: TaskbarCallbacks) -> Result<HWND>`, `focus_taskbar_strip()` for `Win+T`, `focus_system_tray()` for `Win+B`, `refresh_windows()`, `refresh_sensors()`).
  - `StartMenuWindow` (`toggle(anchor_taskbar: HWND, theme: &ThemeState, config: Rc<RefCell<AppConfig>>, app_index: Rc<RefCell<AppIndex>>)`).
  - `RunDialog` (`show(owner: HWND, config: Rc<RefCell<AppConfig>>)`).
  - `show_quick_link_menu(owner: HWND, on_explorer: &dyn Fn(), on_run: &dyn Fn())`.
  - `ShellSession::run(preview: bool) -> Result<()>` (manages Desktop, Taskbar, System Tray, Start Menu, Run, Win+X, global hotkeys, logon bootstrap when `!preview`, IPC server, and File Explorer windows).
  - Final `main.rs` handling every `CliCommand` (`Open`, `DelegateClsid`, `Shell`, `ShellInstall`, `ShellUninstall`, `ShellStatus`, `RestoreWindowsShell`, `SetDefaultExplorer`, `UnsetDefaultExplorer`) plus single-instance IPC handoff.

- [ ] **Step 1: Implement `desktop_window.rs`**

- Creates borderless background host (`HWND_BOTTOM`, `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`, class `"Progman"` / `SetShellWindow` when `!preview`, `"RexplorerPreview_Desktop"` in `--preview`).
- Paints multi-monitor wallpaper via `WallpaperRenderer` on `WM_PAINT` and refreshes on `WM_DISPLAYCHANGE`/`WM_SETTINGCHANGE`.
- Hosts primary-monitor virtual `SysListView32` (`LVS_OWNERDATA | LVS_ICON`, toggleable to `LVS_REPORT` accessible list) merging `%USERPROFILE%\Desktop` + `%PUBLIC%\Desktop` with live watchers, F5 refresh, classic `IContextMenu`, and `Win+D` toggle.

- [ ] **Step 2: Implement `taskbar_window.rs` (Taskbar + AppBar Server + `TrayNotifyWnd` + Built-in OS Indicators)**

- Registers `"Shell_TrayWnd"` (or `"RexplorerPreview_TrayWnd"` in `--preview`), positions at bottom of primary monitor (48 px DPI-scaled), and sets work area directly via `set_work_area` (skipped in `--preview`).
- Handles `WM_COPYDATA`:
  - `dwData == 0`: dispatches `ABM_GETTASKBARPOS`, `ABM_GETSTATE`, `ABM_NEW`, `ABM_QUERYPOS`, `ABM_SETPOS`, `ABM_REMOVE` through `AppBarManager`, updating `SPI_SETWORKAREA` and pruning dead client HWNDs.
  - `dwData == 1`: decodes `SHELLTRAYDATA` via `decode_shell_tray_data`, updates `TrayRegistry`, creates/updates accessible child buttons inside child `"TrayNotifyWnd"` with `szTip` as accessible `Name`, and forwards click/`Enter`/`Space`/`Shift+F10` callbacks to the owning app HWND (so NVDA's tray icon menu works!).
  - `dwData == 3`: returns bounding rect for `Shell_NotifyIconGetRect`.
- Tracks live windows via `RegisterShellHookWindow` + `enumerate_taskbar_windows` + periodic sync; renders accessible buttons for Start, Search/Run, Pinned apps, Running windows (`Enter`/`Space` activate/toggle, `Shift+F10` Restore/Minimize/Maximize/Close/Pin), System Tray icons, OS status buttons (Volume with mute toggle, Network/Wi-Fi, Battery if present, Keyboard layout — refreshed via timer + `WM_POWERBROADCAST` + `WM_INPUTLANGCHANGE`), Clock/Date button (1s/minute timer), and Show Desktop button.
- Broadcasts `TaskbarCreated` and registers `SetTaskmanWindow` when `!preview`.

- [ ] **Step 3: Implement `start_menu.rs`, `run_dialog.rs`, `quick_link.rs`, `shell_session.rs`, and complete `main.rs`**

- `start_menu.rs`: accessible Win 11-styled popup above taskbar; focuses Search `Edit` (`"Search apps"`) immediately on open; indexes Win32 `.lnk`/`.exe` + UWP `FOLDERID_AppsFolder` apps on background thread into `AppIndex`; `Down` moves into native `ListBox`/`SysListView32` results; `Enter` launches Win32 (`ShellExecuteExW`) or UWP (`activate_uwp_app`); `Shift+F10` shows Open / Run as Admin / Open File Location / Pin to Start / Pin to Taskbar; includes Pinned, All Apps, and Power menu (`Lock`, `Sign Out`, `Sleep`, `Restart`, `Shutdown` with confirmation dialog).
- `run_dialog.rs`: native dialog with accessible MRU `ComboBox`, Browse button (`GetOpenFileNameW`), `"Run as administrator"` checkbox, `Enter` executes and updates `config.run_mru`, `Escape` closes.
- `quick_link.rs`: classic accessible `CreatePopupMenu` with accelerator mnemonics for Terminal/PowerShell, Task Manager, Settings (`ms-settings:`), File Explorer, Run, Device Manager, Disk Management, Event Viewer, and Shutdown/Restart submenu.
- `shell_session.rs`: in `!preview`, runs `run_logon_startup_once()` + `signal_shell_ready_events()`, registers hotkeys `Win+E/R/D/M/T/B/X` + handles `HSHELL_TASKMAN` for `Win`/`Ctrl+Esc`; in `--preview`, safely skips conflicting `Win+*` hotkeys and logon runner.
- `main.rs`: dispatches every `CliCommand`, wires single-instance named-pipe IPC (`try_send_to_existing` / `start_ipc_server`, opening a new tab in the active Explorer window on repeat launch unless `--new-window` or `--synthetic-1m` is set), and delegates `DelegateClsid` safely to `C:\Windows\explorer.exe`.

- [ ] **Step 4: Build & verify zero clippy warnings**

Run: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo build --workspace`
Expected: 0 errors, 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/explorer-app
git commit -m "feat(app): implement full Windows shell mode (Desktop, Taskbar, AppBar, Tray, OS indicators, Start, Run, Win+X)"
```

---

### Task 13: Live `IUIAutomation` Accessibility Tests, Full Verification & GitHub-Ready Documentation

**Files:**
- Create: `crates/explorer-app/tests/uia_accessibility.rs`
- Create: `README.md`

**Interfaces:**
- Consumes: built `rexplorer.exe` (`env!("CARGO_BIN_EXE_rexplorer")`) and Windows `IUIAutomation` COM client (`CUIAutomation`).
- Produces: Automated live UIA accessibility & 1,000,000-row virtual list verification tests, complete GitHub-ready `README.md` (features, architecture, keyboard shortcuts, build/test instructions, safe shell install/rollback guide).

- [ ] **Step 1: Write serialized live `IUIAutomation` accessibility test suite**

In `crates/explorer-app/tests/uia_accessibility.rs` (using a process-wide mutex so desktop focus never flakes across tests):
- `test_uia_explorer_controls_and_keyboard_traversal`:
  - Creates temp folder with 5 test files (`alpha.txt`, `beta.rs`, `gamma.pdf`, `folder_a`, `दस्तावेज़.txt`).
  - Spawns `rexplorer.exe --new-window <temp_dir>` (with isolated test pipe/window), locates its top-level HWND via PID, connects via `CUIAutomation`.
  - Asserts descendants exist for UIA ControlTypes `UIA_TabControlTypeId`, `UIA_EditControlTypeId` (`"Address bar"`, `"Search current folder"`), `UIA_TreeControlTypeId` (`"Navigation pane"`), `UIA_ListControlTypeId` (`"File list"`), and `UIA_StatusBarControlTypeId` (`"Status bar"`), all with non-empty `CurrentName`.
  - Queries `IGridProvider` on `"File list"`, asserts `RowCount == 5` and verifies row 0 text matches expected first entry (`folder_a`).
  - Sends `WM_KEYDOWN` / keyboard traversal (`F6`, `Ctrl+T`, `Ctrl+W`, `Alt+D`) and asserts focus moves across panes without trapping; closes cleanly via `WM_CLOSE` and asserts exit code `0`.
- `test_uia_empty_folder_and_1m_virtual_rows_no_hang` *(Review Focus #5)*:
  - Spawns `rexplorer.exe --new-window <empty_temp_dir>`, verifies `"File list"` `IGridProvider::RowCount == 0` and clean close.
  - Spawns `rexplorer.exe --new-window --synthetic-1m`, waits for ready, connects via `IUIAutomation`, asserts `"File list"` `IGridProvider::RowCount == 1_000_000` in `< 2 s`, queries `IGridProvider::GetItem(500_000, 0)` and verifies non-empty accessible item name without hanging, closes cleanly with exit code `0`.
- `test_uia_shell_preview_smoke`:
  - Spawns `rexplorer.exe --shell --preview`, locates preview Taskbar window via PID, asserts Start and System Tray accessible buttons exist via `IUIAutomation`, sends `WM_CLOSE`, and asserts clean exit `0` without affecting Windows `explorer.exe`.

- [ ] **Step 2: Run UIA accessibility tests and fix any accessibility/focus defects**

Run: `cargo test -p explorer-app --test uia_accessibility -- --test-threads=1 --nocapture`
Expected: PASS (all 3 live UIA tests pass reliably with zero hangs or focus traps).

- [ ] **Step 3: Write GitHub-ready `README.md`**

Document: overview, key features (1M+ file virtualized engine, NVDA/UIA accessibility, Win 11 + Classic menus, full shell replacement), architecture diagram, complete keyboard shortcut reference, building & testing (`cargo test`, 1M virtual stress, `--ignored` 1M real-disk stress, UIA tests), safe side-by-side preview (`--shell --preview`), HKCU `shell-install` / `set-default-explorer` / one-click rollback instructions, and license.

- [ ] **Step 4: Run complete final verification suite**

Run all commands fresh and confirm every single one passes:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. `cargo test -p explorer-core --release --test stress_1m -- --nocapture`
5. `cargo test -p explorer-app --test uia_accessibility -- --test-threads=1 --nocapture`
6. `cargo build --release`
7. `git status` and `git log --oneline`

Expected: All checks, unit tests, integration tests, 1M stress benchmarks, live UIA accessibility tests, and release build pass with 0 warnings and clean working tree.

- [ ] **Step 5: Commit final tests and README**

```bash
git add crates/explorer-app/tests/uia_accessibility.rs README.md
git commit -m "test(app): add live IUIAutomation accessibility + 1M-row UI tests and README"
```
