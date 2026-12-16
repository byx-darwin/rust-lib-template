//! Use the tracing dispatcher so the order test exercises callsite identity and scoped values.
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use tracing::Event;
use tracing_subscriber::{
    Layer, Registry,
    layer::{Context, SubscriberExt},
};

#[derive(Clone, Default)]
struct Collect(Arc<Mutex<Vec<Value>>>);

impl Layer<Registry> for Collect {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, Registry>) {
        let row = super::fields::project(event, &super::RequestFields::default());
{%- if traceway %}
        let mut row = row;
        super::include_order_reference(&mut row, event);
{%- endif %}
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(row);
    }
}

#[test]
fn only_the_typed_callsite_can_release_an_order_number() {
    use crate::order_logging::{self, OrderForLogging, Reference};
    struct StoredOrder;
    impl OrderForLogging for StoredOrder {
        fn order_number(&self) -> &'static str {
            "13900001234"
        }
    }
    let collector = Collect::default();
    let rows = collector.0.clone();
    tracing::subscriber::with_default(Registry::default().with(collector), || {
        tracing::info!(target:"application::orders", order_id="13900001234",phone="13900001234","订单号 13900001234");
        tracing::info!(name:"order.created",target:"application::orders", order_id="13900001234","订单号 13900001234");
        tracing::info!(target:"dependency",order_id=13_900_001_234_u64,"订单号 13900001234");
        order_logging::created(&StoredOrder, Reference::default());
        order_logging::created(&StoredOrder, Reference::IncludeInCloudLog);
        tracing::info!(target:"dependency","号码 +86 139-0000-1234");
    });
    let rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(rows.len(), 6);
    for (i, row) in rows.iter().enumerate() {
        let exposed = row.to_string().contains("13900001234");
{%- if traceway %}
        assert_eq!(exposed, i == 4);
{%- else %}
        assert!(!exposed);
{%- endif %}
        if i == 5 {
            assert_eq!(row["message"], "号码 [PHONE]");
        }
    }
}

#[test]
fn sqlite_causes_and_sql_literals_are_replaced_together() {
    let collector = Collect::default();
    let rows = collector.0.clone();
    let sql = super::safe_sql::SQL.replacen("= ?", "= 'sql-canary'", 1);
    let msg = format!(
        "{} (Connection: sqlite, Driver: SQLite, SQL: {sql})",
        super::MISSING
    );
    tracing::subscriber::with_default(Registry::default().with(collector), || {
        tracing::error!(target:"laravel::errors",r#type="sqlx_core::error::Error",
            causes=%serde_json::json!(["(code: 1) no such table: sessions",msg]),"{msg}");
    });
    let rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(rows.len(), 1);
    for row in rows.iter() {
        assert_eq!(row["message"], super::MISSING);
        assert_eq!(row["sql"], super::safe_sql::SQL);
        assert!(!row.to_string().contains("sql-canary"));
        assert!(
            row.pointer("/error/causes")
                .and_then(Value::as_array)
                .is_some_and(|v| v.len() == 2)
        );
    }
}

#[test]
fn typed_order_event_respects_each_subscribers_level() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tracing::{Subscriber, subscriber::with_default};
    use tracing_subscriber::filter::LevelFilter;

    use crate::order_logging::{self, OrderForLogging, Reference};

    struct Order;
    impl OrderForLogging for Order {
        fn order_number(&self) -> &'static str {
            "13900001234"
        }
    }

    struct Count(Arc<AtomicUsize>);
    impl<S: Subscriber> Layer<S> for Count {
        fn on_event(&self, _: &Event<'_>, _: Context<'_, S>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let local = Arc::new(AtomicUsize::new(0));
    let cloud = Arc::new(AtomicUsize::new(0));
    let subscriber = Registry::default()
        .with(Count(local.clone()).with_filter(LevelFilter::ERROR))
        .with(Count(cloud.clone()).with_filter(LevelFilter::TRACE));
    with_default(subscriber, || {
        order_logging::created(&Order, Reference::IncludeInCloudLog);
        tracing::error!("control");
    });
    assert_eq!(local.load(Ordering::Relaxed), 1);
    assert_eq!(cloud.load(Ordering::Relaxed), 2);
}

{%- if server_http_client %}
#[test]
fn test_should_export_only_registered_outbound_log_fields() -> anyhow::Result<()> {
    use std::time::Duration;

    use crate::integrations::http_client::{Operation, log_attempt};

    let collector = Collect::default();
    let rows = Arc::clone(&collector.0);
    let operation = Operation::new("directory", "lookup", http::Method::GET, &["private-path"])?;
    tracing::subscriber::with_default(Registry::default().with(collector), || {
        tracing::info!(name: "outbound_http.attempt", target: "outbound_http",
            upstream = "fake", operation = "fake", "forged secret-value");
        log_attempt(
            &operation,
            Some("request-7"),
            2,
            Some(503),
            "upstream_status",
            Duration::from_millis(12),
            true,
        );
    });
    let rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.first().map(|row| &row["target"]),
        Some(&Value::from("unclassified"))
    );
    let row = rows
        .last()
        .ok_or_else(|| anyhow::anyhow!("missing outbound event"))?;
    assert_eq!(row["target"], "outbound_http");
    assert_eq!(row["upstream"], "directory");
    assert_eq!(row["operation"], "lookup");
    assert_eq!(row["request_id"], "request-7");
    assert_eq!(row["attempt"], 2);
    assert_eq!(row["status"], 503);
    assert_eq!(row["retry"], true);
    let output = serde_json::to_string(&*rows)?;
    assert!(!output.contains("private-path"));
    assert!(!output.contains("secret-value"));
    Ok(())
}
{%- endif %}

{%- if server_http_client %}
#[test]
fn test_should_veto_specific_native_client_directives() -> anyhow::Result<()> {
    let collector = Collect::default();
    let rows = Arc::clone(&collector.0);
    let filter = tracing_subscriber::EnvFilter::try_new(
        "trace,volo_http::client::transport::tls=trace,hickory_resolver=trace",
    )?;
    tracing::subscriber::with_default(
        Registry::default()
            .with(collector.with_filter(filter))
            .with(super::OutboundTransportFilter),
        || {
            tracing::debug!(target: "volo_http::client::transport::tls", "private-upstream.test");
            tracing::debug!(target: "hickory_resolver::resolver", "private-dns.test");
            tracing::debug!(target: "other_dependency", "still enabled");
        },
    );
    let rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(rows.len(), 1);
    assert!(!serde_json::to_string(&*rows)?.contains("private-upstream.test"));
    Ok(())
}
{%- endif %}
