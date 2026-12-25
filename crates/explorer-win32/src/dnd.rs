//! OLE COM `IDropTarget` implementation accepting `CF_HDROP` file drops onto Win32 windows.

use std::cell::Cell;
use std::path::PathBuf;

use windows::core::{implement, Result as CoreResult};
use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::HDROP;

use crate::clipboard::extract_hdrop_paths;
use crate::Win32Result;

/// Callback invoked when files are dropped: `(paths, is_move)`. Returns whether they were taken.
pub type DropCallback = Box<dyn Fn(Vec<PathBuf>, bool) -> bool + 'static>;
/// Callback that tells whether the window can receive files right now.
pub type AcceptCallback = Box<dyn Fn() -> bool + 'static>;

#[implement(IDropTarget)]
struct FileDropTarget {
    on_drop: DropCallback,
    can_accept: AcceptCallback,
    has_files: Cell<bool>,
}

fn pick_effect(grf_key_state: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT) -> DROPEFFECT {
    let shift_move = (grf_key_state & MK_SHIFT) != MODIFIERKEYS_FLAGS(0)
        && (grf_key_state & MK_CONTROL) == MODIFIERKEYS_FLAGS(0)
        && (allowed & DROPEFFECT_MOVE) != DROPEFFECT_NONE;
    if shift_move {
        DROPEFFECT_MOVE
    } else if (allowed & DROPEFFECT_COPY) != DROPEFFECT_NONE {
        DROPEFFECT_COPY
    } else if (allowed & DROPEFFECT_MOVE) != DROPEFFECT_NONE {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_NONE
    }
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

impl IDropTarget_Impl for FileDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> CoreResult<()> {
        let mut eff = DROPEFFECT_NONE;
        if let Some(obj) = pdataobj {
            let fmt = hdrop_format();
            // SAFETY: Read-only OLE format query.
            let has_files = unsafe { obj.QueryGetData(&fmt) }.is_ok();
            self.has_files.set(has_files);
            if has_files && (self.can_accept)() && !pdweffect.is_null() {
                // SAFETY: `pdweffect` is provided by OLE caller as non-null in/out pointer.
                eff = pick_effect(grfkeystate, unsafe { *pdweffect });
            }
        }
        if !pdweffect.is_null() {
            // SAFETY: Valid caller-owned out parameter.
            unsafe { *pdweffect = eff };
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> CoreResult<()> {
        if !pdweffect.is_null() {
            // SAFETY: Valid caller-owned in/out parameter.
            unsafe {
                *pdweffect = if self.has_files.get() && (self.can_accept)() {
                    pick_effect(grfkeystate, *pdweffect)
                } else {
                    DROPEFFECT_NONE
                };
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> CoreResult<()> {
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> CoreResult<()> {
        let allowed = if !pdweffect.is_null() {
            // SAFETY: Valid caller-owned in/out parameter.
            unsafe { *pdweffect }
        } else {
            DROPEFFECT_COPY
        };
        let chosen = pick_effect(grfkeystate, allowed);
        let mut taken = false;
        if let Some(obj) = pdataobj {
            let fmt = hdrop_format();
            // SAFETY: Acquires `STGMEDIUM` containing `CF_HDROP`, released unconditionally below.
            if let Ok(mut medium) = unsafe { obj.GetData(&fmt) } {
                // SAFETY: `tymed == TYMED_HGLOBAL` holds a valid `HGLOBAL` (`HDROP`).
                let hglobal = unsafe { medium.u.hGlobal };
                if !hglobal.0.is_null() {
                    let paths = extract_hdrop_paths(HDROP(hglobal.0));
                    taken = !paths.is_empty()
                        && chosen != DROPEFFECT_NONE
                        && (self.can_accept)()
                        && (self.on_drop)(paths, chosen == DROPEFFECT_MOVE);
                }
                // SAFETY: Releases OLE storage medium allocated by `GetData`.
                unsafe { ReleaseStgMedium(&mut medium) };
            }
        }
        if !pdweffect.is_null() {
            // The window moves files itself, so a move must not be reported: the source would
            // otherwise delete the originals.
            // SAFETY: Reports performed drop effect back to drag source.
            unsafe {
                *pdweffect = if taken && chosen == DROPEFFECT_COPY {
                    DROPEFFECT_COPY
                } else {
                    DROPEFFECT_NONE
                };
            }
        }
        Ok(())
    }
}

/// Registers an OLE COM `IDropTarget` accepting `CF_HDROP` drops on `hwnd`.
///
/// Requires `ComStaGuard::init()` (`OleInitialize`) on the current thread.
pub fn register_drop_target(
    hwnd: HWND,
    on_drop: DropCallback,
    can_accept: AcceptCallback,
) -> Win32Result<()> {
    let target: IDropTarget = FileDropTarget {
        on_drop,
        can_accept,
        has_files: Cell::new(false),
    }
    .into();
    // SAFETY: `hwnd` is a valid window created on this OLE STA thread.
    unsafe { RegisterDragDrop(hwnd, &target) }?;
    Ok(())
}

/// Revokes a previously registered OLE drop target on `hwnd`.
pub fn revoke_drop_target(hwnd: HWND) {
    if !hwnd.0.is_null() {
        // SAFETY: Safe cleanup for registered drop target HWND.
        let _ = unsafe { RevokeDragDrop(hwnd) };
    }
}
