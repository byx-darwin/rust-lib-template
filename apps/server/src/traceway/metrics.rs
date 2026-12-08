//! HTTP and process metrics for Laravel request spans, including unsampled requests.

use std::{
    fmt::Debug,
    sync::{Mutex, OnceLock, PoisonError},
    time::Instant,
};

use anyhow::{Context as _, Result};
use laravel::foundation::LogLayers;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter, MeterProvider as _, UpDownCounter},
};
use opentelemetry_otlp::{MetricExporter, WithHttpConfig as _};
use opentelemetry_sdk::{Resource, metrics::SdkMeterProvider};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tracing::{
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{Layer, Registry, filter::filter_fn, layer::Context};

static HTTP: OnceLock<HttpMetrics> = OnceLock::new();

struct HttpMetrics {
    deployment: [KeyValue; 2],
    count: Counter<u64>,
    duration: Histogram<f64>,
    active: UpDownCounter<i64>,
}

/// Use Laravel's request lifecycle (including the response body) and matched route.
pub(super) fn install_layer(logging: &mut LogLayers) {
    logging.layer(RequestLayer.with_filter(filter_fn(|meta| {
        meta.is_span() && meta.target() == "laravel::request" && meta.name() == "request"
    })));
}

pub(super) fn start(
    resource: Resource,
    deployment: [KeyValue; 2],
    client: super::transport::Client,
) -> Result<SdkMeterProvider> {
    let exporter = MetricExporter::builder()
        .with_http()
        .with_http_client(client)
        .build()
        .map_err(|_| anyhow::anyhow!("invalid OTLP metrics exporter configuration"))?;
    let provider = SdkMeterProvider::builder()
        .with_resource(resource)
        .with_periodic_exporter(exporter)
        .build();
    let meter = provider.meter(env!("CARGO_PKG_NAME"));
    process_metrics(&meter, deployment.clone())?;
    let metrics = HttpMetrics {
        deployment,
        count: meter
            .u64_counter("http.server.request.count")
            .with_unit("{request}")
            .build(),
        duration: meter
            .f64_histogram("http.server.request.duration")
            .with_unit("s")
            .with_boundaries(vec![
                0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
            ])
            .build(),
        active: meter
            .i64_up_down_counter("http.server.active_requests")
            .with_unit("{request}")
            .build(),
    };
    anyhow::ensure!(
        HTTP.set(metrics).is_ok(),
        "HTTP metrics already initialized"
    );
    Ok(provider)
}

fn process_metrics(meter: &Meter, deployment: [KeyValue; 2]) -> Result<()> {
    let pid = Pid::from_u32(std::process::id());
    let pids = [pid];
    let cpu = ProcessRefreshKind::nothing().with_cpu();
    let mut system = System::new().context("initialize process CPU sampling")?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), false, cpu);
    let cpu_system = Mutex::new(system);
    let cores = std::thread::available_parallelism().context("read available CPU count")?;
    let capacity = 100.0 * f64::from(u32::try_from(cores.get())?);
    let cpu_labels = deployment.clone();
    meter
        .f64_observable_gauge("process.cpu.utilization")
        .with_unit("1")
        .with_callback(move |observer| {
            let mut sys = cpu_system.lock().unwrap_or_else(PoisonError::into_inner);
            sys.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), false, cpu);
            if let Some(process) = sys.process(pid) {
                observer.observe(f64::from(process.cpu_usage()) / capacity, &cpu_labels);
            }
        })
        .build();

    let memory_system = Mutex::new(System::new().context("initialize process RSS sampling")?);
    meter
        .u64_observable_gauge("process.memory.usage")
        .with_unit("By")
        .with_callback(move |observer| {
            let mut sys = memory_system.lock().unwrap_or_else(PoisonError::into_inner);
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids),
                false,
                ProcessRefreshKind::nothing().with_memory(),
            );
            if let Some(process) = sys.process(pid) {
                observer.observe(process.memory(), &deployment);
            }
        })
        .build();
    Ok(())
}

struct RequestLayer;

struct RequestSample {
    started: Instant,
    attributes: Vec<KeyValue>,
}

impl Visit for RequestSample {
    fn record_str(&mut self, field: &Field, value: &str) {
        let safe = match field.name() {
            "http.route" => crate::logging::route(value),
            "http.request.method" if value == "_OTHER" => Some("_OTHER"),
            "http.request.method" => crate::logging::method(value),
            _ => None,
        };
        if let Some(value) = safe {
            self.attributes
                .push(KeyValue::new(field.name(), value.to_owned()));
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "http.response.status_code" && (100..=599).contains(&value) {
            self.attributes.push(KeyValue::new(field.name(), value));
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn Debug) {}
}

impl Layer<Registry> for RequestLayer {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, Registry>) {
        if let (Some(http), Some(span)) = (HTTP.get(), ctx.span(id)) {
            let mut sample = RequestSample {
                started: Instant::now(),
                attributes: http.deployment.to_vec(),
            };
            attrs.record(&mut sample);
            span.extensions_mut().insert(sample);
            http.active.add(1, &http.deployment);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, Registry>) {
        if let Some(span) = ctx.span(id)
            && let Some(sample) = span.extensions_mut().get_mut::<RequestSample>()
        {
            values.record(sample);
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, Registry>) {
        if let (Some(http), Some(span)) = (HTTP.get(), ctx.span(&id))
            && let Some(sample) = span.extensions_mut().remove::<RequestSample>()
        {
            http.active.add(-1, &http.deployment);
            http.count.add(1, &sample.attributes);
            http.duration
                .record(sample.started.elapsed().as_secs_f64(), &sample.attributes);
        }
    }
}
