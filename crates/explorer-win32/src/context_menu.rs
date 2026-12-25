//! Classic full Windows shell `IContextMenu` / `IContextMenu2` / `IContextMenu3` popup menus
//! with custom `rexplorer` actions and canonical verb interception.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    DefSubclassProc, IContextMenu, IContextMenu2, IContextMenu3, IShellFolder,
    RemoveWindowSubclass, SHBindToParent, SHGetDesktopFolder, SHParseDisplayName,
    SetWindowSubclass, CMF_CANRENAME, CMF_EXPLORE, CMF_NORMAL, CMIC_MASK_PTINVOKE,
    CMINVOKECOMMANDINFOEX, GCS_VERBW, SEE_MASK_UNICODE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, TrackPopupMenuEx, HMENU, MF_SEPARATOR, MF_STRING,
    SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM,
    WM_MENUCHAR,
};

use crate::window::{from_wide, os_to_wide, to_wide};
use crate::Win32Result;

const CMD_FIRST: u32 = 1;
const CMD_LAST: u32 = 0x7FFF;
const CUSTOM_BASE: u32 = 0x8000;
const SUBCLASS_ID: usize = 0x5245_434D; // "RECM"

/// Custom `rexplorer` action appended to the classic Windows shell context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomMenuAction {
    /// Caller-chosen action identifier returned in [`ContextMenuResult::Custom`].
    pub id: u32,
    /// Menu label text (may include `&` mnemonic).
    pub label: String,
}

/// Outcome of displaying a classic context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuResult {
    /// Menu was dismissed without selecting a command.
    None,
    /// A custom `rexplorer` item was chosen.
    Custom(u32),
    /// A canonical shell verb (`open`, `delete`, `rename`, `cut`, `copy`, `paste`, `properties`)
    /// was intercepted so `rexplorer` executes it natively (in-tab / via `UndoStack`).
    InterceptedVerb(String),
    /// A third-party or remaining shell extension command was invoked directly via `IContextMenu`.
    ShellInvoked,
}

/// What the context menu is opened for.
#[derive(Debug, Clone, Copy)]
pub enum ContextMenuTarget<'a> {
    /// The empty area of a folder.
    Background(&'a Path),
    /// One or more filesystem items, not necessarily from the same folder.
    Items(&'a [PathBuf]),
    /// Nothing Windows knows about; only the custom actions are shown.
    Custom,
}

struct SubclassState {
    cm2: Option<IContextMenu2>,
    cm3: Option<IContextMenu3>,
}

unsafe extern "system" fn menu_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    if ref_data != 0 {
        // SAFETY: `ref_data` points to `SubclassState` pinned on `show_classic_context_menu`'s stack
        // for the exact duration that this subclass is installed.
        let state = unsafe { &*(ref_data as *const SubclassState) };
        match msg {
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
                if let Some(ref cm3) = state.cm3 {
                    let mut result = LRESULT(0);
                    // SAFETY: Forwards menu owner-draw/submenu messages to `IContextMenu3`.
                    if unsafe { cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)) }.is_ok()
                    {
                        return result;
                    }
                } else if let Some(ref cm2) = state.cm2 {
                    // SAFETY: Forwards menu messages to `IContextMenu2`.
                    if unsafe { cm2.HandleMenuMsg(msg, wparam, lparam) }.is_ok() {
                        return LRESULT(0);
                    }
                }
            }
            _ => {}
        }
    }
    // SAFETY: Standard ComCtl32 subclass chaining.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Displays the immediate full classic Windows shell context menu (`IContextMenu`) for `target`
/// plus optional `custom_items`.
pub fn show_classic_context_menu(
    owner: HWND,
    target: ContextMenuTarget<'_>,
    screen_pt: POINT,
    custom_items: &[CustomMenuAction],
) -> Win32Result<ContextMenuResult> {
    let cm = match target {
        ContextMenuTarget::Background(folder) => bind_background_menu(owner, folder).ok(),
        ContextMenuTarget::Items(items) => bind_items_menu(owner, items).ok(),
        ContextMenuTarget::Custom => None,
    };
    let flags = match target {
        ContextMenuTarget::Items(_) => CMF_NORMAL | CMF_EXPLORE | CMF_CANRENAME,
        _ => CMF_NORMAL | CMF_EXPLORE,
    };

    // SAFETY: Creates a temporary Win32 popup menu destroyed before returning.
    let hmenu = unsafe { CreatePopupMenu() }?;
    struct MenuGuard(HMENU);
    impl Drop for MenuGuard {
        fn drop(&mut self) {
            // SAFETY: Destroys temporary menu handle once.
            let _ = unsafe { DestroyMenu(self.0) };
        }
    }
    let _menu_guard = MenuGuard(hmenu);

    let mut has_shell_items = false;
    if let Some(ref icm) = cm {
        // SAFETY: Populates `hmenu` with full classic shell context menu items (`1..=0x7FFF`).
        if unsafe { icm.QueryContextMenu(hmenu, 0, CMD_FIRST, CMD_LAST, flags) }.is_ok() {
            has_shell_items = true;
        }
    }

    if !custom_items.is_empty() {
        if has_shell_items {
            // SAFETY: Appends separator to owned `hmenu`.
            let _ = unsafe { AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null()) };
        }
        for (idx, action) in custom_items.iter().enumerate() {
            let wide = to_wide(&action.label);
            let cmd_id = (CUSTOM_BASE as usize) + idx;
            // SAFETY: Appends custom menu string item to owned `hmenu`.
            let _ = unsafe { AppendMenuW(hmenu, MF_STRING, cmd_id, PCWSTR(wide.as_ptr())) };
        }
    }

    let state = SubclassState {
        cm2: cm.as_ref().and_then(|c| c.cast::<IContextMenu2>().ok()),
        cm3: cm.as_ref().and_then(|c| c.cast::<IContextMenu3>().ok()),
    };

    let subclass_installed = if !owner.0.is_null() && (state.cm2.is_some() || state.cm3.is_some()) {
        // SAFETY: `state` remains alive on this stack frame until `RemoveWindowSubclass` below.
        unsafe {
            SetWindowSubclass(
                owner,
                Some(menu_subclass_proc),
                SUBCLASS_ID,
                std::ptr::from_ref(&state) as usize,
            )
        }
        .as_bool()
    } else {
        false
    };

    // SAFETY: Displays modal popup menu returning selected command ID (`TPM_RETURNCMD`).
    let selected = unsafe {
        TrackPopupMenuEx(
            hmenu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            screen_pt.x,
            screen_pt.y,
            owner,
            None,
        )
    };

    if subclass_installed {
        // SAFETY: Removes subclass before `state` drops off stack.
        let _ = unsafe { RemoveWindowSubclass(owner, Some(menu_subclass_proc), SUBCLASS_ID) };
    }

    let cmd = selected.0 as u32;
    if cmd == 0 {
        return Ok(ContextMenuResult::None);
    }

    if cmd >= CUSTOM_BASE {
        let idx = (cmd - CUSTOM_BASE) as usize;
        if let Some(action) = custom_items.get(idx) {
            return Ok(ContextMenuResult::Custom(action.id));
        }
        return Ok(ContextMenuResult::None);
    }

    let Some(ref icm) = cm else {
        return Ok(ContextMenuResult::None);
    };

    let offset = (cmd - CMD_FIRST) as usize;
    if let Some(verb) = query_verb(icm, offset) {
        let lower = verb.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "open" | "delete" | "rename" | "cut" | "copy" | "paste" | "properties"
        ) {
            return Ok(ContextMenuResult::InterceptedVerb(lower));
        }
    }

    let cmi = CMINVOKECOMMANDINFOEX {
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
        hwnd: owner,
        lpVerb: PCSTR(offset as *const u8),
        lpVerbW: PCWSTR(offset as *const u16),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: screen_pt,
        ..CMINVOKECOMMANDINFOEX::default()
    };
    // SAFETY: `cmi` has exact struct size and valid `MAKEINTRESOURCE` verb offset.
    unsafe { icm.InvokeCommand(std::ptr::from_ref(&cmi).cast()) }?;
    Ok(ContextMenuResult::ShellInvoked)
}

fn query_verb(cm: &IContextMenu, offset: usize) -> Option<String> {
    let mut buf = [0u16; 128];
    // SAFETY: `GCS_VERBW` writes NUL-terminated UTF-16 canonical verb into `buf`.
    let res = unsafe {
        cm.GetCommandString(
            offset,
            GCS_VERBW,
            None,
            windows::core::PSTR(buf.as_mut_ptr().cast::<u8>()),
            buf.len() as u32,
        )
    };
    if res.is_ok() {
        let s = from_wide(&buf);
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn bind_background_menu(owner: HWND, folder: &Path) -> Win32Result<IContextMenu> {
    let wide = os_to_wide(folder.as_os_str());
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: Parses `folder` into an owned absolute PIDL freed below.
    unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }?;
    struct PidlGuard(*mut ITEMIDLIST);
    impl Drop for PidlGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Frees PIDL allocated by `SHParseDisplayName`.
                unsafe { CoTaskMemFree(Some(self.0.cast::<c_void>())) };
            }
        }
    }
    let _guard = PidlGuard(pidl);
    // SAFETY: Binds desktop folder to target folder to obtain background `IContextMenu`.
    let desktop: IShellFolder = unsafe { SHGetDesktopFolder() }?;
    let target: IShellFolder = unsafe { desktop.BindToObject(pidl, None) }?;
    let cm: IContextMenu = unsafe { target.CreateViewObject(owner) }?;
    Ok(cm)
}

fn bind_items_menu(owner: HWND, items: &[PathBuf]) -> Win32Result<IContextMenu> {
    let same_folder = items
        .windows(2)
        .all(|pair| pair[0].parent() == pair[1].parent());
    // Bind parent folder + child relative PIDLs for 1..N selected items.
    let mut owned_pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(items.len());
    let mut child_ptrs: Vec<*const ITEMIDLIST> = Vec::with_capacity(items.len());
    let mut parent_folder: Option<IShellFolder> = None;

    for full in items {
        let wide = os_to_wide(full.as_os_str());
        let mut abs_pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: Parses each selected item into an owned absolute PIDL freed below.
        if unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut abs_pidl, 0, None) }
            .is_ok()
            && !abs_pidl.is_null()
        {
            owned_pidls.push(abs_pidl);
            let mut rel_child: *mut ITEMIDLIST = std::ptr::null_mut();
            // SAFETY: `SHBindToParent` returns `IShellFolder` and non-owning pointer inside `abs_pidl`.
            if let Ok(pf) =
                unsafe { SHBindToParent::<IShellFolder>(abs_pidl, Some(&mut rel_child)) }
            {
                if parent_folder.is_none() {
                    parent_folder = Some(pf);
                }
                if !rel_child.is_null() {
                    child_ptrs.push(rel_child.cast_const());
                }
            }
        }
    }

    let result = if !same_folder && !owned_pidls.is_empty() {
        let absolute: Vec<*const ITEMIDLIST> =
            owned_pidls.iter().map(|pidl| pidl.cast_const()).collect();
        unsafe {
            SHGetDesktopFolder().and_then(|desktop| {
                desktop.GetUIObjectOf::<_, IContextMenu>(owner, &absolute, None)
            })
        }
        .map_err(crate::Win32Error::Windows)
    } else if let (Some(pf), false) = (parent_folder, child_ptrs.is_empty()) {
        // SAFETY: All `child_ptrs` remain valid while `owned_pidls` stay allocated.
        unsafe { pf.GetUIObjectOf::<_, IContextMenu>(owner, &child_ptrs, None) }
            .map_err(crate::Win32Error::Windows)
    } else {
        Err(crate::Win32Error::InvalidInput(
            "no valid items for context menu".to_string(),
        ))
    };

    for pidl in owned_pidls {
        // SAFETY: Frees each absolute PIDL allocated by `SHParseDisplayName`.
        unsafe { CoTaskMemFree(Some(pidl.cast::<c_void>())) };
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::ComStaGuard;
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemID};

    fn listed_verbs(items: &[PathBuf]) -> Vec<String> {
        let menu = bind_items_menu(HWND::default(), items).unwrap();
        unsafe {
            let popup = CreatePopupMenu().unwrap();
            menu.QueryContextMenu(popup, 0, CMD_FIRST, CMD_LAST, CMF_NORMAL | CMF_CANRENAME)
                .unwrap();
            let verbs = (0..GetMenuItemCount(popup))
                .map(|index| GetMenuItemID(popup, index))
                .filter(|id| (CMD_FIRST..=CMD_LAST).contains(id))
                .filter_map(|id| query_verb(&menu, (id - CMD_FIRST) as usize))
                .collect();
            let _ = DestroyMenu(popup);
            verbs
        }
    }

    #[test]
    fn menus_offer_the_standard_verbs_for_one_folder_and_for_mixed_folders() {
        let _com = ComStaGuard::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let first = dir.path().join("a.txt");
        let second = nested.join("b.txt");
        std::fs::write(&first, b"a").unwrap();
        std::fs::write(&second, b"b").unwrap();
        for items in [vec![first.clone()], vec![first, second]] {
            let verbs = listed_verbs(&items);
            for verb in ["cut", "copy", "delete", "properties", "rename"] {
                assert!(verbs.iter().any(|v| v == verb), "{verb} missing: {verbs:?}");
            }
        }
    }
}
