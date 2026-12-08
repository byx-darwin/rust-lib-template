//! Reconstruct registered JSON fields with a shared traversal budget.
//! Input may be a JSON string field or JSON rendered via tracing's display visitor.
use serde_json::{Map, Value, json};

use super::{HIDDEN, cause, known_contact, safe_sql};

pub(super) const TRUNCATED: &str = "[TRUNCATED]";
const REDACTED: &str = "[REDACTED]";
const MAX_DEPTH: usize = 6;
const MAX_ITEMS: usize = 16;
const MAX_NODES: usize = 64;

#[derive(Default)]
pub(super) struct Budget {
    nodes: usize,
    pub(super) truncated: bool,
}

pub(super) fn key(raw: &str) -> &'static str {
    if raw.len() > 64 {
        return "unclassified";
    }
    match raw
        .to_ascii_lowercase()
        .replace(['-', '_', '.'], "")
        .as_str()
    {
        "authorization" | "proxyauthorization" => "authorization",
        "cookie" => "cookie",
        "setcookie" => "setcookie",
        "password" | "passwd" => "password",
        "token" | "accesstoken" | "refreshtoken" => "token",
        "secret" | "clientsecret" => "secret",
        "apikey" | "xapikey" => "apikey",
        "privatekey" => "privatekey",
        "orderid" => "order_id",
        "phone" | "mobile" => "phone",
        "email" => "email",
        "userid" => "user_id",
        "db" => "db",
        "sql" => "sql",
        "statement" => "statement",
        "dbstatement" => "db.statement",
        "binds" | "bindings" => "binds",
        "dbbinds" | "dbbindings" => "db.binds",
        "context" => "context",
        "items" => "items",
        "data" => "data",
        "attributes" => "attributes",
        "headers" => "headers",
        "nested" => "nested",
        "contacts" => "contacts",
        "error" => "error",
        "causes" | "errorcauses" | "errorchain" | "chain" => "causes",
        "stack" | "stacktrace" | "frames" | "errorstack" | "exceptionstacktrace" => "stack",
        "message" => "message",
        "type" | "r#type" => "type",
        "location" => "location",
        _ => "unclassified",
    }
}

pub(super) fn mask(key: &str) -> Option<&'static str> {
    Some(match key {
        "authorization" | "cookie" | "setcookie" | "password" | "token" | "secret" | "apikey"
        | "privatekey" | "order_id" | "binds" | "db.binds" => REDACTED,
        "phone" => "[PHONE]",
        "email" => "[EMAIL]",
        "user_id" => "[USER_ID]",
        _ => return None,
    })
}

// Frame names are emitted only for exact pairs from the installed Laravel session driver.
fn frame(value: &Value) -> Value {
    let Some(obj) = value.as_object() else {
        return json!(HIDDEN);
    };
    let module = "laravel::session::database";
    let function = match obj.get("function").and_then(Value::as_str) {
        Some("DatabaseStore::read") => "DatabaseStore::read",
        Some("DatabaseStore::write") => "DatabaseStore::write",
        Some("DatabaseStore::sessions") => "DatabaseStore::sessions",
        _ => return json!(HIDDEN),
    };
    if obj.get("module").and_then(Value::as_str) != Some(module) {
        return json!(HIDDEN);
    }
    let mut out = json!({"module":module,"function":function});
    if let Some(line) = obj
        .get("line")
        .and_then(Value::as_u64)
        .filter(|n| (1..=1_000_000).contains(n))
    {
        out["line"] = json!(line);
    }
    out
}

impl Budget {
    pub(super) fn parse(&mut self, name: &str, raw: &str) -> Value {
        match serde_json::from_str::<Value>(raw) {
            Ok(value) => self.value(name, &value, 0),
            Err(_) if name == "error" => json!(cause(raw)),
            Err(_) => json!(HIDDEN),
        }
    }

    fn value(&mut self, field: &str, v: &Value, depth: usize) -> Value {
        if depth > MAX_DEPTH || self.nodes >= MAX_NODES {
            self.truncated = true;
            return json!(TRUNCATED);
        }
        self.nodes += 1;
        if let Some(mask) = mask(field) {
            return json!(mask);
        }
        match (field, v) {
            ("sql" | "db.statement" | "statement", _) => {
                json!(v.as_str().map_or(safe_sql::HIDDEN, safe_sql::statement))
            }
            ("frame", _) => frame(v),
            ("cause" | "error" | "message", Value::String(text)) => json!(cause(text)),
            ("type", Value::String(text)) if text == "sqlx_core::error::Error" => {
                json!("sqlx_core::error::Error")
            }
            (
                "error" | "cause" | "context" | "items" | "data" | "attributes" | "headers"
                | "nested" | "contacts" | "db",
                Value::Object(fields),
            ) => {
                let mut out = Map::new();
                for (i, (name, val)) in fields.iter().enumerate() {
                    if i >= MAX_ITEMS || self.nodes >= MAX_NODES {
                        self.truncated = true;
                        out.insert("truncated".into(), json!(TRUNCATED));
                        break;
                    }
                    let k = key(name);
                    // Unknown keys can themselves contain private data. Collapse them to one
                    // marker.
                    let projected = self.value(k, val, depth + 1);
                    out.insert(k.to_owned(), projected);
                }
                Value::Object(out)
            }
            (
                "stack" | "causes" | "context" | "items" | "data" | "attributes" | "headers"
                | "nested" | "contacts",
                Value::Array(items),
            ) => {
                let item_kind = match field {
                    "stack" => "frame",
                    "causes" => "cause",
                    _ => "context",
                };
                let mut out = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if i >= MAX_ITEMS || self.nodes >= MAX_NODES {
                        self.truncated = true;
                        out.push(json!(TRUNCATED));
                        break;
                    }
                    out.push(self.value(item_kind, item, depth + 1));
                }
                Value::Array(out)
            }
            ("context", Value::String(text)) => {
                json!(known_contact(text).unwrap_or_else(|| HIDDEN.to_owned()))
            }
            _ => json!(HIDDEN),
        }
    }
}
