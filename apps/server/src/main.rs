//! Start the Laravel console or the Volo-HTTP server.

#![allow(
    clippy::multiple_crate_versions,
    reason = "Laravel and Volo use different versions of transitive dependencies"
)]

mod app;
mod bounded_file;
mod deployment;
mod http;
mod logging;
pub mod order_logging;
mod routes;
mod serve;
{%- if traceway %}
mod traceway;
{%- endif %}
mod volo_adapter;

use std::process::ExitCode;

use anyhow::Result;

fn main() -> Result<ExitCode> {
    let exit = app::for_process()?.run();
{%- if traceway %}
    traceway::shutdown();
{%- endif %}
    Ok(exit)
}
