//! Start the Laravel console or the Volo-HTTP server.

#![allow(
    clippy::multiple_crate_versions,
    reason = "Laravel and Volo use different versions of transitive dependencies"
)]

mod app;
mod bounded_file;
mod deployment;
mod http;
{%- if server_http_client %}
pub mod integrations;
{%- endif %}
mod logging;
pub mod order_logging;
{%- if server_protobuf and server_rate_limit %}
#[cfg(test)]
mod protocol_tests;
{%- endif %}
{%- if server_rate_limit %}
pub mod rate_limit;
{%- endif %}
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
