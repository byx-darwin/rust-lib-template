//! Optional application hook for the structured order-created event.
//!
//! Implement `OrderForLogging` on the project's stored order type. Pass the domain object,
//! so user-supplied event text or a JSON field cannot opt into disclosing a reference.
use tracing::{
    Event, Level, Metadata,
    callsite::{Callsite, DefaultCallsite},
    field,
};

/// An order loaded or issued by this application's business code.
pub trait OrderForLogging {
    /// The stored business reference. Do not use a contact number or a request field.
    fn order_number(&self) -> &str;
}

/// Explicit per-event disclosure policy.
#[derive(Debug, Default, Clone, Copy)]
pub enum Reference {
    /// Mask the reference.
    #[default]
    Redact,
    /// Permit this domain object's numeric reference in the OTLP `LogRecord`.
    IncludeInCloudLog,
}

fn site() -> &'static DefaultCallsite {
    tracing::callsite! {
        name: "order.created", kind: tracing::metadata::Kind::EVENT,
        target: "application::orders", level: Level::INFO, fields: message
    }
}

pub(crate) fn trusted(meta: &Metadata<'_>) -> bool {
    meta.name() == "order.created" && meta.callsite() == site().metadata().callsite()
}

// Keep the optional identifier out of the raw tracing event (including local console output).
// The scoped value exists only for synchronous dispatch of this one registered callsite.
std::thread_local! {
    static REFERENCE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
{%- if traceway %}
pub(crate) fn reference() -> Option<String> {
    REFERENCE.with_borrow(Clone::clone)
}
{%- endif %}

/// Record creation of an order. Only the cloud Logs sink can read an explicitly permitted ID.
pub fn created(order: &impl OrderForLogging, policy: Reference) {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REFERENCE.replace(self.0.take());
        }
    }
    let meta = site().metadata();
    tracing::dispatcher::get_default(|dispatch| {
        if !dispatch.enabled(meta) {
            return;
        }
        let Some(message) = meta.fields().field("message") else {
            return;
        };
        let id = order.order_number();
        let number = (matches!(policy, Reference::IncludeInCloudLog)
            && (1..=32).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| id.to_owned());
        let _restore = Restore(REFERENCE.replace(number));
        dispatch.event(&Event::new(
            meta,
            &meta
                .fields()
                .value_set(&[(&message, Some(&"Order created" as &dyn field::Value))]),
        ));
    });
}
