//! Accessible native Win32 dialogs: confirmation prompts, folder picker (`IFileOpenDialog`),
//! multi-format Compress dialog (`.zip`, `.7z`, `.tar.zst`, `.tar.gz`, `.tar.xz`, `.tar.bz2`,
//! `.tar`, `.iso`), and Extract dialog (`.zip`, `.7z`, `.rar`, `.iso`, `.tar.*`, `.cab`).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use explorer_core::{
    detect_archive_format, ArchiveFormat, CompressionLevel, RemoteProtocol, RemoteUrl,
};
use explorer_win32::theme::{apply_control_theme, apply_window_theme, detect_theme};
use explorer_win32::uia::set_accessible_name;
use explorer_win32::window::{
    create_ui_font, current_hinstance, delete_font, from_wide, register_window_class, scale_dpi,
    to_wide, window_dpi,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetNextDlgTabItem, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, IsChild, IsWindow,
    MessageBoxW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TranslateMessage, BM_CLICK, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON,
    CBN_SELCHANGE, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, ES_AUTOHSCROLL,
    ES_PASSWORD, GWLP_USERDATA, HMENU, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MSG,
    SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_NCDESTROY,
    WM_SETFOCUS, WM_SETFONT, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CONTROLPARENT, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

/// Result chosen in the accessible Compress Archive dialog.
#[derive(Debug, Clone)]
pub struct CompressDialogResult {
    /// Full destination archive file path.
    pub dest_path: PathBuf,
    /// Selected archive format.
    pub format: ArchiveFormat,
    /// Selected compression level.
    pub level: CompressionLevel,
    /// Optional password for AES-256 ZIP encryption.
    pub password: Option<String>,
}

/// Result chosen in the accessible Extract Archive dialog.
#[derive(Debug, Clone)]
pub struct ExtractDialogResult {
    /// Destination directory where archive contents will be extracted.
    pub dest_dir: PathBuf,
    /// Optional password for encrypted `.zip` archives.
    pub password: Option<String>,
    /// Whether to open the destination folder in OxiPlorer after extraction finishes.
    pub open_after: bool,
}

/// Result chosen in the accessible Protect / Lock Vault dialog (Windows Hello only).
#[derive(Debug, Clone)]
pub struct VaultLockDialogResult {
    /// Whether to delete the unencrypted original after locking.
    pub remove_original: bool,
}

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

/// Shows the native Windows file picker (`IFileOpenDialog`) for selecting a single file to upload.
#[must_use]
pub fn pick_file_dialog(owner: HWND, title: &str) -> Option<PathBuf> {
    // SAFETY: Standard Windows COM `FileOpenDialog` on STA thread.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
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

const COMPRESS_DLG_CLASS: &str = "OxiPlorerCompressDialog";
const EXTRACT_DLG_CLASS: &str = "OxiPlorerExtractDialog";

const ID_DLG_NAME: usize = 7101;
const ID_DLG_FORMAT: usize = 7102;
const ID_DLG_LEVEL: usize = 7103;
const ID_DLG_DEST: usize = 7104;
const ID_DLG_BROWSE: usize = 7105;
const ID_DLG_OPEN_AFTER: usize = 7106;
const ID_DLG_OK: usize = 7107;
const ID_DLG_CANCEL: usize = 7108;
const ID_DLG_PASSWORD: usize = 7109;

struct CompressDlgState {
    hwnd: HWND,
    font: HFONT,
    name_edit: HWND,
    format_combo: HWND,
    level_combo: HWND,
    dest_edit: HWND,
    pass_edit: HWND,
    result: Option<CompressDialogResult>,
    done: bool,
}

/// Shows an accessible modal dialog for compressing files into `.zip`, `.7z`, `.tar.zst`,
/// `.tar.gz`, `.tar.xz`, `.tar.bz2`, `.tar`, or `.iso`.
#[must_use]
pub fn show_compress_dialog(
    owner: HWND,
    default_stem: &str,
    default_dir: &Path,
) -> Option<CompressDialogResult> {
    let _ = register_window_class(COMPRESS_DLG_CLASS, Some(compress_dlg_proc));
    let theme = detect_theme();
    let dpi = window_dpi(owner);
    let w = scale_dpi(480, dpi);
    let h = scale_dpi(320, dpi);
    let (x, y) = center_over_owner(owner, w, h);

    let cls = to_wide(COMPRESS_DLG_CLASS);
    let title = to_wide("Compress Archive - OxiPlorer");
    // SAFETY: Creates modal popup dialog owned by `owner`.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            owner,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_window_theme(hwnd, &theme, false);
    let font = create_ui_font(dpi, 9, false);

    let pad = scale_dpi(14, dpi);
    let lbl_w = scale_dpi(120, dpi);
    let field_x = pad + lbl_w + scale_dpi(8, dpi);
    let field_w = w - field_x - pad - scale_dpi(14, dpi);
    let row_h = scale_dpi(26, dpi);
    let gap = scale_dpi(10, dpi);
    let mut cy = pad;

    create_label(hwnd, "Archive &name:", (pad, cy + 4, lbl_w, row_h), font);
    let initial_name = format!("{default_stem}.zip");
    let name_edit = create_edit(
        hwnd,
        ID_DLG_NAME,
        &initial_name,
        "Archive file name",
        (field_x, cy, field_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + gap;

    create_label(hwnd, "&Format:", (pad, cy + 4, lbl_w, row_h), font);
    let format_combo = create_dropdown(
        hwnd,
        ID_DLG_FORMAT,
        "Archive format",
        (field_x, cy, field_w, scale_dpi(200, dpi)),
        &theme,
        font,
    )?;
    for fmt in ArchiveFormat::creatable_formats() {
        let wlbl = to_wide(fmt.display_name());
        // SAFETY: Adds format entry to owned ComboBox.
        unsafe {
            let _ = SendMessageW(
                format_combo,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(wlbl.as_ptr() as isize),
            );
        }
    }
    // SAFETY: Selects ZIP (index 0) by default.
    let _ = unsafe { SendMessageW(format_combo, CB_SETCURSEL, WPARAM(0), LPARAM(0)) };
    cy += row_h + gap;

    create_label(
        hwnd,
        "Compression &level:",
        (pad, cy + 4, lbl_w, row_h),
        font,
    );
    let level_combo = create_dropdown(
        hwnd,
        ID_DLG_LEVEL,
        "Compression level",
        (field_x, cy, field_w, scale_dpi(150, dpi)),
        &theme,
        font,
    )?;
    for lvl in CompressionLevel::all() {
        let wlbl = to_wide(lvl.display_name());
        // SAFETY: Adds compression level entry to owned ComboBox.
        unsafe {
            let _ = SendMessageW(
                level_combo,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(wlbl.as_ptr() as isize),
            );
        }
    }
    // SAFETY: Selects Normal (index 2) by default.
    let _ = unsafe { SendMessageW(level_combo, CB_SETCURSEL, WPARAM(2), LPARAM(0)) };
    cy += row_h + gap;

    create_label(hwnd, "&Destination:", (pad, cy + 4, lbl_w, row_h), font);
    let browse_w = scale_dpi(78, dpi);
    let dest_edit = create_edit(
        hwnd,
        ID_DLG_DEST,
        &default_dir.to_string_lossy(),
        "Destination folder",
        (field_x, cy, field_w - browse_w - 6, row_h),
        &theme,
        font,
    )?;
    create_btn(
        hwnd,
        ID_DLG_BROWSE,
        "&Browse...",
        "Browse destination folder",
        (field_x + field_w - browse_w, cy, browse_w, row_h),
        false,
        &theme,
        font,
    );
    cy += row_h + gap;

    create_label(hwnd, "&Password (ZIP):", (pad, cy + 4, lbl_w, row_h), font);
    let pass_edit = create_password_edit(
        hwnd,
        ID_DLG_PASSWORD,
        "Optional password for AES-256 ZIP encryption",
        (field_x, cy, field_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + scale_dpi(18, dpi);

    let btn_w = scale_dpi(96, dpi);
    let btn_h = scale_dpi(30, dpi);
    create_btn(
        hwnd,
        ID_DLG_OK,
        "&Compress",
        "Compress archive",
        (field_x + field_w - btn_w * 2 - 8, cy, btn_w, btn_h),
        true,
        &theme,
        font,
    );
    create_btn(
        hwnd,
        ID_DLG_CANCEL,
        "Cancel",
        "Cancel",
        (field_x + field_w - btn_w, cy, btn_w, btn_h),
        false,
        &theme,
        font,
    );

    let state = Rc::new(RefCell::new(CompressDlgState {
        hwnd,
        font,
        name_edit,
        format_combo,
        level_combo,
        dest_edit,
        pass_edit,
        result: None,
        done: false,
    }));
    let ptr = Rc::into_raw(Rc::clone(&state));
    // SAFETY: Stores `Rc<RefCell<CompressDlgState>>` in `GWLP_USERDATA`; reclaimed on `WM_NCDESTROY`.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(name_edit);
    }

    run_modal_loop(
        owner,
        hwnd,
        || state.borrow().done,
        || {
            compress_commit(&state);
        },
    );

    let out = state.borrow_mut().result.take();
    out
}

fn compress_commit(state: &Rc<RefCell<CompressDlgState>>) {
    let maybe = state.try_borrow().ok().map(|s| {
        let name = read_edit_text(s.name_edit);
        let dest = read_edit_text(s.dest_edit);
        let pw = read_edit_text(s.pass_edit);
        let password = (!pw.is_empty()).then_some(pw);
        // SAFETY: Queries selected ComboBox indices.
        let fmt_idx = unsafe { SendMessageW(s.format_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)) }
            .0
            .max(0) as usize;
        let lvl_idx = unsafe { SendMessageW(s.level_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)) }
            .0
            .max(0) as usize;
        let format = ArchiveFormat::creatable_formats()
            .get(fmt_idx)
            .copied()
            .unwrap_or(ArchiveFormat::Zip);
        let level = CompressionLevel::all()
            .get(lvl_idx)
            .copied()
            .unwrap_or(CompressionLevel::Normal);
        (s.hwnd, name, dest, format, level, password)
    });
    let Some((hwnd, raw_name, raw_dest, format, level, password)) = maybe else {
        return;
    };
    let trimmed_name = raw_name.trim();
    if trimmed_name.is_empty() {
        return;
    }
    let ext = format.extension();
    let final_name = if trimmed_name
        .to_ascii_lowercase()
        .ends_with(&format!(".{ext}"))
    {
        trimmed_name.to_string()
    } else {
        format!("{trimmed_name}.{ext}")
    };
    let dest_dir = PathBuf::from(raw_dest.trim());
    if let Ok(mut s) = state.try_borrow_mut() {
        s.result = Some(CompressDialogResult {
            dest_path: dest_dir.join(final_name),
            format,
            level,
            password,
        });
        s.done = true;
    }
    // SAFETY: Closes modal dialog after capturing result.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn clone_compress_state(hwnd: HWND) -> Option<Rc<RefCell<CompressDlgState>>> {
    // SAFETY: Reads `Rc<RefCell<CompressDlgState>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<CompressDlgState>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state during dispatch.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn compress_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<CompressDlgState>>` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<CompressDlgState>) };
            if let Ok(mut s) = rc.try_borrow_mut() {
                s.done = true;
                delete_font(s.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_compress_state(hwnd) {
        match msg {
            WM_SETFOCUS => {
                if let Ok(s) = state_rc.try_borrow() {
                    // SAFETY: Moves dialog focus to first field (Archive name).
                    let _ = unsafe { SetFocus(s.name_edit) };
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                if id == ID_DLG_FORMAT && code == CBN_SELCHANGE as u16 {
                    if let Ok(s) = state_rc.try_borrow() {
                        // SAFETY: Reads selected format index and swaps archive extension in name box.
                        let idx = unsafe {
                            SendMessageW(s.format_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                        }
                        .0
                        .max(0) as usize;
                        if let Some(&fmt) = ArchiveFormat::creatable_formats().get(idx) {
                            let cur = read_edit_text(s.name_edit);
                            let stem = strip_known_archive_ext(cur.trim());
                            let updated = format!("{stem}.{}", fmt.extension());
                            let w = to_wide(&updated);
                            let _ = unsafe { SetWindowTextW(s.name_edit, PCWSTR(w.as_ptr())) };
                        }
                    }
                    return LRESULT(0);
                }
                match id {
                    ID_DLG_BROWSE => {
                        let dest_edit = state_rc.try_borrow().ok().map(|s| s.dest_edit);
                        if let Some(chosen) = pick_folder_dialog(hwnd, "Select destination folder")
                        {
                            if let Some(edit) = dest_edit {
                                let w = to_wide(&chosen.to_string_lossy());
                                // SAFETY: Updates destination Edit text.
                                let _ = unsafe { SetWindowTextW(edit, PCWSTR(w.as_ptr())) };
                            }
                        }
                    }
                    ID_DLG_OK => compress_commit(&state_rc),
                    ID_DLG_CANCEL => {
                        if let Ok(mut s) = state_rc.try_borrow_mut() {
                            s.done = true;
                        }
                        // SAFETY: Destroys modal dialog on Cancel.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut s) = state_rc.try_borrow_mut() {
                    s.done = true;
                }
                // SAFETY: Destroys modal dialog on Close.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct ExtractDlgState {
    hwnd: HWND,
    font: HFONT,
    dest_edit: HWND,
    pass_edit: HWND,
    open_check: HWND,
    result: Option<ExtractDialogResult>,
    done: bool,
}

/// Shows an accessible modal dialog for extracting `.zip`, `.7z`, `.rar`, `.iso`, `.tar.*`, or `.cab`.
#[must_use]
pub fn show_extract_dialog(owner: HWND, archive_path: &Path) -> Option<ExtractDialogResult> {
    let _ = register_window_class(EXTRACT_DLG_CLASS, Some(extract_dlg_proc));
    let theme = detect_theme();
    let dpi = window_dpi(owner);
    let w = scale_dpi(480, dpi);
    let h = scale_dpi(265, dpi);
    let (x, y) = center_over_owner(owner, w, h);

    let cls = to_wide(EXTRACT_DLG_CLASS);
    let title = to_wide("Extract Archive - OxiPlorer");
    // SAFETY: Creates modal popup dialog owned by `owner`.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            owner,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_window_theme(hwnd, &theme, false);
    let font = create_ui_font(dpi, 9, false);

    let pad = scale_dpi(14, dpi);
    let row_h = scale_dpi(26, dpi);
    let inner_w = w - pad * 2 - scale_dpi(14, dpi);
    let mut cy = pad;

    let file_name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| archive_path.display().to_string());
    let fmt_label = detect_archive_format(archive_path)
        .map(ArchiveFormat::display_name)
        .unwrap_or("Archive");
    let info = format!("Archive: {file_name} ({fmt_label})");
    create_label(hwnd, &info, (pad, cy, inner_w, row_h), font);
    cy += row_h + scale_dpi(6, dpi);

    create_label(
        hwnd,
        "&Extract to folder:",
        (pad, cy, inner_w, scale_dpi(20, dpi)),
        font,
    );
    cy += scale_dpi(22, dpi);

    let stem = strip_known_archive_ext(&file_name);
    let default_dest = archive_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(stem);
    let browse_w = scale_dpi(82, dpi);
    let dest_edit = create_edit(
        hwnd,
        ID_DLG_DEST,
        &default_dest.to_string_lossy(),
        "Extract destination folder",
        (pad, cy, inner_w - browse_w - 6, row_h),
        &theme,
        font,
    )?;
    create_btn(
        hwnd,
        ID_DLG_BROWSE,
        "&Browse...",
        "Browse extraction folder",
        (pad + inner_w - browse_w, cy, browse_w, row_h),
        false,
        &theme,
        font,
    );
    cy += row_h + scale_dpi(10, dpi);

    let pw_lbl_w = scale_dpi(135, dpi);
    create_label(
        hwnd,
        "&Password (if locked):",
        (pad, cy + 4, pw_lbl_w, row_h),
        font,
    );
    let pass_edit = create_password_edit(
        hwnd,
        ID_DLG_PASSWORD,
        "Archive password if encrypted",
        (pad + pw_lbl_w + 6, cy, inner_w - pw_lbl_w - 6, row_h),
        &theme,
        font,
    )?;
    cy += row_h + scale_dpi(10, dpi);

    let btn_cls = to_wide("BUTTON");
    let chk_lbl = to_wide("&Open extracted folder when complete");
    // SAFETY: Creates accessible checkbox child control.
    let open_check = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(chk_lbl.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_AUTOCHECKBOX as u32)),
            pad,
            cy,
            inner_w,
            scale_dpi(22, dpi),
            hwnd,
            HMENU(ID_DLG_OPEN_AFTER as *mut _),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_control_theme(open_check, &theme);
    let _ = set_accessible_name(open_check, "Open extracted folder when complete");
    // SAFETY: Applies UI font and checks box by default.
    unsafe {
        let _ = SendMessageW(open_check, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        let _ = SendMessageW(open_check, BM_SETCHECK, WPARAM(1), LPARAM(0));
    }
    cy += scale_dpi(32, dpi);

    let btn_w = scale_dpi(96, dpi);
    let btn_h = scale_dpi(30, dpi);
    create_btn(
        hwnd,
        ID_DLG_OK,
        "E&xtract",
        "Extract archive",
        (pad + inner_w - btn_w * 2 - 8, cy, btn_w, btn_h),
        true,
        &theme,
        font,
    );
    create_btn(
        hwnd,
        ID_DLG_CANCEL,
        "Cancel",
        "Cancel",
        (pad + inner_w - btn_w, cy, btn_w, btn_h),
        false,
        &theme,
        font,
    );

    let state = Rc::new(RefCell::new(ExtractDlgState {
        hwnd,
        font,
        dest_edit,
        pass_edit,
        open_check,
        result: None,
        done: false,
    }));
    let ptr = Rc::into_raw(Rc::clone(&state));
    // SAFETY: Stores `Rc<RefCell<ExtractDlgState>>` in `GWLP_USERDATA`; reclaimed on `WM_NCDESTROY`.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(dest_edit);
    }

    run_modal_loop(
        owner,
        hwnd,
        || state.borrow().done,
        || {
            extract_commit(&state);
        },
    );

    let out = state.borrow_mut().result.take();
    out
}

fn extract_commit(state: &Rc<RefCell<ExtractDlgState>>) {
    let maybe = state.try_borrow().ok().map(|s| {
        let dest = read_edit_text(s.dest_edit);
        let pw = read_edit_text(s.pass_edit);
        let password = (!pw.is_empty()).then_some(pw);
        // SAFETY: Queries checkbox state.
        let open_after =
            unsafe { SendMessageW(s.open_check, BM_GETCHECK, WPARAM(0), LPARAM(0)) }.0 != 0;
        (s.hwnd, dest, password, open_after)
    });
    let Some((hwnd, raw_dest, password, open_after)) = maybe else {
        return;
    };
    let trimmed = raw_dest.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(mut s) = state.try_borrow_mut() {
        s.result = Some(ExtractDialogResult {
            dest_dir: PathBuf::from(trimmed),
            password,
            open_after,
        });
        s.done = true;
    }
    // SAFETY: Destroys modal dialog after capturing result.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn clone_extract_state(hwnd: HWND) -> Option<Rc<RefCell<ExtractDlgState>>> {
    // SAFETY: Reads `Rc<RefCell<ExtractDlgState>>` raw pointer from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<ExtractDlgState>;
    // SAFETY: Increments strong count so `WM_NCDESTROY` cannot free state during dispatch.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn extract_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<ExtractDlgState>>` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<ExtractDlgState>) };
            if let Ok(mut s) = rc.try_borrow_mut() {
                s.done = true;
                delete_font(s.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }

    if let Some(state_rc) = clone_extract_state(hwnd) {
        match msg {
            WM_SETFOCUS => {
                if let Ok(s) = state_rc.try_borrow() {
                    // SAFETY: Moves dialog focus to destination folder box.
                    let _ = unsafe { SetFocus(s.dest_edit) };
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_DLG_BROWSE => {
                        let dest_edit = state_rc.try_borrow().ok().map(|s| s.dest_edit);
                        if let Some(chosen) = pick_folder_dialog(hwnd, "Extract archive to folder")
                        {
                            if let Some(edit) = dest_edit {
                                let w = to_wide(&chosen.to_string_lossy());
                                // SAFETY: Updates destination Edit text.
                                let _ = unsafe { SetWindowTextW(edit, PCWSTR(w.as_ptr())) };
                            }
                        }
                    }
                    ID_DLG_OK => extract_commit(&state_rc),
                    ID_DLG_CANCEL => {
                        if let Ok(mut s) = state_rc.try_borrow_mut() {
                            s.done = true;
                        }
                        // SAFETY: Destroys modal dialog on Cancel.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut s) = state_rc.try_borrow_mut() {
                    s.done = true;
                }
                // SAFETY: Destroys modal dialog on Close.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn run_modal_loop<F, C>(owner: HWND, dlg: HWND, is_done: F, on_enter: C)
where
    F: Fn() -> bool,
    C: Fn(),
{
    if !owner.0.is_null() {
        // SAFETY: Disables owner window while modal dialog is active.
        let _ = unsafe { EnableWindow(owner, false) };
    }
    let mut msg = MSG::default();
    while !is_done() && unsafe { IsWindow(dlg) }.as_bool() {
        // SAFETY: Standard Win32 modal dialog message pump.
        let got = unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) };
        if got.0 <= 0 {
            break;
        }
        if msg.message == WM_KEYDOWN
            && (msg.hwnd == dlg || unsafe { IsChild(dlg, msg.hwnd) }.as_bool())
        {
            let vk = msg.wParam.0 as u16;
            if vk == VK_ESCAPE.0 {
                // SAFETY: Closes modal dialog on Escape.
                let _ = unsafe { DestroyWindow(dlg) };
                continue;
            }
            if vk == VK_TAB.0 {
                // SAFETY: Moves focus across WS_TABSTOP controls inside modal dialog.
                let shift = unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 };
                let focused = unsafe { GetFocus() };
                if let Ok(next) = unsafe { GetNextDlgTabItem(dlg, focused, shift) } {
                    if !next.0.is_null() {
                        let _ = unsafe { SetFocus(next) };
                        continue;
                    }
                }
            }
            if vk == VK_RETURN.0 {
                // SAFETY: Activates focused button or commits default action on Enter.
                let focused = unsafe { GetFocus() };
                let id = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(focused) as usize
                };
                if id == ID_DLG_BROWSE || id == ID_DLG_CANCEL {
                    let _ = unsafe { SendMessageW(focused, BM_CLICK, WPARAM(0), LPARAM(0)) };
                } else {
                    on_enter();
                }
                continue;
            }
        }
        // SAFETY: Standard Win32 message dispatch.
        unsafe {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
    if !owner.0.is_null() {
        // SAFETY: Re-enables owner window and restores focus after modal closes.
        unsafe {
            let _ = EnableWindow(owner, true);
            let _ = SetForegroundWindow(owner);
        }
    }
}

fn center_over_owner(owner: HWND, w: i32, h: i32) -> (i32, i32) {
    let mut rc = RECT::default();
    // SAFETY: Queries owner window screen rect for centering.
    if !owner.0.is_null() && unsafe { GetWindowRect(owner, &mut rc) }.is_ok() {
        let x = rc.left + ((rc.right - rc.left) - w) / 2;
        let y = rc.top + ((rc.bottom - rc.top) - h) / 2;
        return (x.max(20), y.max(20));
    }
    (200, 180)
}

fn strip_known_archive_ext(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for ext in [
        ".tar.gz", ".tar.zst", ".tar.xz", ".tar.bz2", ".tgz", ".tzst", ".txz", ".tbz2", ".zip",
        ".7z", ".rar", ".iso", ".tar", ".cab",
    ] {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name.to_string()
}

fn read_edit_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    // SAFETY: Reads UTF-16 text from owned Edit control.
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    from_wide(&buf[..len.min(buf.len())])
}

fn create_label(parent: HWND, text: &str, rect: (i32, i32, i32, i32), font: HFONT) {
    let cls = to_wide("STATIC");
    let w = to_wide(text);
    // SAFETY: Creates child STATIC label and applies UI font.
    if let Ok(h) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    } {
        // SAFETY: Sets font on label.
        unsafe {
            let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
}

fn create_password_edit(
    parent: HWND,
    id: usize,
    acc_name: &str,
    rect: (i32, i32, i32, i32),
    theme: &explorer_win32::theme::ThemeState,
    font: HFONT,
) -> Option<HWND> {
    let cls = to_wide("EDIT");
    let empty = to_wide("");
    // SAFETY: Creates accessible password-masked child EDIT control.
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(empty.as_ptr()),
            WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_TABSTOP.0
                    | WS_BORDER.0
                    | (ES_AUTOHSCROLL as u32)
                    | (ES_PASSWORD as u32),
            ),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_control_theme(h, theme);
    let _ = set_accessible_name(h, acc_name);
    // SAFETY: Sets UI font on password Edit control.
    unsafe {
        let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
    Some(h)
}

fn create_edit(
    parent: HWND,
    id: usize,
    initial: &str,
    acc_name: &str,
    rect: (i32, i32, i32, i32),
    theme: &explorer_win32::theme::ThemeState,
    font: HFONT,
) -> Option<HWND> {
    let cls = to_wide("EDIT");
    let w = to_wide(initial);
    // SAFETY: Creates accessible child EDIT control.
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_BORDER.0 | (ES_AUTOHSCROLL as u32),
            ),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_control_theme(h, theme);
    let _ = set_accessible_name(h, acc_name);
    // SAFETY: Sets UI font on Edit control.
    unsafe {
        let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
    Some(h)
}

fn create_dropdown(
    parent: HWND,
    id: usize,
    acc_name: &str,
    rect: (i32, i32, i32, i32),
    theme: &explorer_win32::theme::ThemeState,
    font: HFONT,
) -> Option<HWND> {
    let cls = to_wide("COMBOBOX");
    let empty = to_wide("");
    // SAFETY: Creates accessible child dropdown ComboBox.
    let h = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(empty.as_ptr()),
            WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | (CBS_DROPDOWNLIST as u32),
            ),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_control_theme(h, theme);
    let _ = set_accessible_name(h, acc_name);
    // SAFETY: Sets UI font on ComboBox.
    unsafe {
        let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
    Some(h)
}

#[allow(clippy::too_many_arguments)]
fn create_btn(
    parent: HWND,
    id: usize,
    text: &str,
    acc_name: &str,
    rect: (i32, i32, i32, i32),
    default_btn: bool,
    theme: &explorer_win32::theme::ThemeState,
    font: HFONT,
) {
    let cls = to_wide("BUTTON");
    let w = to_wide(text);
    let style = WS_CHILD.0
        | WS_VISIBLE.0
        | WS_TABSTOP.0
        | if default_btn {
            BS_DEFPUSHBUTTON as u32
        } else {
            0
        };
    // SAFETY: Creates accessible child pushbutton.
    if let Ok(h) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(w.as_ptr()),
            WINDOW_STYLE(style),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            parent,
            HMENU(id as *mut _),
            current_hinstance(),
            None,
        )
    } {
        apply_control_theme(h, theme);
        let _ = set_accessible_name(h, acc_name);
        // SAFETY: Sets UI font on button.
        unsafe {
            let _ = SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
}

const VAULT_LOCK_DLG_CLASS: &str = "OxiPlorerVaultLockDialog";
const PASS_PROMPT_DLG_CLASS: &str = "OxiPlorerPasswordPromptDialog";
const REMOTE_CONN_DLG_CLASS: &str = "OxiPlorerRemoteConnectDialog";

const ID_VAULT_REMOVE_ORIG: usize = 7203;
const ID_REM_PROTO: usize = 7210;
const ID_REM_HOST: usize = 7211;
const ID_REM_PORT: usize = 7212;
const ID_REM_PATH: usize = 7213;
const ID_REM_USER: usize = 7214;
const ID_REM_PASS: usize = 7215;

struct VaultLockState {
    hwnd: HWND,
    font: HFONT,
    remove_check: HWND,
    result: Option<VaultLockDialogResult>,
    done: bool,
}

/// Shows an accessible modal dialog to encrypt a file or folder with Windows Hello
/// (Windows PIN, biometrics, or Windows password + DPAPI AES-256-GCM).
#[must_use]
pub fn show_vault_lock_dialog(owner: HWND, item_name: &str) -> Option<VaultLockDialogResult> {
    let _ = register_window_class(VAULT_LOCK_DLG_CLASS, Some(vault_lock_dlg_proc));
    let theme = detect_theme();
    let dpi = window_dpi(owner);
    let w = scale_dpi(460, dpi);
    let h = scale_dpi(200, dpi);
    let (x, y) = center_over_owner(owner, w, h);

    let cls = to_wide(VAULT_LOCK_DLG_CLASS);
    let title = to_wide("Protect with Windows Hello - OxiPlorer");
    // SAFETY: Creates modal popup dialog owned by `owner`.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            owner,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_window_theme(hwnd, &theme, false);
    let font = create_ui_font(dpi, 9, false);

    let pad = scale_dpi(14, dpi);
    let row_h = scale_dpi(24, dpi);
    let full_w = w - pad * 2 - scale_dpi(14, dpi);
    let mut cy = pad;

    create_label(
        hwnd,
        &format!("Protect: {item_name}"),
        (pad, cy, full_w, row_h),
        font,
    );
    cy += row_h + scale_dpi(4, dpi);

    create_label(
        hwnd,
        "Encrypts with AES-256-GCM. Unlocking requires your Windows Hello PIN or Windows password.",
        (pad, cy, full_w, scale_dpi(34, dpi)),
        font,
    );
    cy += scale_dpi(40, dpi);

    let btn_cls = to_wide("BUTTON");
    let chk_lbl = to_wide("&Remove unencrypted original after locking");
    // SAFETY: Creates accessible checkbox child control.
    let remove_check = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(chk_lbl.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_AUTOCHECKBOX as u32)),
            pad,
            cy,
            full_w,
            scale_dpi(22, dpi),
            hwnd,
            HMENU(ID_VAULT_REMOVE_ORIG as *mut _),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_control_theme(remove_check, &theme);
    let _ = set_accessible_name(remove_check, "Remove unencrypted original after locking");
    // SAFETY: Applies font and leaves unchecked by default to protect original files from accidental deletion.
    unsafe {
        let _ = SendMessageW(remove_check, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        let _ = SendMessageW(remove_check, BM_SETCHECK, WPARAM(0), LPARAM(0));
    }
    cy += scale_dpi(34, dpi);

    let btn_w = scale_dpi(100, dpi);
    let btn_h = scale_dpi(30, dpi);
    create_btn(
        hwnd,
        ID_DLG_OK,
        "&Protect",
        "Protect with Windows Hello",
        (pad + full_w - btn_w * 2 - 8, cy, btn_w, btn_h),
        true,
        &theme,
        font,
    );
    create_btn(
        hwnd,
        ID_DLG_CANCEL,
        "Cancel",
        "Cancel",
        (pad + full_w - btn_w, cy, btn_w, btn_h),
        false,
        &theme,
        font,
    );

    let state = Rc::new(RefCell::new(VaultLockState {
        hwnd,
        font,
        remove_check,
        result: None,
        done: false,
    }));
    let ptr = Rc::into_raw(Rc::clone(&state));
    // SAFETY: Stores `Rc<RefCell<VaultLockState>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(remove_check);
    }

    run_modal_loop(
        owner,
        hwnd,
        || state.borrow().done,
        || vault_lock_commit(&state),
    );
    let out = state.borrow_mut().result.take();
    out
}

fn vault_lock_commit(state: &Rc<RefCell<VaultLockState>>) {
    let maybe = state.try_borrow().ok().map(|s| {
        // SAFETY: Queries checkbox state.
        let remove_original =
            unsafe { SendMessageW(s.remove_check, BM_GETCHECK, WPARAM(0), LPARAM(0)) }.0 != 0;
        (s.hwnd, remove_original)
    });
    let Some((hwnd, remove_original)) = maybe else {
        return;
    };
    if let Ok(mut s) = state.try_borrow_mut() {
        s.result = Some(VaultLockDialogResult { remove_original });
        s.done = true;
    }
    // SAFETY: Closes modal dialog.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn clone_vault_lock_state(hwnd: HWND) -> Option<Rc<RefCell<VaultLockState>>> {
    // SAFETY: Reads `Rc<RefCell<VaultLockState>>` from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<VaultLockState>;
    // SAFETY: Increments strong count for this message frame.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn vault_lock_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<VaultLockState>>` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<VaultLockState>) };
            if let Ok(mut s) = rc.try_borrow_mut() {
                s.done = true;
                delete_font(s.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }
    if let Some(state_rc) = clone_vault_lock_state(hwnd) {
        match msg {
            WM_SETFOCUS => {
                if let Ok(s) = state_rc.try_borrow() {
                    // SAFETY: Focuses checkbox control.
                    let _ = unsafe { SetFocus(s.remove_check) };
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_DLG_OK => vault_lock_commit(&state_rc),
                    ID_DLG_CANCEL => {
                        if let Ok(mut s) = state_rc.try_borrow_mut() {
                            s.done = true;
                        }
                        // SAFETY: Destroys modal dialog.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut s) = state_rc.try_borrow_mut() {
                    s.done = true;
                }
                // SAFETY: Destroys modal dialog.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct PassPromptState {
    hwnd: HWND,
    font: HFONT,
    pass_edit: HWND,
    result: Option<String>,
    done: bool,
}

/// Shows an accessible masked password prompt dialog.
#[must_use]
pub fn show_password_prompt_dialog(owner: HWND, title_str: &str, prompt: &str) -> Option<String> {
    let _ = register_window_class(PASS_PROMPT_DLG_CLASS, Some(pass_prompt_dlg_proc));
    let theme = detect_theme();
    let dpi = window_dpi(owner);
    let w = scale_dpi(420, dpi);
    let h = scale_dpi(170, dpi);
    let (x, y) = center_over_owner(owner, w, h);

    let cls = to_wide(PASS_PROMPT_DLG_CLASS);
    let title = to_wide(title_str);
    // SAFETY: Creates modal popup password prompt owned by `owner`.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            owner,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_window_theme(hwnd, &theme, false);
    let font = create_ui_font(dpi, 9, false);

    let pad = scale_dpi(14, dpi);
    let inner_w = w - pad * 2 - scale_dpi(14, dpi);
    let row_h = scale_dpi(26, dpi);

    create_label(hwnd, prompt, (pad, pad, inner_w, scale_dpi(22, dpi)), font);
    let pass_edit = create_password_edit(
        hwnd,
        ID_DLG_PASSWORD,
        "Password",
        (pad, pad + scale_dpi(26, dpi), inner_w, row_h),
        &theme,
        font,
    )?;

    let btn_y = pad + scale_dpi(66, dpi);
    let btn_w = scale_dpi(90, dpi);
    let btn_h = scale_dpi(28, dpi);
    create_btn(
        hwnd,
        ID_DLG_OK,
        "&Unlock",
        "Unlock",
        (pad + inner_w - btn_w * 2 - 8, btn_y, btn_w, btn_h),
        true,
        &theme,
        font,
    );
    create_btn(
        hwnd,
        ID_DLG_CANCEL,
        "Cancel",
        "Cancel",
        (pad + inner_w - btn_w, btn_y, btn_w, btn_h),
        false,
        &theme,
        font,
    );

    let state = Rc::new(RefCell::new(PassPromptState {
        hwnd,
        font,
        pass_edit,
        result: None,
        done: false,
    }));
    let ptr = Rc::into_raw(Rc::clone(&state));
    // SAFETY: Stores `Rc<RefCell<PassPromptState>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(pass_edit);
    }

    run_modal_loop(
        owner,
        hwnd,
        || state.borrow().done,
        || pass_prompt_commit(&state),
    );
    let out = state.borrow_mut().result.take();
    out
}

fn pass_prompt_commit(state: &Rc<RefCell<PassPromptState>>) {
    let maybe = state
        .try_borrow()
        .ok()
        .map(|s| (s.hwnd, read_edit_text(s.pass_edit)));
    let Some((hwnd, pw)) = maybe else {
        return;
    };
    if pw.is_empty() {
        return;
    }
    if let Ok(mut s) = state.try_borrow_mut() {
        s.result = Some(pw);
        s.done = true;
    }
    // SAFETY: Destroys modal dialog.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn clone_pass_prompt_state(hwnd: HWND) -> Option<Rc<RefCell<PassPromptState>>> {
    // SAFETY: Reads `Rc<RefCell<PassPromptState>>` from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<PassPromptState>;
    // SAFETY: Increments strong count for this frame.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn pass_prompt_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<PassPromptState>>` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<PassPromptState>) };
            if let Ok(mut s) = rc.try_borrow_mut() {
                s.done = true;
                delete_font(s.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }
    if let Some(state_rc) = clone_pass_prompt_state(hwnd) {
        match msg {
            WM_SETFOCUS => {
                if let Ok(s) = state_rc.try_borrow() {
                    // SAFETY: Focuses password edit box.
                    let _ = unsafe { SetFocus(s.pass_edit) };
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    ID_DLG_OK => pass_prompt_commit(&state_rc),
                    ID_DLG_CANCEL => {
                        if let Ok(mut s) = state_rc.try_borrow_mut() {
                            s.done = true;
                        }
                        // SAFETY: Destroys modal dialog.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut s) = state_rc.try_borrow_mut() {
                    s.done = true;
                }
                // SAFETY: Destroys modal dialog.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct RemoteConnectState {
    hwnd: HWND,
    font: HFONT,
    proto_combo: HWND,
    host_edit: HWND,
    port_edit: HWND,
    path_edit: HWND,
    user_edit: HWND,
    pass_edit: HWND,
    result: Option<RemoteUrl>,
    done: bool,
}

/// Shows an accessible modal dialog to connect to FTP, FTPS, SFTP, or WebDAV/WebDAVS servers.
#[must_use]
pub fn show_remote_connect_dialog(owner: HWND) -> Option<RemoteUrl> {
    let _ = register_window_class(REMOTE_CONN_DLG_CLASS, Some(remote_connect_dlg_proc));
    let theme = detect_theme();
    let dpi = window_dpi(owner);
    let w = scale_dpi(480, dpi);
    let h = scale_dpi(340, dpi);
    let (x, y) = center_over_owner(owner, w, h);

    let cls = to_wide(REMOTE_CONN_DLG_CLASS);
    let title = to_wide("Connect to FTP / SFTP / WebDAV - OxiPlorer");
    // SAFETY: Creates modal popup dialog owned by `owner`.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            owner,
            HMENU::default(),
            current_hinstance(),
            None,
        )
    }
    .ok()?;
    apply_window_theme(hwnd, &theme, false);
    let font = create_ui_font(dpi, 9, false);

    let pad = scale_dpi(14, dpi);
    let lbl_w = scale_dpi(110, dpi);
    let field_x = pad + lbl_w + 8;
    let field_w = w - field_x - pad - scale_dpi(14, dpi);
    let row_h = scale_dpi(26, dpi);
    let gap = scale_dpi(10, dpi);
    let mut cy = pad;

    create_label(hwnd, "&Protocol:", (pad, cy + 4, lbl_w, row_h), font);
    let proto_combo = create_dropdown(
        hwnd,
        ID_REM_PROTO,
        "Remote protocol",
        (field_x, cy, field_w, scale_dpi(160, dpi)),
        &theme,
        font,
    )?;
    for lbl in [
        "SFTP (SSH File Transfer - port 22)",
        "FTP (File Transfer Protocol - port 21)",
        "FTPS (FTP over TLS - port 990)",
        "WebDAV (HTTPS - port 443)",
        "WebDAV (HTTP - port 80)",
    ] {
        let wlbl = to_wide(lbl);
        // SAFETY: Adds protocol option to ComboBox.
        unsafe {
            let _ = SendMessageW(
                proto_combo,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(wlbl.as_ptr() as isize),
            );
        }
    }
    // SAFETY: Selects SFTP by default.
    let _ = unsafe { SendMessageW(proto_combo, CB_SETCURSEL, WPARAM(0), LPARAM(0)) };
    cy += row_h + gap;

    create_label(hwnd, "&Host / Server:", (pad, cy + 4, lbl_w, row_h), font);
    let host_edit = create_edit(
        hwnd,
        ID_REM_HOST,
        "",
        "Server hostname or IP address",
        (field_x, cy, field_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + gap;

    create_label(hwnd, "P&ort (optional):", (pad, cy + 4, lbl_w, row_h), font);
    let port_edit = create_edit(
        hwnd,
        ID_REM_PORT,
        "",
        "Port number (optional)",
        (field_x, cy, scale_dpi(100, dpi), row_h),
        &theme,
        font,
    )?;
    cy += row_h + gap;

    create_label(hwnd, "Remote p&ath:", (pad, cy + 4, lbl_w, row_h), font);
    let path_edit = create_edit(
        hwnd,
        ID_REM_PATH,
        "/",
        "Initial remote directory path",
        (field_x, cy, field_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + gap;

    create_label(hwnd, "&Username:", (pad, cy + 4, lbl_w, row_h), font);
    let user_edit = create_edit(
        hwnd,
        ID_REM_USER,
        "",
        "Username",
        (field_x, cy, field_w, row_h),
        &theme,
        font,
    )?;
    cy += row_h + gap;

    create_label(hwnd, "Pass&word:", (pad, cy + 4, lbl_w, row_h), font);
    let pass_edit = create_password_edit(
        hwnd,
        ID_REM_PASS,
        "Password (FTP/WebDAV only; SFTP uses SSH keys)",
        (field_x, cy, field_w, row_h),
        &theme,
        font,
    )?;
    // SFTP is selected by default and uses OpenSSH key authentication, so disable Password initially.
    // SAFETY: Disables owned child Edit control until FTP/FTPS/WebDAV is selected.
    let _ = unsafe { EnableWindow(pass_edit, false) };
    cy += row_h + scale_dpi(18, dpi);

    let btn_w = scale_dpi(96, dpi);
    let btn_h = scale_dpi(30, dpi);
    create_btn(
        hwnd,
        ID_DLG_OK,
        "&Connect",
        "Connect to remote server",
        (field_x + field_w - btn_w * 2 - 8, cy, btn_w, btn_h),
        true,
        &theme,
        font,
    );
    create_btn(
        hwnd,
        ID_DLG_CANCEL,
        "Cancel",
        "Cancel",
        (field_x + field_w - btn_w, cy, btn_w, btn_h),
        false,
        &theme,
        font,
    );

    let state = Rc::new(RefCell::new(RemoteConnectState {
        hwnd,
        font,
        proto_combo,
        host_edit,
        port_edit,
        path_edit,
        user_edit,
        pass_edit,
        result: None,
        done: false,
    }));
    let ptr = Rc::into_raw(Rc::clone(&state));
    // SAFETY: Stores `Rc<RefCell<RemoteConnectState>>` in `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(host_edit);
    }

    run_modal_loop(
        owner,
        hwnd,
        || state.borrow().done,
        || remote_connect_commit(&state),
    );
    let out = state.borrow_mut().result.take();
    out
}

fn remote_connect_commit(state: &Rc<RefCell<RemoteConnectState>>) {
    let maybe = state.try_borrow().ok().map(|s| {
        // SAFETY: Queries selected protocol index.
        let idx = unsafe { SendMessageW(s.proto_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)) }.0;
        let protocol = match idx {
            1 => RemoteProtocol::Ftp,
            2 => RemoteProtocol::Ftps,
            3 => RemoteProtocol::WebDavs,
            4 => RemoteProtocol::WebDav,
            _ => RemoteProtocol::Sftp,
        };
        let host = read_edit_text(s.host_edit).trim().to_string();
        let port = read_edit_text(s.port_edit).trim().parse::<u16>().ok();
        let raw_path = read_edit_text(s.path_edit).trim().to_string();
        let remote_path = if raw_path.is_empty() {
            "/".to_string()
        } else if raw_path.starts_with('/') {
            raw_path
        } else {
            format!("/{raw_path}")
        };
        let user = read_edit_text(s.user_edit).trim().to_string();
        let pass = read_edit_text(s.pass_edit);
        (
            s.hwnd,
            s.host_edit,
            protocol,
            host,
            port,
            remote_path,
            user,
            pass,
        )
    });
    let Some((hwnd, host_edit, protocol, host, port, remote_path, user, pass)) = maybe else {
        return;
    };
    if host.is_empty() {
        // SAFETY: Focuses host field when empty.
        let _ = unsafe { SetFocus(host_edit) };
        return;
    }
    if let Ok(mut s) = state.try_borrow_mut() {
        s.result = Some(RemoteUrl {
            protocol,
            host,
            port,
            username: (!user.is_empty()).then_some(user),
            password: (!pass.is_empty()).then_some(pass),
            remote_path,
        });
        s.done = true;
    }
    // SAFETY: Destroys modal dialog.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn clone_remote_connect_state(hwnd: HWND) -> Option<Rc<RefCell<RemoteConnectState>>> {
    // SAFETY: Reads `Rc<RefCell<RemoteConnectState>>` from `GWLP_USERDATA`.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<RemoteConnectState>;
    // SAFETY: Increments strong count for this frame.
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn remote_connect_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: Reclaims owned `Rc<RefCell<RemoteConnectState>>` once.
        let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        if raw != 0 {
            let rc = unsafe { Rc::from_raw(raw as *const RefCell<RemoteConnectState>) };
            if let Ok(mut s) = rc.try_borrow_mut() {
                s.done = true;
                delete_font(s.font);
            }
            drop(rc);
        }
        return LRESULT(0);
    }
    if let Some(state_rc) = clone_remote_connect_state(hwnd) {
        match msg {
            WM_SETFOCUS => {
                if let Ok(s) = state_rc.try_borrow() {
                    // SAFETY: Focuses host input box.
                    let _ = unsafe { SetFocus(s.host_edit) };
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                if id == ID_REM_PROTO && code == CBN_SELCHANGE as u16 {
                    if let Ok(s) = state_rc.try_borrow() {
                        // SAFETY: Queries selected protocol index and enables Password only for FTP/FTPS/WebDAV.
                        let idx = unsafe {
                            SendMessageW(s.proto_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                        }
                        .0;
                        let allow_pw = idx != 0;
                        let _ = unsafe { EnableWindow(s.pass_edit, allow_pw) };
                        if !allow_pw {
                            let empty = to_wide("");
                            let _ = unsafe { SetWindowTextW(s.pass_edit, PCWSTR(empty.as_ptr())) };
                        }
                    }
                    return LRESULT(0);
                }
                match id {
                    ID_DLG_OK => remote_connect_commit(&state_rc),
                    ID_DLG_CANCEL => {
                        if let Ok(mut s) = state_rc.try_borrow_mut() {
                            s.done = true;
                        }
                        // SAFETY: Destroys modal dialog.
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut s) = state_rc.try_borrow_mut() {
                    s.done = true;
                }
                // SAFETY: Destroys modal dialog.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: Standard default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
