//! Shared, bounded projection before the file and cloud queues.
mod fields;
pub(crate) mod safe_sql;
#[cfg(test)]
mod tests;

use std::env;

use anyhow::{Result, bail};
use laravel::{config::Env, foundation::LogLayers};
{%- if traceway %}
use opentelemetry::trace::TraceContextExt;
use serde_json::json;
{%- endif %}
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tracing::{
    Event, Subscriber,
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{
    EnvFilter, Layer, Registry, filter::filter_fn, layer::Context, registry::LookupSpan,
};

const HIDDEN: &str = "[UNCLASSIFIED]";
const MISSING: &str = "no such table: sessions";

{%- if server_http_client %}
struct OutboundTransportFilter;

impl<S: Subscriber> Layer<S> for OutboundTransportFilter {
    // A global veto also applies to the Laravel console and cannot be overridden by RUST_LOG.
    fn enabled(&self, metadata: &tracing::Metadata<'_>, _: Context<'_, S>) -> bool {
        let target = metadata.target();
        !target.starts_with("volo_http::client")
            && !target.starts_with("hickory")
            && target != "volo::net::tls::rustls"
            && !target.starts_with("rustls::client")
    }
}
{%- endif %}

pub(crate) fn check_legacy_config(env: &Env) -> Result<()> {
    if env
        .get::<String>("LOG_CHANNEL")
        .is_some_and(|v| v.split(',').any(|x| x.trim().eq_ignore_ascii_case("daily")))
        || ["LOG_DAILY_LEVEL", "LOG_DAILY_DAYS", "LOG_DAILY_FORMAT"]
            .iter()
            .any(|key| env.get::<String>(key).is_some())
    {
        bail!(
            "remove daily from LOG_CHANNEL and unset LOG_DAILY_*; use stderr or \
             APP_LOG_BOUNDED_FILE=true"
        );
    }
    check_legacy_variables()
}

pub(crate) fn check_legacy_variables() -> Result<()> {
    if env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("LOG_DAILY_")) {
        bail!("unset LOG_DAILY_* and use APP_LOG_BOUNDED_FILE for size-limited files");
    }
    Ok(())
}

pub(crate) fn method(value: &str) -> Option<&'static str> {
    [
        "GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS", "CONNECT", "TRACE",
    ]
    .into_iter()
    .find(|v| *v == value)
}

pub(crate) fn route(value: &str) -> Option<&'static str> {
    // Extend this list with trusted route templates when adding application routes.
    [
        "/health",
        "/api/version",
        "/stream",
        "/session",
        "/preview",
        "/up",
        "/live",
        "/ready",
    ]
    .into_iter()
    .find(|v| *v == value)
}

#[derive(Default)]
struct RequestFields {
    method: Option<&'static str>,
    route: Option<&'static str>,
}
impl tracing::field::Visit for RequestFields {
    fn record_str(&mut self, f: &tracing::field::Field, v: &str) {
        match f.name() {
            "http.request.method" | "method" => self.method = method(v),
            "http.route" | "route" => self.route = route(v),
            _ => {}
        }
    }
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

struct RequestContext;
impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for RequestContext {
    fn on_new_span(&self, a: &Attributes<'_>, id: &Id, c: Context<'_, S>) {
        if let Some(span) = c.span(id) {
            let mut fields = RequestFields::default();
            a.record(&mut fields);
            span.extensions_mut().insert(fields);
        }
    }
    fn on_record(&self, id: &Id, v: &Record<'_>, c: Context<'_, S>) {
        if let Some(s) = c.span(id)
            && let Some(fields) = s.extensions_mut().get_mut::<RequestFields>()
        {
            v.record(fields);
        }
    }
}

#[derive(Clone, Copy)]
enum Sink {
    File,
{%- if traceway %}
    Cloud,
{%- endif %}
}

pub(crate) fn install(layers: &mut LogLayers, file: Option<EnvFilter>) {
{%- if server_http_client %}
    layers.layer(OutboundTransportFilter);
{%- endif %}
    let needed = file.is_some();
{%- if traceway %}
    let needed = needed || crate::traceway::logs_enabled();
{%- endif %}
    if needed {
        layers.layer(RequestContext.with_filter(filter_fn(|m| {
            m.is_span() && m.target() == "laravel::request" && m.name() == "request"
        })));
    }
    if let Some(filter) = file {
        layers.layer(Sink::File.with_filter(filter));
    }
{%- if traceway %}
    if crate::traceway::logs_enabled() {
        layers.layer(Sink::Cloud);
    }
{%- endif %}
}

impl Layer<Registry> for Sink {
    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, Registry>) {
        if matches!(self, Self::File) && !crate::bounded_file::is_active() {
            return;
        }
{%- if traceway %}
        if opentelemetry::Context::current().is_telemetry_suppressed() {
            return;
        }
{%- endif %}
        let mut request = RequestFields::default();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope {
                if let Some(r) = span.extensions().get::<RequestFields>() {
                    request.method = r.method;
                    request.route = r.route;
                    break;
                }
            }
        }
        let safe = fields::project(event, &request);
{%- if traceway %}
        let mut safe = safe;
        let context = opentelemetry::Context::current();
        let span = context.span();
        let ids = span.span_context();
        if ids.is_valid()
            && let Some(row) = safe.as_object_mut()
        {
            row.insert("trace_id".into(), json!(ids.trace_id().to_string()));
            row.insert("span_id".into(), json!(ids.span_id().to_string()));
        }
        if matches!(self, Self::Cloud) {
            include_order_reference(&mut safe, event);
            crate::traceway::submit(&safe);
            return;
        }
{%- endif %}
        crate::bounded_file::record(&safe);
    }
}

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}
{%- if traceway %}
fn include_order_reference(safe: &mut serde_json::Value, event: &Event<'_>) {
    if crate::order_logging::trusted(event.metadata())
        && let Some(id) = crate::order_logging::reference()
        && let Some(row) = safe.as_object_mut()
    {
        row.insert("order_id".into(), json!(id));
    }
}
{%- endif %}
