//! Core engine for `rexplorer`: compact directory storage, natural sorting,
//! filtering, selection, file operations, and shell state models.

pub mod archive;
pub mod cli;
pub mod config;
pub mod filter;
pub mod format;
pub mod fs_enum;
pub mod model;
pub mod nav;
pub mod ops;
pub mod search;
pub mod selection;
pub mod sort;
pub mod view;
pub mod watcher;

use thiserror::Error;

pub use archive::{compress_to_zip, extract_zip};
pub use cli::{is_virtual_clsid, parse_cli_args, CliCommand};
pub use config::{AppConfig, AppTarget, PinnedApp, ViewMode};
pub use filter::{FilterQuery, SizePredicate};
pub use format::{format_attrs_utf16, format_filetime_utf16, format_size_utf16, format_type_utf16};
pub use fs_enum::{
    spawn_directory_enum, to_extended_path, EnumEntry, EnumEvent, GenerationCounter,
};
pub use model::{
    EntryRef, EntryStore, FileFlags, FileMeta, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
};
pub use nav::{Location, TabManager, TabState};
pub use ops::{FileOpBackend, FileOpError, FileOpOutcome, StdFsOpBackend, UndoRecord, UndoStack};
pub use search::{spawn_recursive_search, SearchEvent, SearchHit};
pub use selection::{SelectedIndices, SelectionSet};
pub use sort::{compare_entries, natural_cmp, SortColumn, SortDirection, SortSpec};
pub use view::DirectoryView;
pub use watcher::{DirectoryWatcher, WatchEvent};

/// Core error type shared across `explorer-core` subsystems.
#[derive(Debug, Error)]
pub enum CoreError {
    /// An underlying I/O error occurred.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Convenience result alias for `explorer-core`.
pub type CoreResult<T> = Result<T, CoreError>;

/// Returns the `explorer-core` package version.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }
}
