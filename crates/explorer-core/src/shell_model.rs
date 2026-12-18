//! Pure-Rust Windows shell state models: System Tray (`SHELLTRAYDATA`), AppBar layout math,
//! Start Menu app index (Win32 + UWP), and `StartupApproved` registry flag decoder.

use std::io;

use crate::config::AppTarget;
use crate::CoreResult;

const SHELLTRAYDATA_SIGNATURE: u32 = 0x3475_3423;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETFOCUS: u32 = 3;
const NIM_SETVERSION: u32 = 4;

/// `NOTIFYICONDATAW` `uFlags` bitmask constants.
pub const NIF_MESSAGE: u32 = 0x0000_0001;
pub const NIF_ICON: u32 = 0x0000_0002;
pub const NIF_TIP: u32 = 0x0000_0004;
pub const NIF_STATE: u32 = 0x0000_0008;
pub const NIF_GUID: u32 = 0x0000_0020;

const NIS_HIDDEN: u32 = 0x0000_0001;

/// Unique key identifying a notification-area tray icon (`(hWnd, uID)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TrayIconKey {
    /// Owning window handle value (32-bit wire HWND).
    pub hwnd: u32,
    /// Application-defined icon identifier.
    pub uid: u32,
}

/// Decoded state of a registered notification-area tray icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayIconState {
    /// Icon identity.
    pub key: TrayIconKey,
    /// Callback window message ID sent on user interaction.
    pub callback_msg: u32,
    /// Wire icon handle (`HICON` as `u32`).
    pub hicon: u32,
    /// Accessible tooltip label (`szTip`).
    pub tooltip: String,
    /// Negotiated `NOTIFYICON_VERSION` (0, 3, or 4).
    pub version: u32,
    /// Whether `NIS_HIDDEN` is set.
    pub hidden: bool,
    /// Optional stable GUID (`NIF_GUID`).
    pub guid: Option<[u8; 16]>,
    /// Wire `uFlags` bitmask indicating which fields were supplied in this packet.
    pub flags: u32,
    /// Wire `dwStateMask` indicating which state bits are valid.
    pub state_mask: u32,
}

/// Decoded `Shell_NotifyIconW` action from a `WM_COPYDATA` (`dwData == 1`) packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    /// Register a new tray icon (`NIM_ADD`).
    Add(TrayIconState),
    /// Update fields on an existing tray icon (`NIM_MODIFY`).
    Modify(TrayIconState),
    /// Remove a tray icon (`NIM_DELETE`).
    Delete(TrayIconKey),
    /// Set callback protocol version (`NIM_SETVERSION`).
    SetVersion(TrayIconKey, u32),
    /// Request keyboard focus on tray (`NIM_SETFOCUS`).
    SetFocus(TrayIconKey),
}

/// Decodes a canonical Windows `SHELLTRAYDATA` (`NOTIFYICONDATAW32`) wire buffer.
///
/// All reads are strictly bounds-checked; malformed or truncated buffers return `Err`.
pub fn decode_shell_tray_data(bytes: &[u8]) -> CoreResult<TrayAction> {
    if bytes.len() < 8 + 24 {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "SHELLTRAYDATA packet truncated").into(),
        );
    }

    let sig = read_u32_le(bytes, 0)?;
    if sig != SHELLTRAYDATA_SIGNATURE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid SHELLTRAYDATA signature: 0x{sig:08x}"),
        )
        .into());
    }

    let msg = read_u32_le(bytes, 4)?;
    let nid = &bytes[8..];
    let cb_size = read_u32_le(nid, 0)? as usize;
    if cb_size < 24 || cb_size > nid.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "invalid NOTIFYICONDATAW cbSize: {cb_size} (avail {})",
                nid.len()
            ),
        )
        .into());
    }
    let nid = &nid[..cb_size];

    let hwnd = read_u32_le(nid, 4)?;
    let uid = read_u32_le(nid, 8)?;
    let flags = read_u32_le(nid, 12)?;
    let callback_msg = read_u32_le(nid, 16)?;
    let hicon = read_u32_le(nid, 20)?;
    let key = TrayIconKey { hwnd, uid };

    match msg {
        NIM_DELETE => return Ok(TrayAction::Delete(key)),
        NIM_SETFOCUS => return Ok(TrayAction::SetFocus(key)),
        NIM_SETVERSION => {
            let version = if cb_size >= 804 {
                read_u32_le(nid, 800)?
            } else {
                0
            };
            return Ok(TrayAction::SetVersion(key, version));
        }
        NIM_ADD | NIM_MODIFY => {}
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown NIM message: {other}"),
            )
            .into());
        }
    }

    // szTip is 64 WCHARs (128 bytes) in v1 (cbSize == 152) and 128 WCHARs (256 bytes) in v2+.
    let tip_end = if cb_size >= 280 {
        280
    } else {
        cb_size.min(24 + 128)
    };
    let tooltip = if tip_end > 24 {
        decode_utf16_le_nul(&nid[24..tip_end])
    } else {
        String::new()
    };

    let (hidden, state_mask) = if cb_size >= 288 {
        let dw_state = read_u32_le(nid, 280)?;
        let dw_state_mask = read_u32_le(nid, 284)?;
        ((dw_state & NIS_HIDDEN) != 0, dw_state_mask)
    } else {
        (false, 0)
    };

    let version = if cb_size >= 804 {
        read_u32_le(nid, 800)?
    } else {
        0
    };

    let guid = if (flags & NIF_GUID) != 0 && cb_size >= 952 {
        let mut g = [0u8; 16];
        g.copy_from_slice(&nid[936..952]);
        Some(g)
    } else {
        None
    };

    let state = TrayIconState {
        key,
        callback_msg,
        hicon,
        tooltip,
        version,
        hidden,
        guid,
        flags,
        state_mask,
    };

    if msg == NIM_ADD {
        Ok(TrayAction::Add(state))
    } else {
        Ok(TrayAction::Modify(state))
    }
}

/// Maintains the live list of third-party notification-area tray icons.
#[derive(Debug, Default, Clone)]
pub struct TrayRegistry {
    items: Vec<TrayIconState>,
}

impl TrayRegistry {
    /// Applies a decoded [`TrayAction`] to the registry.
    pub fn apply(&mut self, action: TrayAction) {
        match action {
            TrayAction::Add(state) => {
                if let Some(existing) = self.items.iter_mut().find(|i| i.key == state.key) {
                    *existing = state;
                } else {
                    self.items.push(state);
                }
            }
            TrayAction::Modify(patch) => {
                if let Some(existing) = self.items.iter_mut().find(|i| i.key == patch.key) {
                    if (patch.flags & NIF_MESSAGE) != 0 {
                        existing.callback_msg = patch.callback_msg;
                    }
                    if (patch.flags & NIF_ICON) != 0 {
                        existing.hicon = patch.hicon;
                    }
                    if (patch.flags & NIF_TIP) != 0 {
                        existing.tooltip = patch.tooltip;
                    }
                    if (patch.flags & NIF_STATE) != 0 && (patch.state_mask & NIS_HIDDEN) != 0 {
                        existing.hidden = patch.hidden;
                    }
                    if (patch.flags & NIF_GUID) != 0 && patch.guid.is_some() {
                        existing.guid = patch.guid;
                    }
                } else {
                    self.items.push(patch);
                }
            }
            TrayAction::Delete(key) => {
                self.items.retain(|i| i.key != key);
            }
            TrayAction::SetVersion(key, version) => {
                if let Some(existing) = self.items.iter_mut().find(|i| i.key == key) {
                    existing.version = version;
                }
            }
            TrayAction::SetFocus(_) => {}
        }
    }

    /// Returns all currently registered tray icons in insertion order.
    #[must_use]
    pub fn items(&self) -> &[TrayIconState] {
        &self.items
    }

    /// Removes all icons owned by a dead window handle.
    pub fn remove_for_hwnd(&mut self, hwnd: u32) {
        self.items.retain(|i| i.key.hwnd != hwnd);
    }
}

/// Screen edge for AppBar docking (`ABE_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppBarEdge {
    /// Left screen edge (`ABE_LEFT = 0`).
    Left,
    /// Top screen edge (`ABE_TOP = 1`).
    Top,
    /// Right screen edge (`ABE_RIGHT = 2`).
    Right,
    /// Bottom screen edge (`ABE_BOTTOM = 3`).
    Bottom,
}

/// Integer screen rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    /// Left X coordinate.
    pub left: i32,
    /// Top Y coordinate.
    pub top: i32,
    /// Right X coordinate (exclusive).
    pub right: i32,
    /// Bottom Y coordinate (exclusive).
    pub bottom: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RegisteredAppBar {
    hwnd: usize,
    edge: Option<AppBarEdge>,
    rect: Option<ScreenRect>,
}

/// Arbitrates screen-edge work-area reservations for the taskbar and third-party AppBars
/// (such as Windows Magnifier in docked mode).
#[derive(Debug, Clone)]
pub struct AppBarManager {
    monitor: ScreenRect,
    taskbar_edge: AppBarEdge,
    taskbar_thickness: i32,
    bars: Vec<RegisteredAppBar>,
}

impl AppBarManager {
    /// Creates an AppBar manager anchored on `monitor` with a reserved taskbar edge.
    #[must_use]
    pub fn new(monitor: ScreenRect, taskbar_edge: AppBarEdge, taskbar_thickness: i32) -> Self {
        Self {
            monitor,
            taskbar_edge,
            taskbar_thickness: taskbar_thickness.max(0),
            bars: Vec::new(),
        }
    }

    /// Updates monitor geometry and taskbar thickness (e.g. after `WM_DISPLAYCHANGE`).
    pub fn set_monitor(&mut self, monitor: ScreenRect, taskbar_thickness: i32) {
        self.monitor = monitor;
        self.taskbar_thickness = taskbar_thickness.max(0);
    }

    /// Registers a third-party AppBar HWND (`ABM_NEW`). Returns `false` if already registered.
    pub fn register(&mut self, hwnd: usize) -> bool {
        if self.bars.iter().any(|b| b.hwnd == hwnd) {
            return false;
        }
        self.bars.push(RegisteredAppBar {
            hwnd,
            edge: None,
            rect: None,
        });
        true
    }

    /// Unregisters an AppBar HWND (`ABM_REMOVE`).
    pub fn unregister(&mut self, hwnd: usize) -> bool {
        let before = self.bars.len();
        self.bars.retain(|b| b.hwnd != hwnd);
        self.bars.len() != before
    }

    /// Computes a non-overlapping proposed rect for `hwnd` on `edge` (`ABM_QUERYPOS`).
    #[must_use]
    pub fn query_pos(&self, hwnd: usize, edge: AppBarEdge, requested: ScreenRect) -> ScreenRect {
        let avail = self.work_area_excluding(Some(hwnd));
        let req_w = (requested.right - requested.left).max(0);
        let req_h = (requested.bottom - requested.top).max(0);
        match edge {
            AppBarEdge::Left => ScreenRect {
                left: avail.left,
                top: avail.top,
                right: (avail.left + req_w).min(avail.right),
                bottom: avail.bottom,
            },
            AppBarEdge::Right => ScreenRect {
                left: (avail.right - req_w).max(avail.left),
                top: avail.top,
                right: avail.right,
                bottom: avail.bottom,
            },
            AppBarEdge::Top => ScreenRect {
                left: avail.left,
                top: avail.top,
                right: avail.right,
                bottom: (avail.top + req_h).min(avail.bottom),
            },
            AppBarEdge::Bottom => ScreenRect {
                left: avail.left,
                top: (avail.bottom - req_h).max(avail.top),
                right: avail.right,
                bottom: avail.bottom,
            },
        }
    }

    /// Commits a non-overlapping rect for `hwnd` (`ABM_SETPOS`) and returns the granted rect.
    pub fn set_pos(&mut self, hwnd: usize, edge: AppBarEdge, requested: ScreenRect) -> ScreenRect {
        if !self.bars.iter().any(|b| b.hwnd == hwnd) {
            self.register(hwnd);
        }
        let granted = self.query_pos(hwnd, edge, requested);
        if let Some(bar) = self.bars.iter_mut().find(|b| b.hwnd == hwnd) {
            bar.edge = Some(edge);
            bar.rect = Some(granted);
        }
        granted
    }

    /// Returns the taskbar's own screen rectangle.
    #[must_use]
    pub fn taskbar_rect(&self) -> ScreenRect {
        match self.taskbar_edge {
            AppBarEdge::Bottom => ScreenRect {
                left: self.monitor.left,
                top: (self.monitor.bottom - self.taskbar_thickness).max(self.monitor.top),
                right: self.monitor.right,
                bottom: self.monitor.bottom,
            },
            AppBarEdge::Top => ScreenRect {
                left: self.monitor.left,
                top: self.monitor.top,
                right: self.monitor.right,
                bottom: (self.monitor.top + self.taskbar_thickness).min(self.monitor.bottom),
            },
            AppBarEdge::Left => ScreenRect {
                left: self.monitor.left,
                top: self.monitor.top,
                right: (self.monitor.left + self.taskbar_thickness).min(self.monitor.right),
                bottom: self.monitor.bottom,
            },
            AppBarEdge::Right => ScreenRect {
                left: (self.monitor.right - self.taskbar_thickness).max(self.monitor.left),
                top: self.monitor.top,
                right: self.monitor.right,
                bottom: self.monitor.bottom,
            },
        }
    }

    /// Returns the remaining desktop work area after reserving taskbar + all docked AppBars.
    #[must_use]
    pub fn work_area(&self) -> ScreenRect {
        self.work_area_excluding(None)
    }

    /// Removes AppBars whose HWNDs are no longer alive. Returns `true` if any were pruned.
    pub fn prune_dead(&mut self, is_alive: impl Fn(usize) -> bool) -> bool {
        let before = self.bars.len();
        self.bars.retain(|b| is_alive(b.hwnd));
        self.bars.len() != before
    }

    fn work_area_excluding(&self, exclude_hwnd: Option<usize>) -> ScreenRect {
        let mut area = self.monitor;
        apply_reservation(&mut area, self.taskbar_edge, self.taskbar_rect());
        for bar in &self.bars {
            if exclude_hwnd == Some(bar.hwnd) {
                continue;
            }
            if let (Some(edge), Some(rect)) = (bar.edge, bar.rect) {
                apply_reservation(&mut area, edge, rect);
            }
        }
        area
    }
}

fn apply_reservation(area: &mut ScreenRect, edge: AppBarEdge, rect: ScreenRect) {
    match edge {
        AppBarEdge::Left => area.left = area.left.max(rect.right).min(area.right),
        AppBarEdge::Top => area.top = area.top.max(rect.bottom).min(area.bottom),
        AppBarEdge::Right => area.right = area.right.min(rect.left).max(area.left),
        AppBarEdge::Bottom => area.bottom = area.bottom.min(rect.top).max(area.top),
    }
}

/// Indexed Start Menu application entry (Win32 shortcut/executable or UWP/MSIX package).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    /// Human-readable display name.
    pub display_name: String,
    /// Launch target (Win32 path or UWP AUMID).
    pub target: AppTarget,
    /// Additional searchable keywords (folder name, exe stem, package name).
    pub keywords: String,
    /// `true` if backed by a packaged UWP/MSIX AUMID.
    pub is_uwp: bool,
}

/// Fast Start Menu application index supporting prefix, substring, and subsequence ranking.
#[derive(Debug, Default, Clone)]
pub struct AppIndex {
    entries: Vec<AppEntry>,
    lower_names: Vec<String>,
    lower_keywords: Vec<String>,
}

impl AppIndex {
    /// Builds a searchable index from `entries`.
    #[must_use]
    pub fn new(entries: Vec<AppEntry>) -> Self {
        let lower_names = entries
            .iter()
            .map(|e| e.display_name.to_lowercase())
            .collect();
        let lower_keywords = entries.iter().map(|e| e.keywords.to_lowercase()).collect();
        Self {
            entries,
            lower_names,
            lower_keywords,
        }
    }

    /// Returns all indexed entries.
    #[must_use]
    pub fn entries(&self) -> &[AppEntry] {
        &self.entries
    }

    /// Searches indexed apps, ranking exact/prefix matches above word/substring/subsequence hits.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> Vec<&AppEntry> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.entries.iter().take(limit).collect();
        }

        let mut scored: Vec<(u32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, _)| {
                let name = &self.lower_names[idx];
                let kw = &self.lower_keywords[idx];
                let score = if name == &q {
                    0
                } else if name.starts_with(&q) {
                    100 + (name.len() as u32).min(900)
                } else if name
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.starts_with(&q))
                {
                    1_000 + (name.len() as u32).min(900)
                } else if name.contains(&q) {
                    2_000 + (name.len() as u32).min(900)
                } else if kw.contains(&q) {
                    3_000 + (name.len() as u32).min(900)
                } else if is_subsequence(&q, name) {
                    4_000 + (name.len() as u32).min(900)
                } else {
                    return None;
                };
                Some((score, idx))
            })
            .collect();

        scored.sort_by(|&(sa, ia), &(sb, ib)| {
            sa.cmp(&sb)
                .then_with(|| self.lower_names[ia].cmp(&self.lower_names[ib]))
        });

        scored
            .into_iter()
            .take(limit)
            .map(|(_, idx)| &self.entries[idx])
            .collect()
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut h_chars = haystack.chars();
    for nc in needle.chars() {
        if !h_chars.any(|hc| hc == nc) {
            return false;
        }
    }
    true
}

/// Decodes a Windows `StartupApproved` binary registry value.
///
/// Windows encodes enabled entries with an even first byte (`0x02`, `0x06`, ...) and disabled
/// entries with an odd first byte (`0x03`, `0x01`, ...). Missing/empty blobs default to `true`.
#[must_use]
pub const fn is_startup_approved(blob: &[u8]) -> bool {
    match blob.first() {
        Some(&first) => (first & 1) == 0,
        None => true,
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> CoreResult<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "truncated u32"))?;
    let mut arr = [0u8; 4];
    arr.copy_from_slice(slice);
    Ok(u32::from_le_bytes(arr))
}

fn decode_utf16_le_nul(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16_lossy(&units)
}
