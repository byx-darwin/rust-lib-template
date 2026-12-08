//! Template-managed OTLP pipelines. Registration precedes Laravel's process-wide
//! dotenv import, so only boot starts networking and background threads.
mod logs;
mod metrics;
mod spans;
mod transport;

use std::{
    io::{self, Write as _},
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use anyhow::{Result, ensure};
use laravel::{
    config::{Config, Env},
    foundation::LogLayers,
};
pub(crate) use logs::{logs_enabled, submit};
use opentelemetry::KeyValue;
use opentelemetry_sdk::{Resource, metrics::SdkMeterProvider};
use tracing::{Event, Subscriber};
use tracing_subscriber::{Layer, layer::Context};

static METRICS_ENABLED: AtomicBool = AtomicBool::new(false);
static METRICS: OnceLock<SdkMeterProvider> = OnceLock::new();
const BUDGET: Duration = Duration::from_secs(5);

/// Suppress SDK diagnostics globally: even a local TRACE channel must never
/// print SDK debug fields containing an endpoint, response body or credential.
struct SdkDiagnostics;

impl<S: Subscriber> Layer<S> for SdkDiagnostics {
    fn event_enabled(&self, event: &Event<'_>, _: Context<'_, S>) -> bool {
        let meta = event.metadata();
        if !matches!(
            meta.target(),
            "opentelemetry" | "opentelemetry_sdk" | "opentelemetry-otlp" | "opentelemetry-http"
        ) {
            return true;
        }
        // A Vec of Laravel layers combines callsite interest by taking the
        // maximum. Veto the actual event here, even if a local TRACE channel
        // expressed unconditional interest in this callsite.
        if meta.name() == "HttpLogsClient.PartialSuccess" {
            struct Rejected;
            impl tracing::field::Visit for Rejected {
                fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
                    if field.name() == "rejected_log_records"
                        && let Ok(n) = u64::try_from(value)
                        && n > 0
                    {
                        EXPORT_DROP.add(n);
                    }
                }
                fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
            }
            event.record(&mut Rejected);
        }
        false
    }
}

pub(crate) fn prepare(env: &Env) -> Result<()> {
    let enabled = !env.get::<bool>("OTEL_SDK_DISABLED").unwrap_or(false)
        && !env
            .get::<String>("OTEL_METRICS_EXPORTER")
            .is_some_and(|v| v.eq_ignore_ascii_case("none"))
        && [
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        ]
        .iter()
        .any(|key| env.get::<String>(key).is_some());
    METRICS_ENABLED.store(enabled, Ordering::Release);
    logs::prepare(env)
}

pub(crate) fn install_layer(logging: &mut LogLayers, config: &Config) {
    if METRICS_ENABLED.load(Ordering::Acquire) {
        metrics::install_layer(logging);
    } else if !logs_enabled() && config.opentelemetry.endpoint.is_none() {
        return;
    }
    logging.layer(SdkDiagnostics);
    spans::install(logging, config);
}

fn identity(value: &str) -> &str {
    if !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+'))
    {
        value
    } else {
        "[UNCLASSIFIED]"
    }
}

fn resource(config: &Config) -> (Resource, [KeyValue; 2]) {
    let otel = &config.opentelemetry;
    let identity_config = config.section::<crate::deployment::Deployment>();
    let deployment = [
        KeyValue::new(
            "deployment.environment.name",
            identity(&identity_config.environment).to_owned(),
        ),
        KeyValue::new(
            "service.version",
            identity(&identity_config.version).to_owned(),
        ),
    ];
    let name = otel
        .service_name
        .as_ref()
        .or_else(|| otel.resource_attributes.get("service.name"))
        .unwrap_or(&config.app.name);
    let mut builder = Resource::builder_empty()
        .with_service_name(identity(name).to_owned())
        .with_attributes(deployment.clone());
    if let Some(team) = otel.resource_attributes.get("team.name") {
        builder = builder.with_attribute(KeyValue::new("team.name", identity(team).to_owned()));
    }
    (builder.build(), deployment)
}

pub(crate) async fn start(config: &Config) -> Result<()> {
    let metrics = METRICS_ENABLED.load(Ordering::Acquire);
    let traces = config.opentelemetry.endpoint.clone();
    if !metrics && !logs_enabled() && traces.is_none() {
        return Ok(());
    }
    let trace_headers = config
        .opentelemetry
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.replace('%', "%25")))
        .collect();
    let (resource, deployment) = resource(config);
    tokio::task::spawn_blocking(move || {
        start_diagnostics()?;
        if logs_enabled() {
            logs::start(resource.clone(), transport::Client::new("LOGS")?)?;
        }
        if let Some(endpoint) = traces {
            spans::start(
                endpoint,
                trace_headers,
                &resource,
                transport::Client::new("TRACES")?,
            )?;
        }
        if metrics {
            let provider =
                metrics::start(resource, deployment, transport::Client::new("METRICS")?)?;
            ensure!(METRICS.set(provider).is_ok(), "metrics already started");
        }
        Ok(())
    })
    .await?
}

pub(crate) fn shutdown() {
    logs::shutdown();
    if let Some(provider) = METRICS.get()
        && provider.shutdown_with_timeout(BUDGET).is_err()
    {
        METRIC_FAILURE.add(1);
    }
    if let Some(worker) = DIAGNOSTICS.get() {
        let _ = worker.stop.try_send(());
        // stderr may be a full pipe. The process can leave its reporter
        // behind, after waiting briefly for the usual final summary.
        let _ = worker
            .finished
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv_timeout(Duration::from_millis(50));
    }
}

struct Reporter {
    stop: mpsc::SyncSender<()>,
    finished: Mutex<mpsc::Receiver<()>>,
}

static DIAGNOSTICS: OnceLock<Reporter> = OnceLock::new();

fn start_diagnostics() -> Result<()> {
    let (stop, commands) = mpsc::sync_channel(1);
    let (done, finished) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("OTLP diagnostics".into())
        .spawn(move || {
            let window = Duration::from_secs(60);
            loop {
                let started = std::time::Instant::now();
                let closing = !matches!(
                    commands.recv_timeout(window),
                    Err(mpsc::RecvTimeoutError::Timeout)
                );
                let elapsed = started.elapsed().as_secs();
                for diagnostic in [
                    &METRIC_FAILURE,
                    &TRANSPORT_FAILURE,
                    &STARTUP_DROP,
                    &QUEUE_DROP,
                    &EXPORT_DROP,
                    &SHUTDOWN_DROP,
                    &REDACTION_FALLBACK,
                ] {
                    let count = diagnostic.count.swap(0, Ordering::Relaxed);
                    if count != 0 {
                        let _ = writeln!(
                            io::stderr().lock(),
                            "telemetry {} count={count} window_seconds={elapsed}",
                            diagnostic.kind
                        );
                    }
                }
                if closing {
                    break;
                }
            }
            let _ = done.send(());
        })?;
    ensure!(
        DIAGNOSTICS
            .set(Reporter {
                stop,
                finished: Mutex::new(finished)
            })
            .is_ok(),
        "OTLP diagnostics already started"
    );
    Ok(())
}

struct Diagnostic {
    kind: &'static str,
    count: AtomicU64,
}

impl Diagnostic {
    const fn new(kind: &'static str) -> Self {
        Self {
            kind,
            count: AtomicU64::new(0),
        }
    }
    fn add(&self, n: u64) {
        self.count.fetch_add(n, Ordering::Relaxed);
    }
}

static REDACTION_FALLBACK: Diagnostic = Diagnostic::new("redaction_fallback");
static STARTUP_DROP: Diagnostic = Diagnostic::new("startup_queue_full");
static QUEUE_DROP: Diagnostic = Diagnostic::new("logs_queue_full");
static EXPORT_DROP: Diagnostic = Diagnostic::new("logs_export_dropped");
static TRANSPORT_FAILURE: Diagnostic = Diagnostic::new("transport_failure");
static METRIC_FAILURE: Diagnostic = Diagnostic::new("metrics_shutdown_failure");
static SHUTDOWN_DROP: Diagnostic = Diagnostic::new("shutdown_incomplete");
