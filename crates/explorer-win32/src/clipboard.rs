//! Win32 clipboard `CF_HDROP` + `"Preferred DropEffect"` and Unicode text helpers.

use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, BOOL, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GHND};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_MOVE};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

use crate::window::{from_wide, os_to_wide, to_wide};
use crate::{Win32Error, Win32Result};

/// Clipboard / drag-and-drop file transfer intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropEffect {
    /// Copy files (`Ctrl+C`).
    Copy,
    /// Move/cut files (`Ctrl+X`).
    Move,
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: HWND) -> Win32Result<Self> {
        // SAFETY: `OpenClipboard` accepts any valid or null HWND; paired with `CloseClipboard`.
        unsafe { OpenClipboard(owner) }?;
        Ok(Self)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: Matches successful `OpenClipboard` above.
        let _ = unsafe { CloseClipboard() };
    }
}

/// Places file paths on the Windows clipboard as `CF_HDROP` with `"Preferred DropEffect"`.
pub fn clipboard_copy_files(owner: HWND, paths: &[PathBuf], effect: DropEffect) -> Win32Result<()> {
    if paths.is_empty() {
        return Ok(());
    }

    let payload = allocate_hdrop(paths)?;
    let _guard = ClipboardGuard::open(owner)?;
    // SAFETY: Only clear the clipboard after successfully building the replacement.
    unsafe {
        EmptyClipboard()?;
        SetClipboardData(u32::from(CF_HDROP.0), HANDLE(payload.0 .0))?;
    }
    // SetClipboardData transferred ownership to Windows.
    std::mem::forget(payload);

    set_drop_effect(effect);
    Ok(())
}

struct DropPayload(HGLOBAL);

impl Drop for DropPayload {
    fn drop(&mut self) {
        // SAFETY: Own the allocation until Windows takes it via SetClipboardData.
        let _ = unsafe { GlobalFree(self.0) };
    }
}

fn allocate_hdrop(paths: &[PathBuf]) -> Win32Result<DropPayload> {
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        let mut w = os_to_wide(p.as_os_str());
        wide_list.append(&mut w);
    }
    wide_list.push(0); // Double-NUL terminator required by CF_HDROP.

    let header_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_size + wide_list.len() * std::mem::size_of::<u16>();

    // SAFETY: Allocates movable zero-initialized global memory for `DROPFILES` + UTF-16 paths.
    let payload = DropPayload(unsafe { GlobalAlloc(GHND, total_bytes) }?);
    let hdrop_mem = payload.0;
    // SAFETY: Locks `hdrop_mem` and writes header + UTF-16 buffer within exact allocated bounds.
    unsafe {
        let ptr = GlobalLock(hdrop_mem).cast::<u8>();
        if ptr.is_null() {
            return Err(Win32Error::InvalidInput("GlobalLock failed".to_string()));
        }
        let header = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT::default(),
            fNC: BOOL(0),
            fWide: BOOL(1),
        };
        std::ptr::write_unaligned(ptr.cast::<DROPFILES>(), header);
        std::ptr::copy_nonoverlapping(
            wide_list.as_ptr().cast::<u8>(),
            ptr.add(header_size),
            wide_list.len() * std::mem::size_of::<u16>(),
        );
        let _ = GlobalUnlock(hdrop_mem);
    }
    Ok(payload)
}

fn set_drop_effect(effect: DropEffect) {
    // Also set "Preferred DropEffect" DWORD so Cut vs Copy interoperates with Windows Explorer.
    let fmt_name = to_wide("Preferred DropEffect");
    // SAFETY: Registers or retrieves standard Windows shell clipboard format ID.
    let fmt_id = unsafe { RegisterClipboardFormatW(PCWSTR(fmt_name.as_ptr())) };
    if fmt_id != 0 {
        let effect_val: u32 = match effect {
            DropEffect::Copy => DROPEFFECT_COPY.0,
            DropEffect::Move => DROPEFFECT_MOVE.0,
        };
        // SAFETY: Allocates 4-byte global memory for `Preferred DropEffect` DWORD.
        if let Ok(eff_mem) = unsafe { GlobalAlloc(GHND, std::mem::size_of::<u32>()) } {
            unsafe {
                let ptr = GlobalLock(eff_mem).cast::<u32>();
                if !ptr.is_null() {
                    *ptr = effect_val;
                    let _ = GlobalUnlock(eff_mem);
                    if SetClipboardData(fmt_id, HANDLE(eff_mem.0)).is_err() {
                        let _ = GlobalFree(eff_mem);
                    }
                } else {
                    let _ = GlobalFree(eff_mem);
                }
            }
        }
    }
}

/// Reads `CF_HDROP` file paths and `"Preferred DropEffect"` from the Windows clipboard.
pub fn clipboard_read_files(owner: HWND) -> Win32Result<Option<(Vec<PathBuf>, DropEffect)>> {
    // SAFETY: Read-only format availability check.
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_err() {
        return Ok(None);
    }

    let _guard = ClipboardGuard::open(owner)?;
    // SAFETY: Clipboard is open; returned HANDLE is owned by the clipboard (do NOT free).
    let Ok(handle) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else {
        return Ok(None);
    };
    if handle.0.is_null() {
        return Ok(None);
    }

    let paths = extract_hdrop_paths(HDROP(handle.0));
    if paths.is_empty() {
        return Ok(None);
    }

    let mut effect = DropEffect::Copy;
    let fmt_name = to_wide("Preferred DropEffect");
    // SAFETY: Queries standard registered clipboard format ID.
    let fmt_id = unsafe { RegisterClipboardFormatW(PCWSTR(fmt_name.as_ptr())) };
    if fmt_id != 0 {
        // SAFETY: Retrieves 4-byte preferred drop effect DWORD owned by clipboard.
        if let Ok(eff_h) = unsafe { GetClipboardData(fmt_id) } {
            if !eff_h.0.is_null()
                && unsafe { GlobalSize(HGLOBAL(eff_h.0)) } >= std::mem::size_of::<u32>()
            {
                unsafe {
                    let ptr = GlobalLock(HGLOBAL(eff_h.0)).cast::<u32>();
                    if !ptr.is_null() {
                        let raw = *ptr;
                        let _ = GlobalUnlock(HGLOBAL(eff_h.0));
                        if (raw & DROPEFFECT_MOVE.0) != 0 {
                            effect = DropEffect::Move;
                        }
                    }
                }
            }
        }
    }

    Ok(Some((paths, effect)))
}

/// Returns a number that changes every time the clipboard content changes.
#[must_use]
pub fn clipboard_version() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Empties the clipboard unless something else was copied since `version` was read.
pub fn clear_clipboard_if_unchanged(owner: HWND, version: u32) -> Win32Result<()> {
    let _guard = ClipboardGuard::open(owner)?;
    if clipboard_version() == version {
        unsafe { EmptyClipboard() }?;
    }
    Ok(())
}

/// Copies UTF-16 text (`CF_UNICODETEXT`) to the Windows clipboard.
pub fn clipboard_copy_text(owner: HWND, text: &str) -> Win32Result<()> {
    let wide = to_wide(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    let _guard = ClipboardGuard::open(owner)?;
    // SAFETY: Clipboard is open.
    unsafe { EmptyClipboard() }?;

    // SAFETY: Allocates global memory for NUL-terminated UTF-16 string.
    let mem = unsafe { GlobalAlloc(GHND, byte_len) }?;
    unsafe {
        let ptr = GlobalLock(mem).cast::<u16>();
        if ptr.is_null() {
            let _ = GlobalFree(mem);
            return Err(Win32Error::InvalidInput("GlobalLock failed".to_string()));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(mem);

        if SetClipboardData(u32::from(CF_UNICODETEXT.0), HANDLE(mem.0)).is_err() {
            let _ = GlobalFree(mem);
            return Err(Win32Error::Windows(windows::core::Error::from_win32()));
        }
    }
    Ok(())
}

/// Extracts all file paths from a Win32 `HDROP` handle.
#[must_use]
pub fn extract_hdrop_paths(hdrop: HDROP) -> Vec<PathBuf> {
    // SAFETY: Passing `u32::MAX` queries the number of files in `hdrop`.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    let mut paths = Vec::with_capacity(count as usize);
    for i in 0..count {
        // SAFETY: Queries required character count excluding NUL terminator.
        let len = unsafe { DragQueryFileW(hdrop, i, None) };
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        // SAFETY: Copies path into exact-sized UTF-16 buffer.
        let copied = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) };
        if copied > 0 {
            paths.push(PathBuf::from(from_wide(&buf)));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdrop_payload_roundtrips_through_windows_without_touching_the_clipboard() {
        let paths = vec![
            PathBuf::from(r"C:\test files\एक.txt"),
            PathBuf::from(r"D:\sample.pdf"),
        ];
        let payload = allocate_hdrop(&paths).unwrap();
        assert_eq!(extract_hdrop_paths(HDROP(payload.0 .0)), paths);
    }
}
