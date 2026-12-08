use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use anyhow::Result;
use laravel::{
    config::{Config, opentelemetry::Sampler as Setting},
    foundation::LogLayers,
};
use opentelemetry::{
    Context, InstrumentationScope, KeyValue, Value,
    trace::{SpanContext, Status, TraceState},
};
use opentelemetry_otlp::{WithExportConfig as _, WithHttpConfig as _};
use opentelemetry_sdk::{
    Resource,
    error::OTelSdkResult,
    trace::{BatchSpanProcessor, Sampler, SdkTracerProvider, Span, SpanData, SpanProcessor},
};

static PROCESSOR: OnceLock<Arc<Mutex<Stage>>> = OnceLock::new();

#[derive(Debug)]
enum Stage {
    Starting(Vec<SpanData>),
    Live(Box<BatchSpanProcessor>),
}

pub(super) fn install(logging: &mut LogLayers, config: &Config) {
    let otel = &config.opentelemetry;
    if otel.endpoint.is_none() && !super::logs_enabled() {
        return;
    }
    let sampler = match otel.sampler {
        Setting::AlwaysOn => Sampler::AlwaysOn,
        Setting::AlwaysOff => Sampler::AlwaysOff,
        Setting::TraceIdRatio(ratio) => Sampler::TraceIdRatioBased(ratio),
        Setting::ParentBasedAlwaysOn => Sampler::ParentBased(Box::new(Sampler::AlwaysOn)),
        Setting::ParentBasedAlwaysOff => Sampler::ParentBased(Box::new(Sampler::AlwaysOff)),
        Setting::ParentBasedTraceIdRatio(ratio) => {
            Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(ratio)))
        }
    };
    let builder = SdkTracerProvider::builder()
        .with_sampler(sampler)
        .with_resource(super::resource(config).0);
    // If only Logs is enabled the layer still supplies trace context. An empty
    // processor list has no network destination and retains no finished spans.
    let provider = if otel.endpoint.is_some() {
        let state = PROCESSOR.get_or_init(|| Arc::new(Mutex::new(Stage::Starting(Vec::new()))));
        builder
            .with_span_processor(BeforeBatch(Arc::clone(state)))
            .build()
    } else {
        builder.build()
    };
    logging.tracer_provider(provider);
}

pub(super) fn start(
    endpoint: String,
    headers: HashMap<String, String>,
    resource: &Resource,
    client: super::transport::Client,
) -> Result<()> {
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(endpoint)
        .with_headers(headers)
        .with_http_client(client)
        .build()
        .map_err(|_| anyhow::anyhow!("invalid OTLP traces exporter configuration"))?;
    let mut batch = BatchSpanProcessor::builder(exporter).build();
    batch.set_resource(resource);
    if let Some(state) = PROCESSOR.get() {
        let mut stage = state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Stage::Starting(pending) = &mut *stage {
            pending.drain(..).for_each(|span| batch.on_end(span));
        }
        *stage = Stage::Live(Box::new(batch));
    }
    Ok(())
}

#[derive(Debug)]
struct BeforeBatch(Arc<Mutex<Stage>>);

impl SpanProcessor for BeforeBatch {
    fn on_start(&self, _: &mut Span, _: &Context) {}
    fn on_end(&self, mut span: SpanData) {
        redact(&mut span);
        match &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Stage::Starting(pending) if pending.len() < 256 => pending.push(span),
            Stage::Starting(_) => super::STARTUP_DROP.add(1),
            Stage::Live(batch) => batch.on_end(span),
        }
    }
    fn force_flush(&self) -> OTelSdkResult {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Stage::Starting(_) => Ok(()),
            Stage::Live(batch) => batch.force_flush(),
        }
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Stage::Starting(_) => Ok(()),
            Stage::Live(batch) => batch.shutdown_with_timeout(timeout),
        }
    }
}

fn clean_context(cx: &SpanContext) -> SpanContext {
    SpanContext::new(
        cx.trace_id(),
        cx.span_id(),
        cx.trace_flags(),
        cx.is_remote(),
        TraceState::default(),
    )
}

fn attributes(attrs: &mut Vec<KeyValue>) {
    attrs.retain_mut(|kv| match (kv.key.as_str(), &kv.value) {
        ("http.request.method" | "method", Value::String(v)) => {
            v.as_str() == "_OTHER" || crate::logging::method(v.as_str()).is_some()
        }
        ("http.route" | "route", Value::String(v)) => crate::logging::route(v.as_str()).is_some(),
        ("http.response.status_code" | "status", Value::I64(v)) => (100..=599).contains(v),
        ("error.type" | "db.response.status_code", Value::String(v)) => {
            matches!(v.as_str(), "1" | "_OTHER")
                || (v.as_str().len() == 3
                    && v.as_str()
                        .parse::<u16>()
                        .is_ok_and(|code| (400..=599).contains(&code)))
        }
        ("db.query.text" | "sql" | "db.statement", Value::String(v)) => {
            kv.value = crate::logging::safe_sql::statement(v.as_str()).into();
            true
        }
        ("db.system.name", Value::String(v)) => {
            matches!(v.as_str(), "sqlite" | "postgresql" | "mysql" | "redis")
        }
        ("db.operation.name", Value::String(v)) => {
            matches!(v.as_str(), "SELECT" | "INSERT" | "UPDATE" | "DELETE")
        }
        ("db.collection.name", Value::String(v)) => v.as_str() == "sessions",
        ("level", Value::String(v)) => {
            matches!(v.as_str(), "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR")
        }
        ("exception.message" | "error" | "message", Value::String(v)) => {
            kv.value = safe_text(v.as_str()).into();
            true
        }
        _ => false,
    });
}

fn safe_text(value: &str) -> &'static str {
    match value {
        "no such table: sessions" => "no such table: sessions",
        "request completed" => "request completed",
        "database error 1" => "database error 1",
        _ => "[UNCLASSIFIED]",
    }
}

fn cap<T>(values: &mut Vec<T>, dropped: &mut u32, max: usize) {
    if values.len() > max {
        *dropped = dropped.saturating_add(u32::try_from(values.len() - max).unwrap_or(u32::MAX));
        values.truncate(max);
    }
    if values.capacity() > max {
        values.shrink_to_fit();
    }
}

fn redact(span: &mut SpanData) {
    span.span_context = clean_context(&span.span_context);
    span.instrumentation_scope = InstrumentationScope::builder("laravel").build();
    attributes(&mut span.attributes);
    cap(&mut span.attributes, &mut span.dropped_attributes_count, 32);
    cap(&mut span.events.events, &mut span.events.dropped_count, 64);
    cap(&mut span.links.links, &mut span.links.dropped_count, 32);
    // Retain method and matched route on a real HTTP span; never take the
    // span name or URL path as a trusted route.
    let attr = |name| {
        span.attributes
            .iter()
            .find(|kv| kv.key.as_str() == name)
            .and_then(|kv| match &kv.value {
                Value::String(s) => Some(s.as_str()),
                _ => None,
            })
    };
    span.name = match (attr("http.request.method"), attr("http.route")) {
        (Some("_OTHER"), Some(route)) => format!("HTTP {route}").into(),
        (Some("_OTHER"), None) => "HTTP".into(),
        (Some(method), Some(route)) => format!("{method} {route}").into(),
        (Some(method), None) => method.to_owned().into(),
        _ => match span.name.as_ref() {
            "background" | "request" | "SELECT sessions" | "cache.get" | "cache.put"
            | "cache.flush" => span.name.clone(),
            _ => "[UNCLASSIFIED]".into(),
        },
    };
    if let Status::Error { description } = &span.status {
        span.status = Status::error(safe_text(description));
    }
    for event in &mut span.events.events {
        event.name = safe_text(&event.name).into();
        attributes(&mut event.attributes);
        cap(
            &mut event.attributes,
            &mut event.dropped_attributes_count,
            32,
        );
    }
    for link in &mut span.links.links {
        link.span_context = clean_context(&link.span_context);
        attributes(&mut link.attributes);
        cap(&mut link.attributes, &mut link.dropped_attributes_count, 16);
    }
}

#[cfg(test)]
pub(super) fn check_pending() -> Result<()> {
    use std::time::SystemTime;

    use opentelemetry::{
        SpanId, TraceFlags, TraceId,
        trace::{Event, Link, SpanKind},
    };
    use opentelemetry_sdk::trace::{SpanEvents, SpanLinks};

    let state = PROCESSOR
        .get()
        .ok_or_else(|| anyhow::anyhow!("expected managed span processor"))?;
    let cx = SpanContext::new(
        TraceId::from_bytes([1; 16]),
        SpanId::from_bytes([1; 8]),
        TraceFlags::SAMPLED,
        false,
        TraceState::from_key_value([("vendor", "private-fixture-tracestate")])?,
    );
    let mut events = SpanEvents::default();
    let now = SystemTime::now();
    events.events.push(Event::new(
        "private-fixture-event",
        now,
        vec![
            KeyValue::new("exception.message", "private-fixture-exception"),
            KeyValue::new("exception.stacktrace", "private-fixture-stack"),
            KeyValue::new("db.statement", "select private-fixture-column"),
        ],
        0,
    ));
    let mut links = SpanLinks::default();
    links.links.push(Link::new(
        cx.clone(),
        vec![KeyValue::new("token", "private-fixture-link")],
        0,
    ));
    BeforeBatch(Arc::clone(state)).on_end(SpanData {
        span_context: cx,
        parent_span_id: SpanId::INVALID,
        parent_span_is_remote: false,
        span_kind: SpanKind::Internal,
        name: "private-fixture-span".into(),
        start_time: now,
        end_time: now,
        attributes: vec![
            KeyValue::new("db.bindings", "private-fixture-sql-value"),
            KeyValue::new("duration_ms", 13_900_001_234_i64),
        ],
        dropped_attributes_count: 0,
        events,
        links,
        status: Status::error("private-fixture-status"),
        instrumentation_scope: InstrumentationScope::builder("private-fixture-scope").build(),
    });
    let stage = state.lock().unwrap_or_else(PoisonError::into_inner);
    let Stage::Starting(spans) = &*stage else {
        anyhow::bail!("expected startup span queue")
    };
    assert!(
        spans
            .iter()
            .any(|s| s.name == "[UNCLASSIFIED]" && !s.links.is_empty())
    );
    assert!(
        spans
            .iter()
            .flat_map(|s| &s.attributes)
            .all(|kv| kv.key.as_str() != "duration_ms")
    );
    assert!(!format!("{spans:?}").contains("private-fixture"));
    Ok(())
}
