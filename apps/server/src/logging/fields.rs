//! Visit only known fields and cap formatting work before allocating any event buffer.
#![allow(
    clippy::indexing_slicing,
    reason = "All indexed values are serde_json records. Mutable paths are constructed from maps \
              or null, and reads return null for absent fields."
)]

#[path = "structured.rs"]
mod structured;

use std::{
    fmt::{self, Write as _},
    sync::LazyLock,
};

use regex::RegexSet;
use serde_json::{Value, json};
use tracing::{
    Event,
    field::{Field, Visit},
};

use super::{HIDDEN, MISSING, RequestFields, safe_sql};

// Only release a fixed label and marker when the entire value has the registered shape.
static CONTACTS: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
    RegexSet::new([
        r"\A(?:\+86[ -]?)?1[3-9][0-9][ -]?[0-9]{4}[ -]?[0-9]{4}\z",
        r"(?i)\A[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}\z",
    ])
    .ok()
});

fn known_contact(input: &str) -> Option<String> {
    let (label, text) = input.split_once(' ')?;
    if text.len() > 320 {
        return None;
    }
    let (rule, mask) = match label {
        "号码" | "手机号" | "phone" => (0, "[PHONE]"),
        "邮箱" | "email" => (1, "[EMAIL]"),
        _ => return None,
    };
    CONTACTS
        .as_ref()?
        .matches(text)
        .matched(rule)
        .then(|| format!("{label} {mask}"))
}

const MAX_FIELD_BYTES: usize = 4096;
const MAX_EVENT_TEXT_BYTES: usize = 16 * 1024;
const MAX_EVENT_FIELDS: usize = 32;
// Requests lasting longer than a day exceed the supported timing range.
const MAX_DURATION_MS: f64 = 86_400_000.0;

struct Limited(String);
impl fmt::Write for Limited {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.0.len().saturating_add(s.len()) > MAX_FIELD_BYTES {
            return Err(fmt::Error);
        }
        self.0.push_str(s);
        Ok(())
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    extra: Value,
    budget: structured::Budget,
    bytes: usize,
    count: usize,
    kind: Option<&'static str>,
    location: Option<(u32, u32)>,
    status: Option<u16>,
    duration: Option<f64>,
    masked: serde_json::Map<String, Value>,
    dropped: bool,
}

fn cause(raw: &str) -> String {
    match raw {
        MISSING => MISSING.to_owned(),
        "(code: 1) no such table: sessions"
        | "error returned from database: (code: 1) no such table: sessions" => raw.to_owned(),
        _ if let Some(sql) = safe_sql::from_error_message(raw) => format!("{MISSING}; SQL: {sql}"),
        _ if let Some(sql) = raw.strip_prefix("SQL: ") => {
            format!("SQL: {}", safe_sql::statement(sql))
        }
        _ => HIDDEN.to_owned(),
    }
}

impl Fields {
    fn accept_field(&mut self) -> bool {
        if self.count >= MAX_EVENT_FIELDS {
            self.budget.truncated = true;
            return false;
        }
        self.count += 1;
        true
    }

    fn needs_text(key: &str) -> bool {
        matches!(
            key,
            "message"
                | "type"
                | "location"
                | "causes"
                | "context"
                | "error"
                | "stack"
                | "sql"
                | "db"
                | "db.statement"
        )
    }

    fn insert(&mut self, key: &str, value: Value) {
        match key {
            "db.statement" => self.extra["db"]["statement"] = value,
            "db.binds" => self.extra["db"]["binds"] = value,
            "stack" | "causes" => self.extra["error"][key] = value,
            "error" | "db" => {
                // Keep a map for sibling fields even if the original object is malformed.
                let entry = &mut self.extra[key];
                if let Value::Object(values) = value {
                    for (k, v) in values {
                        entry[k] = v;
                    }
                } else if key == "error" {
                    entry["message"] = value;
                } else {
                    entry["unclassified"] = value;
                }
            }
            _ => self.extra[key] = value,
        }
    }

    fn mask(&mut self, key: &str) {
        self.dropped = true;
        if key == "db.binds" {
            self.insert(key, json!("[REDACTED]"));
        } else if let Some(mask) = structured::mask(key) {
            self.masked.insert(key.to_owned(), json!(mask));
        } else if Self::needs_text(key) && !matches!(key, "message" | "type" | "location") {
            self.insert(
                key,
                json!(if matches!(key, "sql" | "db.statement") {
                    safe_sql::HIDDEN
                } else {
                    HIDDEN
                }),
            );
        } else if key == "unclassified" {
            self.masked.insert("unclassified".into(), json!(HIDDEN));
        }
    }

    fn oversize(&mut self, key: &str) {
        self.budget.truncated = true;
        if matches!(key, "sql" | "db.statement") {
            self.insert(key, json!(safe_sql::HIDDEN));
        } else if !matches!(key, "message" | "type" | "location") {
            self.insert(key, json!(structured::TRUNCATED));
        }
    }

    fn text(&mut self, key: &str, value: &str) {
        if !Self::needs_text(key) {
            self.mask(key);
            return;
        }
        if value.len() > MAX_FIELD_BYTES
            || self.bytes.saturating_add(value.len()) > MAX_EVENT_TEXT_BYTES
        {
            self.oversize(key);
            return;
        }
        self.bytes += value.len();
        match key {
            "message" => value.clone_into(&mut self.message),
            "type" => {
                self.kind = Some(if value == "sqlx_core::error::Error" {
                    "sqlx_core::error::Error"
                } else {
                    HIDDEN
                });
            }
            "location" => {
                self.location = value.rsplit_once(':').and_then(|(prefix, col)| {
                    let (_, line) = prefix.rsplit_once(':')?;
                    let line = line.parse::<u32>().ok()?;
                    let col = col.parse::<u32>().ok()?;
                    ((1..=1_000_000).contains(&line) && col <= 100_000).then_some((line, col))
                });
            }
            "sql" | "db.statement" => {
                self.dropped |= value != safe_sql::SQL;
                self.insert(key, json!(safe_sql::statement(value)));
            }
            _ => {
                let projected = self.budget.parse(key, value);
                self.dropped = true;
                self.insert(key, projected);
            }
        }
    }

    fn native_error_message(&mut self, error: &dyn std::error::Error) -> Value {
        let mut buffer = Limited(String::new());
        if self.bytes >= MAX_EVENT_TEXT_BYTES
            || write!(buffer, "{error}").is_err()
            || self.bytes + buffer.0.len() > MAX_EVENT_TEXT_BYTES
        {
            self.budget.truncated = true;
            return json!(structured::TRUNCATED);
        }
        self.bytes += buffer.0.len();
        json!(cause(&buffer.0))
    }
}

impl Visit for Fields {
    fn record_str(&mut self, f: &Field, value: &str) {
        if self.accept_field() {
            self.text(structured::key(f.name()), value);
        }
    }

    fn record_debug(&mut self, f: &Field, value: &dyn fmt::Debug) {
        if !self.accept_field() {
            return;
        }
        let key = structured::key(f.name());
        if !Self::needs_text(key) {
            self.mask(key);
            return;
        }
        let mut buffer = Limited(String::new());
        if self.bytes >= MAX_EVENT_TEXT_BYTES || write!(buffer, "{value:?}").is_err() {
            self.oversize(key);
        } else {
            self.text(key, &buffer.0);
        }
    }

    fn record_error(&mut self, f: &Field, error: &(dyn std::error::Error + 'static)) {
        if !self.accept_field() {
            return;
        }
        let key = structured::key(f.name());
        if key != "error" {
            self.mask(key);
            return;
        }
        let message = self.native_error_message(error);
        let mut cursor = error.source();
        let mut causes = Vec::new();
        while let Some(source) = cursor {
            if causes.len() >= 16 || self.bytes >= MAX_EVENT_TEXT_BYTES {
                self.budget.truncated = true;
                causes.push(json!(structured::TRUNCATED));
                break;
            }
            causes.push(self.native_error_message(source));
            cursor = source.source();
        }
        self.dropped = true;
        self.insert("error", json!({"message":message,"causes":causes}));
    }

    fn record_u64(&mut self, f: &Field, v: u64) {
        if !self.accept_field() {
            return;
        }
        if f.name() == "status" {
            self.status = u16::try_from(v).ok().filter(|s| (100..=599).contains(s));
        } else {
            self.mask(structured::key(f.name()));
        }
    }
    fn record_i64(&mut self, f: &Field, v: i64) {
        if let Ok(n) = u64::try_from(v) {
            self.record_u64(f, n);
        } else if self.accept_field() {
            self.mask(structured::key(f.name()));
        }
    }
    fn record_f64(&mut self, f: &Field, v: f64) {
        if !self.accept_field() {
            return;
        }
        if f.name() == "duration_ms" && (0.0..=MAX_DURATION_MS).contains(&v) {
            self.duration = Some(v);
        } else {
            self.mask(structured::key(f.name()));
        }
    }
}

{%- if server_http_client %}
fn outbound(event: &Event<'_>) -> Value {
    struct Outbound(serde_json::Map<String, Value>);

    impl Visit for Outbound {
        fn record_debug(&mut self, _: &Field, _: &dyn fmt::Debug) {}

        fn record_str(&mut self, field: &Field, value: &str) {
            if matches!(
                field.name(),
                "upstream" | "operation" | "request_id" | "outcome"
            ) && value.len() <= 48
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            {
                self.0.insert(field.name().into(), json!(value));
            }
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            if matches!(field.name(), "attempt" | "status") {
                self.0.insert(field.name().into(), json!(value));
            }
        }

        fn record_f64(&mut self, field: &Field, value: f64) {
            if field.name() == "duration_ms" && (0.0..=MAX_DURATION_MS).contains(&value) {
                self.0.insert(field.name().into(), json!(value));
            }
        }

        fn record_bool(&mut self, field: &Field, value: bool) {
            if field.name() == "retry" {
                self.0.insert(field.name().into(), json!(value));
            }
        }
    }

    let mut fields = Outbound(serde_json::Map::new());
    event.record(&mut fields);
    fields.0.extend([
        ("timestamp".into(), json!(super::now())),
        ("level".into(), json!("debug")),
        ("target".into(), json!("outbound_http")),
        ("message".into(), json!("outbound HTTP attempt")),
        ("redaction.policy_version".into(), json!("1")),
        ("redaction.applied".into(), json!(true)),
    ]);
    Value::Object(fields.0)
}

{%- endif %}
pub(super) fn project(event: &Event<'_>, request: &RequestFields) -> Value {
{%- if server_http_client %}
    if crate::integrations::http_client::trusted_log(event.metadata()) {
        return outbound(event);
    }
{%- endif %}
    let mut fields = Fields::default();
    event.record(&mut fields);
    let meta = event.metadata();
    let mut row = json!({"timestamp":super::now(), "level":meta.level().as_str().to_ascii_lowercase(),
        "target":"unclassified","message":HIDDEN,"redaction.policy_version":"1","redaction.applied":true});
    if let Value::Object(extra) = fields.extra {
        for (key, value) in extra {
            row[key] = value;
        }
    }
    if !fields.masked.is_empty() {
        if row.get("context").is_none() {
            row["context"] = Value::Object(fields.masked);
        } else if let Some(obj) = row["context"].as_object_mut() {
            obj.extend(fields.masked);
        } else {
            row["fields"] = Value::Object(fields.masked);
        }
    }
    if fields.budget.truncated {
        row["truncated"] = json!(true);
    }
    if let Some(route) = request.route {
        row["route"] = json!(route);
    }
    if crate::order_logging::trusted(meta) {
        row["target"] = json!("application::orders");
        row["event"] = json!("order.created");
        row["message"] = json!("Order created");
        row["order_id"] = json!("[REDACTED]");
    } else if meta.target() == "laravel::request"
        && meta.module_path() == Some("laravel::foundation::kernel")
        && matches!(*meta.level(), tracing::Level::INFO | tracing::Level::DEBUG)
        && meta.fields().field("duration_ms").is_some()
        && request.method.is_some()
        && let Some(status) = fields.status
    {
        row["target"] = json!("laravel::request");
        row["status"] = json!(status);
        let method = request.method.unwrap_or("HTTP");
        let route = request.route.unwrap_or("[UNMATCHED]");
        row["message"] = json!(format!("{method} {route} {status}"));
        if let Some(ms) = fields.duration {
            row["duration_ms"] = json!(ms);
        }
    } else if meta.target() == "laravel::errors" {
        row["target"] = json!("laravel::errors");
        if fields.message == MISSING
            || fields
                .message
                .starts_with("no such table: sessions (Connection: sqlite,")
        {
            row["message"] = json!(MISSING);
            row["sql"] =
                json!(safe_sql::from_error_message(&fields.message).unwrap_or(safe_sql::HIDDEN));
        }
        if let Some(kind) = fields.kind {
            row["error"]["type"] = json!(kind);
        }
        if let Some((line, column)) = fields.location {
            row["error"]["line"] = json!(line);
            row["error"]["column"] = json!(column);
        }
    } else if let Some(contact) = known_contact(&fields.message) {
        row["message"] = json!(contact);
    }
    let replaced = fields.budget.truncated
        || fields.dropped
        || row["message"].as_str() != Some(fields.message.as_str())
        || row["target"].as_str() != Some(meta.target())
        || row.get("order_id").is_some()
        || row.get("error").is_some();
    row["redaction.applied"] = json!(replaced);
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_matching_preserves_only_the_mask() {
        assert_eq!(
            known_contact("号码 +86 139-0000-1234").as_deref(),
            Some("号码 [PHONE]")
        );
        assert!(known_contact("订单号 13900001234").is_none());
        assert!(known_contact("phone 13900001234 unclassified").is_none());
    }

    #[test]
    fn session_query_is_rebuilt_or_withheld() {
        let sql = safe_sql::SQL.replace("= ?", "= 'test-private'");
        assert_eq!(safe_sql::statement(&sql), safe_sql::SQL);
        assert_eq!(
            safe_sql::statement(&sql.replace("sessions", "other")),
            safe_sql::HIDDEN
        );
        assert_eq!(
            safe_sql::statement(&format!("{sql}; select 1")),
            safe_sql::HIDDEN
        );
    }
}

#[cfg(test)]
mod structured_tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use serde_json::{Value, json};
    use tracing::Event;
    use tracing_subscriber::{
        Layer, Registry,
        layer::{Context, SubscriberExt},
    };

    use super::{HIDDEN, MISSING, RequestFields, project, safe_sql};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Value>>);
    impl Layer<Registry> for Capture {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, Registry>) {
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = project(
                event,
                &RequestFields {
                    method: Some("GET"),
                    route: Some("/api/version"),
                },
            );
        }
    }

    fn capture(emit: impl FnOnce()) -> Value {
        let layer = Capture::default();
        tracing::subscriber::with_default(Registry::default().with(layer.clone()), emit);
        layer
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    #[test]
    fn request_target_and_an_active_request_cannot_authorize_third_party_duration() {
        for duration in [0.75, 13_900_001_234.0] {
            let row = capture(
                || tracing::info!(target:"laravel::request",status=200_u64,duration_ms=duration,"GET /api/version 200"),
            );
            assert!(row.get("duration_ms").is_none());
            assert!(!row.to_string().contains("13900001234"));
        }
    }

    #[test]
    fn statement_fields_retain_only_the_registered_shape() {
        let sql = safe_sql::SQL.replace("= ?", "= 'sensitive-probe'");
        let row = capture(
            || tracing::info!(sql=%sql, db.statement="select * from private_table", db.binds=?["sensitive-bind"], "query"),
        );
        assert_eq!(row["sql"], safe_sql::SQL);
        assert_eq!(row["db"]["statement"], safe_sql::HIDDEN);
        assert_eq!(row["db"]["binds"], "[REDACTED]");
        assert!(!row.to_string().contains("sensitive"));
    }

    #[test]
    fn context_projects_objects_and_arrays_without_copying_dynamic_keys() {
        let input = json!({"items":[
            {"email":"sensitive-value","Order_ID":123_456_789,"X-Api-Key":{"raw":"sensitive-value"}},
            {"db":{"statement":safe_sql::SQL,"binds":[123_456_789]}},
            "phone +86 139-0000-1234",
            {"sensitive-key":"sensitive-value"}
        ]});
        let row = capture(|| tracing::info!(context=%input,"provider"));
        let items = &row["context"]["items"];
        assert_eq!(items[0]["email"], "[EMAIL]");
        assert_eq!(items[0]["order_id"], "[REDACTED]");
        assert_eq!(items[0]["apikey"], "[REDACTED]");
        assert_eq!(items[1]["db"]["statement"], safe_sql::SQL);
        assert_eq!(items[1]["db"]["binds"], "[REDACTED]");
        assert_eq!(items[2], "phone [PHONE]");
        assert!(!row.to_string().contains("sensitive") && !row.to_string().contains("123456789"));
    }

    #[test]
    fn error_objects_project_each_cause_and_only_reviewed_stack_frames() {
        let input = json!({
            "message":MISSING,"causes":[{"message":MISSING},"sensitive-cause"],
            "stack":[{"module":"laravel::session::database","function":"DatabaseStore::read","line":61,
                       "path":"/sensitive-dir/file","locals":{"x":"sensitive-local"}},
                      {"module":"sensitive-module","function":"read","line":42}]
        }).to_string();
        let row = capture(|| tracing::error!(error = input.as_str(), "database error"));
        let error = &row["error"];
        assert_eq!(error["message"], MISSING);
        assert_eq!(error["causes"][0]["message"], MISSING);
        assert_eq!(error["causes"][1], HIDDEN);
        assert_eq!(
            error["stack"][0],
            json!({"module":"laravel::session::database","function":"DatabaseStore::read","line":61})
        );
        assert_eq!(error["stack"][1], HIDDEN);
        assert!(!row.to_string().contains("sensitive"));
    }

    #[test]
    fn native_error_visitor_walks_sources_and_masks_unrecognized_messages() {
        #[derive(Debug)]
        struct Wrapped(std::io::Error);
        impl std::fmt::Display for Wrapped {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("private-wrapper")
            }
        }
        impl std::error::Error for Wrapped {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let err = Wrapped(std::io::Error::other(MISSING));
        let row = capture(|| tracing::error!(error = &err as &dyn std::error::Error, "failed"));
        assert_eq!(row["error"]["message"], HIDDEN);
        assert_eq!(row["error"]["causes"], json!([MISSING]));
        assert!(!row.to_string().contains("private-wrapper"));
    }

    #[test]
    fn malformed_and_oversized_context_are_explicitly_withheld() {
        for input in ["{".to_owned(), "private".repeat(900)] {
            let row = capture(|| tracing::info!(context=%input,"event"));
            assert!(matches!(
                row["context"].as_str(),
                Some("[UNCLASSIFIED]" | "[TRUNCATED]")
            ));
        }
        let values = vec!["private"; 200];
        let input = json!(values);
        let row = capture(|| tracing::info!(context=%input,"event"));
        assert_eq!(row["truncated"], true);
        assert!(row.to_string().contains("[TRUNCATED]") && row.to_string().len() < 4096);
    }
}
