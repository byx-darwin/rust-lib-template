//! Only the shared event layer supplies records here, after projection. The
//! pre-boot queue and SDK batch processor therefore both hold safe copies.
use std::{
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, anyhow, ensure};
use laravel::config::Env;
use opentelemetry::{
    SpanId, TraceId,
    logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _, Severity},
};
use opentelemetry_otlp::WithHttpConfig as _;
use opentelemetry_sdk::{
    Resource,
    error::OTelSdkResult,
    logs::{
        BatchConfigBuilder, BatchLogProcessor, LogBatch, LogExporter, SdkLogger, SdkLoggerProvider,
    },
};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

static LOGS: OnceLock<Mutex<Stage>> = OnceLock::new();

enum Stage {
    Starting(Vec<Value>),
    Live(Sink),
    Closed,
}

pub(super) fn prepare(env: &Env) -> Result<()> {
    if env.get::<bool>("OTEL_SDK_DISABLED").unwrap_or(false) {
        return Ok(());
    }
    match env.get::<String>("OTEL_LOGS_EXPORTER").as_deref() {
        None | Some("none") => return Ok(()),
        Some("otlp") => {}
        Some(_) => anyhow::bail!("invalid OTEL_LOGS_EXPORTER (expected otlp or none)"),
    }
    let option = |specific: &'static str, common: &'static str| {
        env.get::<String>(specific)
            .map(|s| (specific, s))
            .or_else(|| env.get::<String>(common).map(|s| (common, s)))
    };
    if let Some((key, protocol)) = option(
        "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL",
        "OTEL_EXPORTER_OTLP_PROTOCOL",
    ) {
        ensure!(
            protocol == "http/protobuf",
            "invalid {key} (expected http/protobuf)"
        );
    }
    if let Some((key, url)) = option(
        "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    ) {
        let url = reqwest::Url::parse(&url).map_err(|_| anyhow!("invalid {key}"))?;
        ensure!(
            matches!(url.scheme(), "https" | "http")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none(),
            "invalid {key}"
        );
    }
    if let Some((key, headers)) = option(
        "OTEL_EXPORTER_OTLP_LOGS_HEADERS",
        "OTEL_EXPORTER_OTLP_HEADERS",
    ) {
        for pair in headers.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (name, value) = pair
                .split_once('=')
                .ok_or_else(|| anyhow!("invalid {key}"))?;
            ensure!(
                http::HeaderName::try_from(name.trim()).is_ok() && valid_header_value(value.trim()),
                "invalid {key}"
            );
        }
    }
    ensure!(
        LOGS.set(Mutex::new(Stage::Starting(Vec::new()))).is_ok(),
        "logs already initialized"
    );
    Ok(())
}

fn valid_header_value(value: &str) -> bool {
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut hex = || bytes.next().and_then(|d| char::from(d).to_digit(16));
            let (Some(hi), Some(lo)) = (hex(), hex()) else {
                return false;
            };
            decoded.push(u8::try_from((hi << 4) | lo).unwrap_or_default());
        } else {
            decoded.push(b);
        }
    }
    std::str::from_utf8(&decoded).is_ok() && http::HeaderValue::from_bytes(&decoded).is_ok()
}

pub(crate) fn logs_enabled() -> bool {
    LOGS.get().is_some()
}

pub(crate) fn submit(record: &Value) {
    if let Some(state) = LOGS.get() {
        if record.get("message").and_then(Value::as_str) == Some("[UNCLASSIFIED]")
            || record.get("sql").and_then(Value::as_str) == Some(crate::logging::safe_sql::HIDDEN)
        {
            super::REDACTION_FALLBACK.add(1);
        }
        match &mut *state.lock().unwrap_or_else(PoisonError::into_inner) {
            Stage::Starting(pending) if pending.len() < 256 => pending.push(record.clone()),
            Stage::Starting(_) => super::STARTUP_DROP.add(1),
            Stage::Live(sink) => sink.emit(record),
            Stage::Closed => {}
        }
    }
}

pub(super) fn start(resource: Resource, client: super::transport::Client) -> Result<()> {
    let Some(state) = LOGS.get() else {
        return Ok(());
    };
    let otlp = opentelemetry_otlp::LogExporter::builder()
        .with_http()
        .with_http_client(client)
        .build()
        .map_err(|_| anyhow!("invalid OTLP logs exporter configuration"))?;
    let capacity = std::env::var("OTEL_BLRP_MAX_QUEUE_SIZE")
        .map_or(Ok(2048), |s| s.parse::<usize>())
        .map_err(|_| anyhow!("invalid OTEL_BLRP_MAX_QUEUE_SIZE"))?;
    ensure!(
        (1..=1_048_576).contains(&capacity),
        "invalid OTEL_BLRP_MAX_QUEUE_SIZE"
    );
    let pending = Arc::new(AtomicUsize::new(0));
    let exporter = CountedExport {
        otlp,
        pending: Arc::clone(&pending),
    };
    let batch = BatchLogProcessor::builder(exporter)
        .with_batch_config(
            BatchConfigBuilder::default()
                .with_max_queue_size(capacity)
                .build(),
        )
        .build();
    let provider = SdkLoggerProvider::builder()
        .with_resource(resource)
        .with_log_processor(batch)
        .build();
    let sink = Sink {
        logger: provider.logger(env!("CARGO_PKG_NAME")),
        provider,
        pending,
        capacity,
    };
    let mut stage = state.lock().unwrap_or_else(PoisonError::into_inner);
    if let Stage::Starting(early) = &*stage {
        for record in early {
            sink.emit(record);
        }
    }
    *stage = Stage::Live(sink);
    Ok(())
}

pub(super) fn shutdown() {
    let Some(state) = LOGS.get() else { return };
    let stage = std::mem::replace(
        &mut *state.lock().unwrap_or_else(PoisonError::into_inner),
        Stage::Closed,
    );
    match stage {
        Stage::Live(sink) => {
            if sink.provider.shutdown_with_timeout(super::BUDGET).is_err() {
                super::SHUTDOWN_DROP.add(sink.pending.load(Ordering::Acquire).max(1) as u64);
            }
        }
        Stage::Starting(early) => super::SHUTDOWN_DROP.add(early.len() as u64),
        Stage::Closed => {}
    }
}

struct Sink {
    provider: SdkLoggerProvider,
    logger: SdkLogger,
    pending: Arc<AtomicUsize>,
    capacity: usize,
}

impl Sink {
    fn emit(&self, safe: &Value) {
        // Reserve before the SDK queue. The number in flight covers both
        // queued and currently exporting records, so the SDK has room for
        // every admitted record and we can account for each refusal exactly.
        // Producers hold the stage mutex. The exporter can only decrease
        // this count between the capacity check and the reservation.
        if self.pending.load(Ordering::Acquire) >= self.capacity {
            super::QUEUE_DROP.add(1);
            return;
        }
        self.pending.fetch_add(1, Ordering::AcqRel);
        let mut record = self.logger.create_log_record();
        let field = |key| safe.get(key).and_then(Value::as_str);
        let (severity, label) = match field("level")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "trace" => (Severity::Trace, "TRACE"),
            "debug" => (Severity::Debug, "DEBUG"),
            "warn" | "warning" => (Severity::Warn, "WARN"),
            "error" => (Severity::Error, "ERROR"),
            _ => (Severity::Info, "INFO"),
        };
        record.set_severity_number(severity);
        record.set_severity_text(label);
        if let Some(stamp) = field("timestamp")
            .or_else(|| field("time"))
            .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        {
            record.set_timestamp(stamp.into());
        }
        record.set_body(
            field("message")
                .unwrap_or("[UNCLASSIFIED]")
                .to_owned()
                .into(),
        );
        if let Some(target) = field("target") {
            record.set_target(target.to_owned());
        }
        if let (Some(trace), Some(span)) = (field("trace_id"), field("span_id"))
            && let (Ok(trace), Ok(span)) = (TraceId::from_hex(trace), SpanId::from_hex(span))
        {
            record.set_trace_context(trace, span, None);
        }
        if let Some(fields) = safe.as_object() {
            for (key, value) in fields {
                // Field names and values (including cause chains and frame
                // arrays) have already passed the same per-event policy.
                if !matches!(
                    key.as_str(),
                    "level" | "message" | "trace_id" | "span_id" | "time" | "timestamp"
                ) {
                    record.add_attribute(key.clone(), attr_value(value));
                }
            }
        }
        // SDK fills an absent trace context from the current span; for a
        // buffered event only its original context can be correct.
        let _context = opentelemetry::Context::new().attach();
        self.logger.emit(record);
    }
}

fn attr_value(value: &Value) -> AnyValue {
    match value {
        Value::Bool(v) => (*v).into(),
        Value::String(v) => v.clone().into(),
        Value::Number(v) if v.is_i64() => v.as_i64().unwrap_or_default().into(),
        Value::Number(v) => v.as_f64().unwrap_or_default().into(),
        Value::Null | Value::Object(_) | Value::Array(_) => value.to_string().into(),
    }
}

#[derive(Debug)]
struct CountedExport {
    otlp: opentelemetry_otlp::LogExporter,
    pending: Arc<AtomicUsize>,
}

impl LogExporter for CountedExport {
    async fn export(&self, batch: LogBatch<'_>) -> OTelSdkResult {
        let count = batch.iter().count();
        let result = self.otlp.export(batch).await;
        self.pending.fetch_sub(count, Ordering::AcqRel);
        if result.is_err() {
            super::EXPORT_DROP.add(count as u64);
        }
        result
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.otlp.shutdown_with_timeout(timeout)
    }
    fn set_resource(&mut self, resource: &Resource) {
        self.otlp.set_resource(resource);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order_logging::{OrderForLogging, Reference, created};

    // traceway.py owns the loopback receiver and runs only this ignored case
    // in a fresh test process. It never adds diagnostic routes to the server.
    #[test]
    #[ignore = "started by apps/server/tests/traceway.py with a loopback collector"]
    fn loopback_events() -> Result<()> {
        const PHONE: &str = "13900001234";
        struct Order;
        impl OrderForLogging for Order {
            fn order_number(&self) -> &'static str {
                PHONE
            }
        }
        if std::env::var_os("TRACEWAY_LOOPBACK_FIXTURE").is_none() {
            return Ok(());
        }
        let app = crate::app::for_process()?.try_create()?;
        let guard = app.init_logging()?;
{%- if server_http_client %}
        #[cfg(unix)]
        let file_guard = crate::bounded_file::start(app.config())?;
        #[cfg(unix)]
        tokio::runtime::Runtime::new()?
            .block_on(crate::integrations::http_client::tests::exercise_outbound_logging())?;
{%- endif %}
        tracing::trace!(target:"fixture::third_party", phone=PHONE, "private-fixture-body");
        tracing::debug!(target:"fixture::third_party", phone=PHONE, "private-fixture-body");
        tracing::info!(target:"fixture::third_party", phone=PHONE, "private-fixture-body");
        tracing::warn!(target:"fixture::third_party", phone=PHONE, "private-fixture-body");
        tracing::error!(target:"fixture::third_party", phone=PHONE, "private-fixture-body");
        tracing::info!(target:"application::orders", order_id=PHONE, "order.created private-fixture-body");
        created(&Order, Reference::Redact);
        created(&Order, Reference::IncludeInCloudLog);
        // A real Laravel/tracing span and its event reach the startup queue.
        tracing::info_span!(
            "private-fixture-span",
            "db.query.text" = "select private-fixture-column",
            cookie = "private-fixture-cookie"
        )
        .in_scope(|| tracing::warn!(secret = "private-fixture-secret", "private-fixture-event"));
        if let Some(state) = LOGS.get() {
            let stage = state.lock().unwrap_or_else(PoisonError::into_inner);
            let Stage::Starting(pending) = &*stage else {
                anyhow::bail!("expected startup queue")
            };
            assert!(pending.len() >= 9);
            let unapproved = pending
                .iter()
                .filter(|r| r.get("order_id").and_then(Value::as_str) != Some(PHONE));
            for record in unapproved {
                let input = record.to_string();
                assert!(!input.contains("private-fixture") && !input.contains(PHONE));
            }
        }
        crate::traceway::spans::check_pending()?;
        tokio::runtime::Runtime::new()?.block_on(crate::traceway::start(app.config()))?;
{%- if server_http_client %}
        #[cfg(unix)]
        drop(file_guard);
{%- endif %}
        drop(guard);
        crate::traceway::shutdown();
        Ok(())
    }
}
