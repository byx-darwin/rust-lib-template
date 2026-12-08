//! Tracing subscriber setup for the server.

use anyhow::{Error, Result};
use tracing_subscriber::{EnvFilter, fmt};

/// Filter used when `RUST_LOG` is missing or invalid.
const DEFAULT_FILTER: &str = "info";

/// Installs the global tracing subscriber with filtering from `RUST_LOG`.
pub(crate) fn init(filter: Option<&str>) -> Result<()> {
    let filter = EnvFilter::try_new(filter.unwrap_or(DEFAULT_FILTER))
        .or_else(|_| EnvFilter::try_new(DEFAULT_FILTER))?;
    fmt()
        .with_env_filter(filter)
        .try_init()
        .map_err(Error::from_boxed)
}
