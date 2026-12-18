//! File operation backend abstraction, deterministic std::fs backend, and Undo/Redo stack.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Error returned by [`FileOpBackend`] operations and [`UndoStack`] transitions.
#[derive(Debug, Error)]
pub enum FileOpError {
    /// Filesystem I/O failure.
    #[error("file operation I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid arguments (empty name, invalid path, etc.).
    #[error("invalid file operation: {0}")]
    InvalidInput(String),
    /// Operation not supported by the current backend or record.
    #[error("unsupported file operation: {0}")]
    Unsupported(String),
    /// User cancelled an interactive shell operation.
    #[error("file operation cancelled")]
    Cancelled,
}

/// Result alias for file operations.
pub type FileOpOutcome<T> = Result<T, FileOpError>;

/// Reversible file operation record stored in [`UndoStack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoRecord {
    /// Entry renamed from `from` to `to`.
    Rename {
        /// Original full path before rename.
        from: PathBuf,
        /// New full path after rename.
        to: PathBuf,
    },
    /// One or more items moved `(from, to)`.
    Move {
        /// Pairs of `(original_path, destination_path)`.
        items: Vec<(PathBuf, PathBuf)>,
    },
    /// Directory created at the given path.
    CreateDir(PathBuf),
    /// File created at the given path.
    CreateFile(PathBuf),
    /// Files/directories created by a copy operation.
    CopyCreated(Vec<PathBuf>),
    /// Entry moved to Recycle Bin (`original` -> `recycle_path`).
    Recycled {
        /// Original full path before recycling.
        original: PathBuf,
        /// Path inside `$Recycle.Bin` holding the recycled data.
        recycle_path: PathBuf,
    },
}

/// Platform-abstracted file operation backend.
///
/// Production UI uses `WindowsShellOpBackend` (`IFileOperation`), while tests use
/// [`StdFsOpBackend`] for deterministic headless execution.
pub trait FileOpBackend {
    /// Copies `sources` into `dest_dir`, returning an [`UndoRecord::CopyCreated`].
    fn copy(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<UndoRecord>;
    /// Moves `sources` into `dest_dir`, returning an [`UndoRecord::Move`].
    fn move_items(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<UndoRecord>;
    /// Renames `source` to `new_name` (basename only), returning an [`UndoRecord::Rename`].
    fn rename(&self, source: &Path, new_name: &str) -> FileOpOutcome<UndoRecord>;
    /// Sends `sources` to the Recycle Bin.
    fn delete_to_recycle(&self, sources: &[PathBuf]) -> FileOpOutcome<Vec<UndoRecord>>;
    /// Permanently deletes `sources`.
    fn delete_permanent(&self, sources: &[PathBuf]) -> FileOpOutcome<()>;
    /// Creates a new directory at `path`.
    fn create_dir(&self, path: &Path) -> FileOpOutcome<UndoRecord>;
    /// Creates an empty file at `path`.
    fn create_file(&self, path: &Path) -> FileOpOutcome<UndoRecord>;
    /// Restores a recycled entry from `recycle_path` back to `original`.
    fn restore_recycled(&self, recycle_path: &Path, original: &Path) -> FileOpOutcome<()>;
}

/// Deterministic `std::fs`-based backend for headless tests and fallback paths.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdFsOpBackend;

impl StdFsOpBackend {
    fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
        let meta = fs::symlink_metadata(src)?;
        if meta.is_dir() {
            fs::create_dir_all(dst)?;
            for entry in fs::read_dir(src)? {
                let entry = entry?;
                Self::copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
            }
        } else {
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(src, dst)?;
        }
        Ok(())
    }

    fn delete_any(path: &Path) -> std::io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn move_one(src: &Path, dst: &Path) -> std::io::Result<()> {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::rename(src, dst) {
            Ok(()) => Ok(()),
            Err(_) => {
                Self::copy_recursive(src, dst)?;
                Self::delete_any(src)
            }
        }
    }
}

impl FileOpBackend for StdFsOpBackend {
    fn copy(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<UndoRecord> {
        fs::create_dir_all(dest_dir)?;
        let mut created = Vec::with_capacity(sources.len());
        for src in sources {
            let name = src.file_name().ok_or_else(|| {
                FileOpError::InvalidInput(format!("no filename: {}", src.display()))
            })?;
            let dst = dest_dir.join(name);
            Self::copy_recursive(src, &dst)?;
            created.push(dst);
        }
        Ok(UndoRecord::CopyCreated(created))
    }

    fn move_items(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<UndoRecord> {
        fs::create_dir_all(dest_dir)?;
        let mut pairs = Vec::with_capacity(sources.len());
        for src in sources {
            let name = src.file_name().ok_or_else(|| {
                FileOpError::InvalidInput(format!("no filename: {}", src.display()))
            })?;
            let dst = dest_dir.join(name);
            Self::move_one(src, &dst)?;
            pairs.push((src.clone(), dst));
        }
        Ok(UndoRecord::Move { items: pairs })
    }

    fn rename(&self, source: &Path, new_name: &str) -> FileOpOutcome<UndoRecord> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() || trimmed.contains(['\\', '/']) {
            return Err(FileOpError::InvalidInput(format!(
                "invalid rename target: {new_name}"
            )));
        }
        let parent = source
            .parent()
            .ok_or_else(|| FileOpError::InvalidInput("cannot rename root path".to_string()))?;
        let dst = parent.join(trimmed);
        fs::rename(source, &dst)?;
        Ok(UndoRecord::Rename {
            from: source.to_path_buf(),
            to: dst,
        })
    }

    fn delete_to_recycle(&self, sources: &[PathBuf]) -> FileOpOutcome<Vec<UndoRecord>> {
        // StdFsOpBackend simulates recycle by permanently removing when no shell is attached.
        self.delete_permanent(sources)?;
        Ok(Vec::new())
    }

    fn delete_permanent(&self, sources: &[PathBuf]) -> FileOpOutcome<()> {
        for src in sources {
            Self::delete_any(src)?;
        }
        Ok(())
    }

    fn create_dir(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::create_dir(path)?;
        Ok(UndoRecord::CreateDir(path.to_path_buf()))
    }

    fn create_file(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        Ok(UndoRecord::CreateFile(path.to_path_buf()))
    }

    fn restore_recycled(&self, recycle_path: &Path, original: &Path) -> FileOpOutcome<()> {
        Self::move_one(recycle_path, original)?;
        Ok(())
    }
}

const MAX_UNDO_HISTORY: usize = 100;

/// Bounded undo/redo stack for file operations (`Ctrl+Z` / `Ctrl+Y`).
#[derive(Debug, Default, Clone)]
pub struct UndoStack {
    undo: Vec<UndoRecord>,
    redo: Vec<UndoRecord>,
}

impl UndoStack {
    /// Creates an empty undo/redo stack.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Records a newly completed reversible operation and clears the redo stack.
    pub fn push(&mut self, record: UndoRecord) {
        self.redo.clear();
        if self.undo.len() >= MAX_UNDO_HISTORY {
            self.undo.remove(0);
        }
        self.undo.push(record);
    }

    /// Returns `true` if at least one operation can be undone.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Returns `true` if at least one undone operation can be redone.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Undoes the most recent operation using `backend` and moves it to the redo stack.
    pub fn undo(&mut self, backend: &dyn FileOpBackend) -> FileOpOutcome<()> {
        let Some(record) = self.undo.pop() else {
            return Ok(());
        };
        let result = match &record {
            UndoRecord::Rename { from, to } => {
                let orig_name = from.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                    FileOpError::InvalidInput("invalid undo rename path".to_string())
                })?;
                backend.rename(to, orig_name).map(|_| ())
            }
            UndoRecord::Move { items } => {
                for (from, to) in items.iter().rev() {
                    let parent = from.parent().ok_or_else(|| {
                        FileOpError::InvalidInput("invalid undo move parent".to_string())
                    })?;
                    backend.move_items(std::slice::from_ref(to), parent)?;
                }
                Ok(())
            }
            UndoRecord::CreateDir(path) | UndoRecord::CreateFile(path) => {
                backend.delete_permanent(std::slice::from_ref(path))
            }
            UndoRecord::CopyCreated(paths) => backend.delete_permanent(paths),
            UndoRecord::Recycled {
                original,
                recycle_path,
            } => backend.restore_recycled(recycle_path, original),
        };
        if result.is_ok() {
            self.redo.push(record);
        } else {
            self.undo.push(record);
        }
        result
    }

    /// Re-applies the most recently undone operation using `backend`.
    pub fn redo(&mut self, backend: &dyn FileOpBackend) -> FileOpOutcome<()> {
        let Some(record) = self.redo.pop() else {
            return Ok(());
        };
        let result = match &record {
            UndoRecord::Rename { from, to } => {
                let new_name = to.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                    FileOpError::InvalidInput("invalid redo rename path".to_string())
                })?;
                backend.rename(from, new_name).map(|_| ())
            }
            UndoRecord::Move { items } => {
                for (from, to) in items {
                    let parent = to.parent().ok_or_else(|| {
                        FileOpError::InvalidInput("invalid redo move parent".to_string())
                    })?;
                    backend.move_items(std::slice::from_ref(from), parent)?;
                }
                Ok(())
            }
            UndoRecord::CreateDir(path) => backend.create_dir(path).map(|_| ()),
            UndoRecord::CreateFile(path) => backend.create_file(path).map(|_| ()),
            UndoRecord::CopyCreated(_) => Err(FileOpError::Unsupported(
                "redo of deleted copy requires original source paths".to_string(),
            )),
            UndoRecord::Recycled { original, .. } => backend
                .delete_to_recycle(std::slice::from_ref(original))
                .map(|_| ()),
        };
        if result.is_ok() {
            self.undo.push(record);
        } else {
            self.redo.push(record);
        }
        result
    }
}
