//! Virtualized `SysListView32` (`LVS_OWNERDATA`) capable of 1,000,000+ rows with O(1) updates.

use std::cell::RefCell;
use std::path::Path;

use explorer_core::local_time::utc_filetime_to_local;
use explorer_core::{
    format_attrs_utf16, format_filetime_utf16, format_size_utf16, format_type_utf16, DirectoryView,
    SelectionSet, ViewMode,
};
use windows::core::{implement, Error, IUnknown, BSTR, PCWSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{
    IGridItemProvider, IGridItemProvider_Impl, IGridProvider, IGridProvider_Impl,
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, ProviderOptions,
    ProviderOptions_OverrideProvider, ProviderOptions_ServerSideProvider,
    UIA_ControlTypePropertyId, UIA_DataItemControlTypeId, UIA_GridItemPatternId, UIA_GridPatternId,
    UIA_IsContentElementPropertyId, UIA_IsControlElementPropertyId, UIA_NamePropertyId,
    UiaHostProviderFromHwnd, UiaReturnRawElementProvider, UiaRootObjectId, UIA_PATTERN_ID,
    UIA_PROPERTY_ID,
};
use windows::Win32::UI::Controls::{
    EM_SETSEL, HDM_GETITEMCOUNT, LVCFMT_LEFT, LVCFMT_RIGHT, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_IMAGE, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_DELETEALLITEMS, LVM_EDITLABELW, LVM_ENSUREVISIBLE, LVM_GETEDITCONTROL, LVM_GETHEADER,
    LVM_GETITEMCOUNT, LVM_GETITEMTEXTW, LVM_GETNEXTITEM, LVM_GETSELECTEDCOUNT, LVM_INSERTCOLUMNW,
    LVM_REDRAWITEMS, LVM_SETBKCOLOR, LVM_SETCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETIMAGELIST, LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR,
    LVM_SETVIEW, LVNI_FOCUSED, LVNI_SELECTED, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL,
    LVSIL_NORMAL, LVSIL_SMALL, LVS_EDITLABELS, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_EX_INFOTIP, LVS_OWNERDATA, LVS_REPORT, LVS_SHAREIMAGELISTS, LVS_SHOWSELALWAYS,
    LV_VIEW_DETAILS, LV_VIEW_ICON, LV_VIEW_LIST, LV_VIEW_SMALLICON, NMLVDISPINFOW, NMLVFINDITEMW,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SendMessageW, SetWindowTextW, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_GETOBJECT, WM_NCDESTROY, WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};

use crate::icons::IconCache;
use crate::theme::{apply_control_theme, ThemeState};
use crate::uia::set_accessible_name;
use crate::window::{current_hinstance, from_wide, to_wide};
use crate::Win32Result;

thread_local! {
    static TEXT_SCRATCH: RefCell<Vec<u16>> = RefCell::new(Vec::with_capacity(260));
}

/// Native Win32 `SysListView32` in `LVS_OWNERDATA` virtual mode.
#[derive(Clone)]
pub struct VirtualListView {
    hwnd: HWND,
}

impl VirtualListView {
    /// Creates a virtual `SysListView32` child control with shared system image lists and UIA name `"File list"`.
    pub fn create(
        parent: HWND,
        id: usize,
        theme: &ThemeState,
        icons: &IconCache,
    ) -> Win32Result<Self> {
        let class = to_wide("SysListView32");
        let title = to_wide("File list");
        let style = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_TABSTOP.0
                | LVS_OWNERDATA
                | LVS_REPORT
                | LVS_SHOWSELALWAYS
                | LVS_EDITLABELS
                | LVS_SHAREIMAGELISTS,
        );

        // SAFETY: `class` and `title` are NUL-terminated UTF-16; `parent` is a valid HWND.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                style,
                0,
                0,
                100,
                100,
                parent,
                HMENU(id as *mut _),
                current_hinstance(),
                None,
            )
        }?;

        let ex_style = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_INFOTIP;
        // SAFETY: Standard ListView extended style message on our created HWND.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                WPARAM(ex_style as usize),
                LPARAM(ex_style as isize),
            );
            let _ = SendMessageW(
                hwnd,
                LVM_SETIMAGELIST,
                WPARAM(LVSIL_SMALL as usize),
                LPARAM(icons.small_image_list().0),
            );
            let _ = SendMessageW(
                hwnd,
                LVM_SETIMAGELIST,
                WPARAM(LVSIL_NORMAL as usize),
                LPARAM(icons.large_image_list().0),
            );
        }

        let lv = Self { hwnd };
        lv.apply_theme(theme);
        let _ = set_accessible_name(hwnd, "File list");
        // SAFETY: Installs ComCtl32 subclass exposing O(1) UIA `IGridProvider` over `LVS_OWNERDATA`;
        // automatically removed in `WM_NCDESTROY`.
        let _ = unsafe { SetWindowSubclass(hwnd, Some(listview_uia_subclass_proc), 1, 0) };
        Ok(lv)
    }

    /// Returns the underlying `SysListView32` window handle.
    #[must_use]
    pub const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Applies light/dark theme colors while strictly respecting Windows High Contrast.
    pub fn apply_theme(&self, theme: &ThemeState) {
        apply_control_theme(self.hwnd, theme);
        // SAFETY: `self.hwnd` is a valid `SysListView32` handle.
        unsafe {
            if !theme.use_custom_chrome() {
                const CLR_DEFAULT: isize = 0xFF00_0000;
                let _ = SendMessageW(self.hwnd, LVM_SETBKCOLOR, WPARAM(0), LPARAM(CLR_DEFAULT));
                let _ = SendMessageW(
                    self.hwnd,
                    LVM_SETTEXTBKCOLOR,
                    WPARAM(0),
                    LPARAM(CLR_DEFAULT),
                );
                let _ = SendMessageW(self.hwnd, LVM_SETTEXTCOLOR, WPARAM(0), LPARAM(CLR_DEFAULT));
                return;
            }
            let bg = LPARAM(theme.colors.window_bg.0 as isize);
            let fg = LPARAM(theme.colors.window_fg.0 as isize);
            let _ = SendMessageW(self.hwnd, LVM_SETBKCOLOR, WPARAM(0), bg);
            let _ = SendMessageW(self.hwnd, LVM_SETTEXTBKCOLOR, WPARAM(0), bg);
            let _ = SendMessageW(self.hwnd, LVM_SETTEXTCOLOR, WPARAM(0), fg);
        }
    }

    /// Updates the virtual item count in O(1) without invalidating or resetting scroll position.
    pub fn set_item_count(&self, count: usize) {
        let clamped = count.min(i32::MAX as usize);
        let flags = (LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize;
        // SAFETY: `self.hwnd` is a valid `LVS_OWNERDATA` ListView.
        unsafe {
            let _ = SendMessageW(self.hwnd, LVM_SETITEMCOUNT, WPARAM(clamped), LPARAM(flags));
        }
    }

    /// Returns the current virtual item count reported by the control.
    #[must_use]
    pub fn item_count(&self) -> usize {
        // SAFETY: `self.hwnd` is a valid ListView.
        let res = unsafe { SendMessageW(self.hwnd, LVM_GETITEMCOUNT, WPARAM(0), LPARAM(0)) };
        res.0.max(0) as usize
    }

    /// Returns the number of selected rows in O(1) via `LVM_GETSELECTEDCOUNT`.
    #[must_use]
    pub fn selected_count(&self) -> usize {
        // SAFETY: `self.hwnd` is a valid ListView; `LVM_GETSELECTEDCOUNT` is O(1).
        let res = unsafe { SendMessageW(self.hwnd, LVM_GETSELECTEDCOUNT, WPARAM(0), LPARAM(0)) };
        res.0.max(0) as usize
    }

    /// Redraws a range of visible virtual rows (e.g. after async icon resolution).
    pub fn redraw_rows(&self, first: u32, last: u32) {
        // SAFETY: `self.hwnd` is a valid ListView.
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                LVM_REDRAWITEMS,
                WPARAM(first as usize),
                LPARAM(last as isize),
            );
        }
    }

    /// Switches between Details, List, Small Icons, and Large Icons views.
    pub fn set_view_mode(&self, mode: ViewMode) {
        let lv_view = match mode {
            ViewMode::Details => LV_VIEW_DETAILS,
            ViewMode::List => LV_VIEW_LIST,
            ViewMode::SmallIcons => LV_VIEW_SMALLICON,
            ViewMode::LargeIcons => LV_VIEW_ICON,
        };
        // SAFETY: `self.hwnd` is a valid ComCtl32 v6 ListView.
        unsafe {
            let _ = SendMessageW(self.hwnd, LVM_SETVIEW, WPARAM(lv_view as usize), LPARAM(0));
        }
    }

    /// Inserts Details-view columns `(header, width_px, right_aligned)`.
    pub fn set_columns(&self, cols: &[(&str, i32, bool)]) {
        for (i, &(label, width, right)) in cols.iter().enumerate() {
            let mut wide = to_wide(label);
            let mut col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT | LVCF_SUBITEM,
                fmt: if right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: width,
                pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                iSubItem: i as i32,
                ..LVCOLUMNW::default()
            };
            // SAFETY: `col` and `wide` stay alive for the synchronous `SendMessageW` call.
            unsafe {
                let _ = SendMessageW(
                    self.hwnd,
                    LVM_INSERTCOLUMNW,
                    WPARAM(i),
                    LPARAM(std::ptr::from_mut(&mut col) as isize),
                );
            }
        }
    }

    /// Changes the title of an existing column.
    pub fn set_column_title(&self, index: usize, title: &str) {
        let mut wide = to_wide(title);
        let mut column = LVCOLUMNW {
            mask: LVCF_TEXT,
            pszText: windows::core::PWSTR(wide.as_mut_ptr()),
            ..LVCOLUMNW::default()
        };
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                LVM_SETCOLUMNW,
                WPARAM(index),
                LPARAM(std::ptr::from_mut(&mut column) as isize),
            );
        }
    }

    /// Writes `text` into the buffer offered by `LVN_GETDISPINFOW`, shortening it if needed.
    pub fn write_cell_text(lvdi: &mut NMLVDISPINFOW, text: &str) {
        let capacity = usize::try_from(lvdi.item.cchTextMax).unwrap_or(0);
        if lvdi.item.pszText.is_null() || capacity == 0 {
            return;
        }
        let buffer = unsafe { std::slice::from_raw_parts_mut(lvdi.item.pszText.0, capacity) };
        let mut length = 0;
        for (slot, unit) in buffer[..capacity - 1].iter_mut().zip(text.encode_utf16()) {
            *slot = unit;
            length += 1;
        }
        buffer[length] = 0;
    }

    /// Clears selection, selects and focuses `row`, and optionally scrolls it into view.
    pub fn set_focus_and_select(&self, row: usize, ensure_visible: bool) {
        let both = LVIS_SELECTED.0 | LVIS_FOCUSED.0;
        self.set_item_state_raw(-1, 0, both);
        if let Ok(idx) = i32::try_from(row) {
            self.set_item_state_raw(idx, both, both);
            if ensure_visible {
                // SAFETY: `self.hwnd` is valid; `LPARAM(0)` ensures full visibility.
                unsafe {
                    let _ = SendMessageW(self.hwnd, LVM_ENSUREVISIBLE, WPARAM(row), LPARAM(0));
                }
            }
        }
    }

    /// Moves the focus to `row` without changing which rows are selected.
    pub fn set_focus_only(&self, row: usize) {
        if let Ok(idx) = i32::try_from(row) {
            // Clearing first makes Windows report the focus even when the row number is the same.
            self.set_item_state_raw(-1, 0, LVIS_FOCUSED.0);
            self.set_item_state_raw(idx, LVIS_FOCUSED.0, LVIS_FOCUSED.0);
            unsafe {
                let _ = SendMessageW(self.hwnd, LVM_ENSUREVISIBLE, WPARAM(row), LPARAM(0));
            }
        }
    }

    /// Returns the currently focused row index, if any.
    #[must_use]
    pub fn focused_row(&self) -> Option<usize> {
        // SAFETY: `self.hwnd` is a valid ListView.
        let res = unsafe {
            SendMessageW(
                self.hwnd,
                LVM_GETNEXTITEM,
                WPARAM(usize::MAX),
                LPARAM(LVNI_FOCUSED as isize),
            )
        };
        usize::try_from(res.0).ok()
    }

    /// Returns all currently selected row indices reported by the ListView.
    #[must_use]
    pub fn selected_rows(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut cur = -1isize;
        loop {
            // SAFETY: `self.hwnd` is a valid ListView.
            let next = unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_GETNEXTITEM,
                    WPARAM(cur as usize),
                    LPARAM(LVNI_SELECTED as isize),
                )
            }
            .0;
            if next < 0 {
                break;
            }
            rows.push(next as usize);
            cur = next;
        }
        rows
    }

    /// Always edit the actual on-disk name, even when extensions are hidden in the list.
    pub fn begin_rename(&self, row: usize, name: &str, is_dir: bool) {
        // SAFETY: The list must have keyboard focus before starting the native editor.
        let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(self.hwnd) };
        // SAFETY: `self.hwnd` is valid; `LVM_EDITLABELW` returns the inline edit HWND.
        let edit_raw = unsafe { SendMessageW(self.hwnd, LVM_EDITLABELW, WPARAM(row), LPARAM(0)) }.0;
        let edit_hwnd = if edit_raw != 0 {
            HWND(edit_raw as *mut _)
        } else {
            // SAFETY: Fallback query for active inline edit control.
            let h = unsafe { SendMessageW(self.hwnd, LVM_GETEDITCONTROL, WPARAM(0), LPARAM(0)) }.0;
            HWND(h as *mut _)
        };
        if edit_hwnd.0.is_null() {
            return;
        }
        let _ = set_accessible_name(edit_hwnd, "Rename item");
        let wide = to_wide(name);
        // SAFETY: The edit copies the actual label before the temporary buffer is dropped.
        let _ = unsafe { SetWindowTextW(edit_hwnd, PCWSTR(wide.as_ptr())) };
        let stem_utf16_len = match name.rfind('.') {
            Some(dot_byte) if !is_dir && dot_byte > 0 => name[..dot_byte].encode_utf16().count(),
            _ => name.encode_utf16().count(),
        };
        // SAFETY: Selects characters `0..stem_utf16_len` inside the inline edit box.
        unsafe {
            let _ = SendMessageW(
                edit_hwnd,
                EM_SETSEL,
                WPARAM(0),
                LPARAM(stem_utf16_len as isize),
            );
        }
    }

    /// Clears all virtual items (sets item count to 0).
    pub fn clear(&self) {
        // SAFETY: `self.hwnd` is valid.
        unsafe {
            let _ = SendMessageW(self.hwnd, LVM_DELETEALLITEMS, WPARAM(0), LPARAM(0));
        }
    }

    /// Synchronizes Win32 selection & focus state from a core [`SelectionSet`].
    pub fn sync_selection_from_set(&self, set: &SelectionSet) {
        let len = set.len();
        let selected_count = set.selected_count();
        if selected_count == 0 {
            self.set_item_state_raw(-1, 0, LVIS_SELECTED.0);
        } else if selected_count == len {
            self.set_item_state_raw(-1, LVIS_SELECTED.0, LVIS_SELECTED.0);
        } else {
            self.set_item_state_raw(-1, 0, LVIS_SELECTED.0);
            for row in set.selected_indices() {
                if let Ok(idx) = i32::try_from(row) {
                    self.set_item_state_raw(idx, LVIS_SELECTED.0, LVIS_SELECTED.0);
                }
            }
        }
        if let Some(caret) = set.caret() {
            if let Ok(idx) = i32::try_from(caret) {
                self.set_item_state_raw(idx, LVIS_FOCUSED.0, LVIS_FOCUSED.0);
            }
        }
    }

    /// Fulfills `LVN_GETDISPINFOW` lazily for a single visible row without heap allocations.
    ///
    /// Converts UTC `FILETIME` timestamps to local time with the offset valid on that date and hides
    /// known file extensions when `show_extensions` is `false`.
    pub fn handle_get_disp_info(
        lvdi: &mut NMLVDISPINFOW,
        view: &DirectoryView,
        icons: &mut IconCache,
        dir: &Path,
    ) {
        Self::handle_get_disp_info_with_options(lvdi, view, icons, dir, true);
    }

    /// Variant of [`Self::handle_get_disp_info`] that honors the `show_extensions` setting.
    pub fn handle_get_disp_info_with_options(
        lvdi: &mut NMLVDISPINFOW,
        view: &DirectoryView,
        icons: &mut IconCache,
        dir: &Path,
        show_extensions: bool,
    ) {
        let row = match usize::try_from(lvdi.item.iItem) {
            Ok(r) => r,
            Err(_) => return,
        };
        let Some(entry) = view.visible_entry(row) else {
            return;
        };

        if lvdi.item.iSubItem == 0 && (lvdi.item.mask & LVIF_IMAGE) != Default::default() {
            let is_per_file = !entry.meta.is_dir()
                && (entry.ext.eq_ignore_ascii_case("exe")
                    || entry.ext.eq_ignore_ascii_case("ico")
                    || entry.ext.eq_ignore_ascii_case("lnk")
                    || entry.ext.eq_ignore_ascii_case("cur"));
            let full_path = is_per_file.then(|| dir.join(entry.name));
            lvdi.item.iImage = icons.icon_index(
                entry.ext,
                entry.meta.is_dir(),
                full_path.as_deref(),
                row as u32,
            );
        }

        if (lvdi.item.mask & LVIF_TEXT) != Default::default()
            && !lvdi.item.pszText.is_null()
            && lvdi.item.cchTextMax > 0
        {
            TEXT_SCRATCH.with(|cell| {
                let mut scratch = cell.borrow_mut();
                scratch.clear();
                match lvdi.item.iSubItem {
                    0 => {
                        let display_name =
                            if !show_extensions && !entry.meta.is_dir() && !entry.ext.is_empty() {
                                let trim_len = entry.name.len().saturating_sub(entry.ext.len() + 1);
                                if trim_len > 0 {
                                    &entry.name[..trim_len]
                                } else {
                                    entry.name
                                }
                            } else {
                                entry.name
                            };
                        scratch.extend(display_name.encode_utf16());
                    }
                    1 => {
                        let local_ft = utc_filetime_to_local(entry.meta.modified_ft);
                        format_filetime_utf16(local_ft, &mut scratch);
                    }
                    2 => format_type_utf16(entry.ext, entry.meta.is_dir(), &mut scratch),
                    3 => format_size_utf16(entry.meta.size, entry.meta.is_dir(), &mut scratch),
                    4 => format_attrs_utf16(entry.meta.attributes, &mut scratch),
                    _ => {}
                }
                let max_chars = (lvdi.item.cchTextMax as usize).saturating_sub(1);
                let copy_len = scratch.len().min(max_chars);
                // SAFETY: `pszText` points to a caller-allocated buffer of `cchTextMax` UTF-16 units.
                unsafe {
                    let dst = lvdi.item.pszText.0;
                    std::ptr::copy_nonoverlapping(scratch.as_ptr(), dst, copy_len);
                    *dst.add(copy_len) = 0;
                }
            });
        }
    }

    /// Fulfills `LVN_ODFINDITEMW` type-ahead lookup in O(log N) via [`DirectoryView::find_prefix`].
    #[must_use]
    pub fn handle_od_find_item(find: &NMLVFINDITEMW, view: &DirectoryView) -> isize {
        if find.lvfi.psz.is_null() {
            return -1;
        }
        // SAFETY: `find.lvfi.psz` is a NUL-terminated UTF-16 string supplied by ComCtl32.
        let prefix = unsafe { find.lvfi.psz.to_string() }.unwrap_or_default();
        if prefix.is_empty() {
            return -1;
        }
        let start = usize::try_from(find.iStart).unwrap_or(0);
        view.find_prefix(&prefix, start).map_or(-1, |r| r as isize)
    }

    fn set_item_state_raw(&self, index: i32, state: u32, mask: u32) {
        let mut item = LVITEMW {
            state: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state),
            stateMask: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(mask),
            ..LVITEMW::default()
        };
        // SAFETY: `item` lives on stack for synchronous `LVM_SETITEMSTATE`.
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                LVM_SETITEMSTATE,
                WPARAM(index as usize),
                LPARAM(std::ptr::from_mut(&mut item) as isize),
            );
        }
    }
}

/// UIA override provider supplying O(1) `IGridProvider` over a virtual `LVS_OWNERDATA`
/// `SysListView32` while delegating all other properties and patterns to the native proxy.
#[implement(IRawElementProviderSimple, IGridProvider)]
struct ListViewGridOverrideProvider {
    hwnd: HWND,
}

impl IRawElementProviderSimple_Impl for ListViewGridOverrideProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions(
            ProviderOptions_ServerSideProvider.0 | ProviderOptions_OverrideProvider.0,
        ))
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        if patternid == UIA_GridPatternId {
            // SAFETY: `self` is a valid COM `#[implement]` instance implementing `IGridProvider`.
            unsafe { self.cast() }
        } else {
            Err(Error::empty())
        }
    }

    fn GetPropertyValue(&self, _propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        Ok(VARIANT::default())
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        // SAFETY: Delegates non-overridden properties/patterns/children to native `SysListView32`.
        unsafe { UiaHostProviderFromHwnd(self.hwnd) }
    }
}

impl IGridProvider_Impl for ListViewGridOverrideProvider_Impl {
    fn RowCount(&self) -> windows::core::Result<i32> {
        // SAFETY: `self.hwnd` is a live `SysListView32`; `LVM_GETITEMCOUNT` is O(1).
        let count = unsafe { SendMessageW(self.hwnd, LVM_GETITEMCOUNT, WPARAM(0), LPARAM(0)) }.0;
        Ok(count.max(0) as i32)
    }

    fn ColumnCount(&self) -> windows::core::Result<i32> {
        // SAFETY: Queries header control attached to `SysListView32`.
        let hdr_raw = unsafe { SendMessageW(self.hwnd, LVM_GETHEADER, WPARAM(0), LPARAM(0)) }.0;
        if hdr_raw == 0 {
            return Ok(1);
        }
        // SAFETY: Valid child header HWND; `HDM_GETITEMCOUNT` is O(1).
        let cols = unsafe {
            SendMessageW(
                HWND(hdr_raw as *mut _),
                HDM_GETITEMCOUNT,
                WPARAM(0),
                LPARAM(0),
            )
        }
        .0;
        Ok(cols.max(1) as i32)
    }

    fn GetItem(&self, row: i32, column: i32) -> windows::core::Result<IRawElementProviderSimple> {
        let rows = self.RowCount()?;
        let cols = self.ColumnCount()?;
        if row < 0 || row >= rows || column < 0 || column >= cols {
            return Err(Error::from(E_INVALIDARG));
        }
        let mut buf = vec![0u16; 4096];
        let mut lvi = LVITEMW {
            iSubItem: column,
            pszText: PWSTR(buf.as_mut_ptr()),
            cchTextMax: buf.len() as i32,
            ..LVITEMW::default()
        };
        // SAFETY: Synchronous `LVM_GETITEMTEXTW` into stack buffer; triggers O(1) `LVN_GETDISPINFOW`.
        let len = unsafe {
            SendMessageW(
                self.hwnd,
                LVM_GETITEMTEXTW,
                WPARAM(row as usize),
                LPARAM(std::ptr::from_mut(&mut lvi) as isize),
            )
        }
        .0
        .max(0) as usize;
        let text = from_wide(&buf[..len.min(buf.len())]);
        Ok(ListViewGridCellProvider {
            hwnd: self.hwnd,
            row,
            column,
            text,
        }
        .into())
    }
}

#[implement(IRawElementProviderSimple, IGridItemProvider)]
struct ListViewGridCellProvider {
    hwnd: HWND,
    row: i32,
    column: i32,
    text: String,
}

impl IRawElementProviderSimple_Impl for ListViewGridCellProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        if patternid == UIA_GridItemPatternId {
            // SAFETY: `self` is a valid COM `#[implement]` instance implementing `IGridItemProvider`.
            unsafe { self.cast() }
        } else {
            Err(Error::empty())
        }
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        if propertyid == UIA_NamePropertyId {
            return Ok(VARIANT::from(BSTR::from(self.text.as_str())));
        }
        if propertyid == UIA_ControlTypePropertyId {
            return Ok(VARIANT::from(UIA_DataItemControlTypeId.0));
        }
        if propertyid == UIA_IsContentElementPropertyId
            || propertyid == UIA_IsControlElementPropertyId
        {
            return Ok(VARIANT::from(true));
        }
        Ok(VARIANT::default())
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IGridItemProvider_Impl for ListViewGridCellProvider_Impl {
    fn Row(&self) -> windows::core::Result<i32> {
        Ok(self.row)
    }

    fn Column(&self) -> windows::core::Result<i32> {
        Ok(self.column)
    }

    fn RowSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }

    fn ColumnSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }

    fn ContainingGrid(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Ok(ListViewGridOverrideProvider { hwnd: self.hwnd }.into())
    }
}

unsafe extern "system" fn listview_uia_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _ref_data: usize,
) -> LRESULT {
    if msg == WM_GETOBJECT && (lparam.0 as i32) == UiaRootObjectId {
        let provider: IRawElementProviderSimple = ListViewGridOverrideProvider { hwnd }.into();
        // SAFETY: Returns override provider for `UiaRootObjectId`; UIA owns the returned COM ref.
        return unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &provider) };
    }
    if msg == WM_NCDESTROY {
        // SAFETY: Removes our subclass before window teardown completes.
        let _ =
            unsafe { RemoveWindowSubclass(hwnd, Some(listview_uia_subclass_proc), uid_subclass) };
    }
    // SAFETY: Standard ComCtl32 subclass chain call.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
