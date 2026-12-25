//! File operation backend abstraction, deterministic std::fs backend, and Undo/Redo stack.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::recycle::remove_orphaned_metadata;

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
    /// Files or directories that did not exist before the operation.
    Created(Vec<PathBuf>),
    /// Entries moved to the Recycle Bin.
    Recycled {
        /// Pairs of `(original_path, path_inside_recycle_bin)`.
        items: Vec<(PathBuf, PathBuf)>,
    },
}

impl UndoRecord {
    /// Number of filesystem entries covered by this record.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Rename { .. } => 1,
            Self::Move { items } | Self::Recycled { items } => items.len(),
            Self::Created(paths) => paths.len(),
        }
    }

    /// Returns `true` when there is nothing left to revert.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reverts this record with `backend` and reports how to revert the result again.
    pub fn revert(&self, backend: &dyn FileOpBackend) -> Reverted {
        match self.apply_revert(backend) {
            Ok(done) => Reverted {
                inverse: done.record.filter(|record| !record.is_empty()),
                remaining: (done.cancelled || done.completed < self.len())
                    .then(|| self.pending())
                    .flatten(),
                outcome: Ok(done.completed),
            },
            Err(err) => Reverted {
                inverse: None,
                remaining: self.pending(),
                outcome: Err(err),
            },
        }
    }

    fn apply_revert(&self, backend: &dyn FileOpBackend) -> FileOpOutcome<Transfer> {
        match self {
            Self::Rename { from, to } => {
                let name = from.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                    FileOpError::InvalidInput("invalid undo rename path".to_string())
                })?;
                backend.rename(to, name).map(|record| Transfer {
                    record: Some(record),
                    completed: 1,
                    cancelled: false,
                })
            }
            Self::Move { items } => backend.relocate(&swap_pairs(items)),
            Self::Created(paths) => {
                let existing: Vec<PathBuf> =
                    paths.iter().filter(|p| is_present(p)).cloned().collect();
                if existing.is_empty() {
                    return Err(missing_items());
                }
                backend.delete_to_recycle(&existing)
            }
            Self::Recycled { items } => {
                let restored = backend.relocate(&swap_pairs(items))?;
                for (_, recycled) in items {
                    remove_orphaned_metadata(recycled);
                }
                Ok(Transfer {
                    record: restored.record.map(|record| match record {
                        Self::Move { items } => {
                            Self::Created(items.into_iter().map(|(_, to)| to).collect())
                        }
                        other => other,
                    }),
                    ..restored
                })
            }
        }
    }

    fn pending(&self) -> Option<Self> {
        let rest = match self {
            Self::Rename { to, .. } => return is_present(to).then(|| self.clone()),
            Self::Move { items } => Self::Move {
                items: retain_present(items),
            },
            Self::Recycled { items } => Self::Recycled {
                items: retain_present(items),
            },
            Self::Created(paths) => {
                Self::Created(paths.iter().filter(|p| is_present(p)).cloned().collect())
            }
        };
        (!rest.is_empty()).then_some(rest)
    }
}

fn is_present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn retain_present(items: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    items
        .iter()
        .filter(|(_, to)| is_present(to))
        .cloned()
        .collect()
}

fn swap_pairs(items: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    items
        .iter()
        .rev()
        .map(|(from, to)| (to.clone(), from.clone()))
        .collect()
}

fn missing_items() -> FileOpError {
    FileOpError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "the items are no longer there",
    ))
}

/// Result of a copy, move, relocate or recycle operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// What can be reverted later, if anything.
    pub record: Option<UndoRecord>,
    /// Number of requested items that were completed.
    pub completed: usize,
    /// Whether the user stopped the operation before it finished.
    pub cancelled: bool,
}

/// Result of [`UndoRecord::revert`].
#[derive(Debug)]
pub struct Reverted {
    /// Record that reverts this revert.
    pub inverse: Option<UndoRecord>,
    /// Items that could not be reverted and are still available.
    pub remaining: Option<UndoRecord>,
    /// Number of reverted items, or the failure.
    pub outcome: FileOpOutcome<usize>,
}

/// Platform-abstracted file operation backend.
///
/// Production UI uses `WindowsShellOpBackend` (`IFileOperation`), while tests use
/// [`StdFsOpBackend`] for deterministic headless execution.
pub trait FileOpBackend {
    /// Copies `sources` into `dest_dir`.
    fn copy(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<Transfer>;
    /// Moves `sources` into `dest_dir`.
    fn move_items(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<Transfer>;
    /// Moves each `(from, to)` pair to its exact target path, creating missing parents.
    fn relocate(&self, items: &[(PathBuf, PathBuf)]) -> FileOpOutcome<Transfer>;
    /// Renames `source` to `new_name` (basename only), returning an [`UndoRecord::Rename`].
    fn rename(&self, source: &Path, new_name: &str) -> FileOpOutcome<UndoRecord>;
    /// Sends `sources` to the Recycle Bin.
    fn delete_to_recycle(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer>;
    /// Permanently deletes `sources`.
    fn delete_permanent(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer>;
    /// Creates a new directory at `path`.
    fn create_dir(&self, path: &Path) -> FileOpOutcome<UndoRecord>;
    /// Creates an empty file at `path`.
    fn create_file(&self, path: &Path) -> FileOpOutcome<UndoRecord>;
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

fn complete(record: Option<UndoRecord>, completed: usize) -> Transfer {
    Transfer {
        record,
        completed,
        cancelled: false,
    }
}

fn target_in(source: &Path, dest_dir: &Path) -> FileOpOutcome<PathBuf> {
    source
        .file_name()
        .map(|name| dest_dir.join(name))
        .ok_or_else(|| FileOpError::InvalidInput(format!("no filename: {}", source.display())))
}

impl FileOpBackend for StdFsOpBackend {
    fn copy(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<Transfer> {
        fs::create_dir_all(dest_dir)?;
        let mut created = Vec::with_capacity(sources.len());
        for src in sources {
            let dst = target_in(src, dest_dir)?;
            let existed = is_present(&dst);
            Self::copy_recursive(src, &dst)?;
            if !existed {
                created.push(dst);
            }
        }
        Ok(complete(Some(UndoRecord::Created(created)), sources.len()))
    }

    fn move_items(&self, sources: &[PathBuf], dest_dir: &Path) -> FileOpOutcome<Transfer> {
        fs::create_dir_all(dest_dir)?;
        let items = sources
            .iter()
            .map(|src| Ok((src.clone(), target_in(src, dest_dir)?)))
            .collect::<FileOpOutcome<Vec<_>>>()?;
        self.relocate(&items)
    }

    fn relocate(&self, items: &[(PathBuf, PathBuf)]) -> FileOpOutcome<Transfer> {
        for (from, to) in items {
            Self::move_one(from, to)?;
        }
        Ok(complete(
            Some(UndoRecord::Move {
                items: items.to_vec(),
            }),
            items.len(),
        ))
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

    fn delete_to_recycle(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer> {
        // StdFsOpBackend simulates recycle by permanently removing when no shell is attached.
        self.delete_permanent(sources)
    }

    fn delete_permanent(&self, sources: &[PathBuf]) -> FileOpOutcome<Transfer> {
        for src in sources {
            Self::delete_any(src)?;
        }
        Ok(complete(None, sources.len()))
    }

    fn create_dir(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::create_dir(path)?;
        Ok(UndoRecord::Created(vec![path.to_path_buf()]))
    }

    fn create_file(&self, path: &Path) -> FileOpOutcome<UndoRecord> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        Ok(UndoRecord::Created(vec![path.to_path_buf()]))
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
        if record.is_empty() {
            return;
        }
        self.redo.clear();
        self.append(record);
    }

    fn append(&mut self, record: UndoRecord) {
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

    /// Removes and returns the most recent operation so it can be reverted elsewhere.
    pub fn take_undo(&mut self) -> Option<UndoRecord> {
        self.undo.pop()
    }

    /// Removes and returns the most recently undone operation so it can be reapplied elsewhere.
    pub fn take_redo(&mut self) -> Option<UndoRecord> {
        self.redo.pop()
    }

    /// Stores the result of reverting a record obtained from [`Self::take_undo`].
    pub fn finish_undo(&mut self, inverse: Option<UndoRecord>, remaining: Option<UndoRecord>) {
        self.undo.extend(remaining);
        self.redo.extend(inverse);
    }

    /// Stores the result of reverting a record obtained from [`Self::take_redo`].
    pub fn finish_redo(&mut self, inverse: Option<UndoRecord>, remaining: Option<UndoRecord>) {
        self.redo.extend(remaining);
        if let Some(record) = inverse {
            self.append(record);
        }
    }

    /// Undoes the most recent operation using `backend` and moves it to the redo stack.
    pub fn undo(&mut self, backend: &dyn FileOpBackend) -> FileOpOutcome<()> {
        let Some(record) = self.take_undo() else {
            return Ok(());
        };
        let reverted = record.revert(backend);
        self.finish_undo(reverted.inverse, reverted.remaining);
        reverted.outcome.map(|_| ())
    }

    /// Re-applies the most recently undone operation using `backend`.
    pub fn redo(&mut self, backend: &dyn FileOpBackend) -> FileOpOutcome<()> {
        let Some(record) = self.take_redo() else {
            return Ok(());
        };
        let reverted = record.revert(backend);
        self.finish_redo(reverted.inverse, reverted.remaining);
        reverted.outcome.map(|_| ())
    }
}
