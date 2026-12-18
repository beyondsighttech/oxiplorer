//! Accessible native Win32 dialogs: confirmation prompts, folder picker (`IFileOpenDialog`),
//! and single-line text input dialog (for New File / Connect Network Share).

use std::path::PathBuf;

use explorer_win32::window::to_wide;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO,
};

/// Shows a native accessible Yes/No warning confirmation dialog (defaults to No for safety).
#[must_use]
pub fn confirm_destructive_action(owner: HWND, title: &str, prompt: &str) -> bool {
    let t = to_wide(title);
    let p = to_wide(prompt);
    // SAFETY: Valid NUL-terminated UTF-16 strings passed to native Win32 `MessageBoxW`.
    let res = unsafe {
        MessageBoxW(
            owner,
            PCWSTR(p.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    res == IDYES
}

/// Shows the native Windows folder picker (`IFileOpenDialog` with `FOS_PICKFOLDERS`).
#[must_use]
pub fn pick_folder_dialog(owner: HWND, title: &str) -> Option<PathBuf> {
    // SAFETY: Standard Windows COM `FileOpenDialog` on STA thread.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog.SetOptions(opts | FOS_PICKFOLDERS).ok()?;
        let wide_title = to_wide(title);
        let _ = dialog.SetTitle(PCWSTR(wide_title.as_ptr()));
        if dialog.Show(owner).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path_str = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0.cast()));
        path_str.map(PathBuf::from)
    }
}
