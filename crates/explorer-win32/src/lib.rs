//! Safe Win32, COM, DWM, UIA, and Windows Shell wrappers for `rexplorer`.

pub mod clipboard;
pub mod context_menu;
pub mod dnd;
pub mod icons;
pub mod ipc;
pub mod listview;
pub mod logon;
pub mod sensors;
pub mod shell_hooks;
pub mod shell_ops;
pub mod shell_switch;
pub mod theme;
pub mod treeview;
pub mod uia;
pub mod uwp;
pub mod wallpaper;
pub mod win_auth;
pub mod window;

use thiserror::Error;

/// Error type for Win32 and COM boundary operations.
#[derive(Debug, Error)]
pub enum Win32Error {
    /// A Windows API call returned an error.
    #[error("Windows error: {0}")]
    Windows(#[from] windows_core::Error),
    /// A core engine error occurred.
    #[error("Core error: {0}")]
    Core(#[from] explorer_core::CoreError),
    /// An invalid argument or precondition was supplied.
    #[error("Invalid argument: {0}")]
    InvalidInput(String),
}

/// Convenience result alias for `explorer-win32`.
pub type Win32Result<T> = Result<T, Win32Error>;

/// Returns the linked `explorer-core` version.
#[must_use]
pub const fn core_version() -> &'static str {
    explorer_core::version()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_explorer_core() {
        assert_eq!(core_version(), explorer_core::version());
    }
}
