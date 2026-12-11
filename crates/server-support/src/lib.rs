//! Optional protocol and admission APIs for generated Rust servers.

#![forbid(unsafe_code)]
{%- if server_protobuf and traceway %}
#![allow(
    clippy::multiple_crate_versions,
    reason = "The telemetry profile adds a second Syn major alongside prost-derive"
)]
{%- endif %}

{%- if server_protobuf %}
pub mod protobuf;
{%- endif %}
{%- if server_rate_limit %}
pub mod rate_limit;
{%- endif %}
