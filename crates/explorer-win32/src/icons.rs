//! Lazy viewport-only Windows system icon cache (`SHGetFileInfoW` + shared system `HIMAGELIST`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::UI::Controls::HIMAGELIST;
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, SHFILEINFOW, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES,
};

use crate::window::{os_to_wide, to_wide, ComStaGuard};
use crate::Win32Result;

struct IconRequest {
    path: PathBuf,
    row_hint: u32,
}

struct IconReply {
    path: PathBuf,
    icon_index: i32,
    row_hint: u32,
}

/// Caches shared Windows system image list icon indices by extension (zero disk I/O) and
/// resolves per-file icons (`.exe`, `.ico`, `.lnk`, `.cur`) asynchronously for visible rows.
pub struct IconCache {
    small_list: HIMAGELIST,
    large_list: HIMAGELIST,
    folder_index: i32,
    generic_file_index: i32,
    ext_cache: HashMap<String, i32>,
    path_cache: HashMap<PathBuf, i32>,
    pending_paths: HashSet<PathBuf>,
    req_tx: Sender<IconRequest>,
    rep_rx: Receiver<IconReply>,
}

impl IconCache {
    /// Acquires the shared system Small/Large `HIMAGELIST` handles and starts the low-priority
    /// per-file icon worker.
    pub fn new(on_icon_ready: Arc<dyn Fn(u32) + Send + Sync>) -> Win32Result<Self> {
        let (small_list, generic_file_index) = query_system_image_list(true);
        let (large_list, _) = query_system_image_list(false);
        let folder_index = query_ext_icon_index("folder", true);

        let (req_tx, req_rx) = bounded::<IconRequest>(256);
        let (rep_tx, rep_rx) = unbounded::<IconReply>();

        let _ = thread::Builder::new()
            .name("rexplorer-icons".to_string())
            .spawn(move || {
                let _com = ComStaGuard::init();
                while let Ok(req) = req_rx.recv() {
                    if let Some(idx) = query_path_icon_index(&req.path) {
                        let row = req.row_hint;
                        if rep_tx
                            .send(IconReply {
                                path: req.path,
                                icon_index: idx,
                                row_hint: row,
                            })
                            .is_ok()
                        {
                            on_icon_ready(row);
                        }
                    }
                }
            });

        Ok(Self {
            small_list,
            large_list,
            folder_index,
            generic_file_index,
            ext_cache: HashMap::with_capacity(128),
            path_cache: HashMap::with_capacity(256),
            pending_paths: HashSet::new(),
            req_tx,
            rep_rx,
        })
    }

    /// Returns the shared Windows small system `HIMAGELIST` (do NOT destroy; use `LVS_SHAREIMAGELISTS`).
    #[must_use]
    pub const fn small_image_list(&self) -> HIMAGELIST {
        self.small_list
    }

    /// Returns the shared Windows large system `HIMAGELIST` (do NOT destroy; use `LVS_SHAREIMAGELISTS`).
    #[must_use]
    pub const fn large_image_list(&self) -> HIMAGELIST {
        self.large_list
    }

    /// Returns the system icon index for an entry immediately without blocking on disk I/O.
    ///
    /// For `.exe`/`.ico`/`.lnk`/`.cur`, returns the extension icon immediately and queues an
    /// asynchronous per-file lookup for `row_hint` when `full_path` is provided.
    pub fn icon_index(
        &mut self,
        ext: &str,
        is_dir: bool,
        full_path: Option<&Path>,
        row_hint: u32,
    ) -> i32 {
        if is_dir {
            return self.folder_index;
        }
        if ext.is_empty() {
            return self.generic_file_index;
        }

        let lower = ext.to_ascii_lowercase();
        let is_per_file = matches!(lower.as_str(), "exe" | "ico" | "lnk" | "cur");
        if is_per_file {
            if let Some(path) = full_path {
                if let Some(&idx) = self.path_cache.get(path) {
                    return idx;
                }
                if !self.pending_paths.contains(path) {
                    let owned = path.to_path_buf();
                    if self
                        .req_tx
                        .try_send(IconRequest {
                            path: owned.clone(),
                            row_hint,
                        })
                        .is_ok()
                    {
                        self.pending_paths.insert(owned);
                    }
                }
            }
        }

        if let Some(&idx) = self.ext_cache.get(&lower) {
            return idx;
        }
        let idx = query_ext_icon_index(&lower, false);
        self.ext_cache.insert(lower, idx);
        idx
    }

    /// Drains newly resolved per-file icons and returns the visible row indices to repaint.
    pub fn poll_ready_updates(&mut self) -> Vec<u32> {
        let mut rows = Vec::new();
        while let Ok(rep) = self.rep_rx.try_recv() {
            self.pending_paths.remove(&rep.path);
            if self.path_cache.len() > 4096 {
                self.path_cache.clear();
            }
            self.path_cache.insert(rep.path, rep.icon_index);
            rows.push(rep.row_hint);
        }
        rows
    }
}

fn query_system_image_list(small: bool) -> (HIMAGELIST, i32) {
    let wide = to_wide("file.txt");
    let mut sfi = SHFILEINFOW::default();
    let size_flag = if small {
        SHGFI_SMALLICON
    } else {
        SHGFI_LARGEICON
    };
    // SAFETY: `wide` is NUL-terminated UTF-16 and `sfi` has exact struct size; `SHGFI_SYSICONINDEX`
    // returns a non-owning handle to the process-shared system image list.
    let raw = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES | size_flag,
        )
    };
    (HIMAGELIST(raw as isize), sfi.iIcon)
}

fn query_ext_icon_index(ext: &str, is_dir: bool) -> i32 {
    let sample = if is_dir {
        to_wide("folder")
    } else {
        to_wide(&format!("a.{ext}"))
    };
    let attrs: FILE_FLAGS_AND_ATTRIBUTES = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut sfi = SHFILEINFOW::default();
    // SAFETY: `sample` is NUL-terminated UTF-16 and `SHGFI_USEFILEATTRIBUTES` avoids touching disk.
    let raw = unsafe {
        SHGetFileInfoW(
            PCWSTR(sample.as_ptr()),
            attrs,
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES | SHGFI_SMALLICON,
        )
    };
    if raw != 0 {
        sfi.iIcon
    } else {
        0
    }
}

fn query_path_icon_index(path: &Path) -> Option<i32> {
    let wide = os_to_wide(path.as_os_str());
    let mut sfi = SHFILEINFOW::default();
    // SAFETY: `wide` is NUL-terminated UTF-16 and `sfi` has exact struct size.
    let raw = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON,
        )
    };
    (raw != 0).then_some(sfi.iIcon)
}
