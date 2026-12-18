//! Core engine for `rexplorer`: compact directory storage, natural sorting,
//! filtering, selection, file operations, and shell state models.

use thiserror::Error;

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
