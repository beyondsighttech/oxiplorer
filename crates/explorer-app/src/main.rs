//! `rexplorer` — Native Rust Windows 11 + Classic File Explorer and Shell.

use anyhow::Result;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    tracing::info!(
        core_version = explorer_core::version(),
        win32_core_version = explorer_win32::core_version(),
        "rexplorer workspace scaffold initialized"
    );

    Ok(())
}
