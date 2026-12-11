//! The public error contract at the Laravel router boundary.

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    middleware::{Next as AxumNext, from_fn},
    response::Response,
};
use laravel::{
    http::{
        HeaderMap, HeaderValue, IntoResponse, Method, Middleware, Next, RequestId, StatusCode,
        header,
    },
    validation::InvalidInput,
};
use serde::Serialize;
{%- if server_protobuf %}
use server_support::protobuf;
{%- endif %}

const REQUEST_ID: &str = "x-request-id";
const PROBLEM_JSON: &str = "application/problem+json";
const JSON: &str = "application/json";

/// A public API error. Its title and field names must be safe for clients to read.
#[derive(Debug, Clone)]
pub(crate) struct ApiError {
    status: StatusCode,
    code: &'static str,
    title: &'static str,
{%- if server_protobuf %}
    rpc: i32,
{%- endif %}
    violations: Vec<Violation>,
}

#[derive(Debug, Clone, Serialize)]
struct Violation {
    field: &'static str,
    code: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Problem<'a> {
    #[serde(rename = "type")]
    kind: String,
    title: &'static str,
    status: u16,
    code: &'static str,
    request_id: &'a str,
    #[serde(skip_serializing_if = "<[Violation]>::is_empty")]
    violations: &'a [Violation],
}

impl ApiError {
    /// Return the public classification for an HTTP status.
    pub(crate) fn from_status(status: StatusCode) -> Self {
        let (code, title, rpc) = match status {
            StatusCode::BAD_REQUEST => ("INVALID_REQUEST_BODY", "Invalid request body", 3),
            StatusCode::UNAUTHORIZED => ("UNAUTHENTICATED", "Authentication is required", 16),
            StatusCode::FORBIDDEN => ("PERMISSION_DENIED", "Permission denied", 7),
            StatusCode::NOT_FOUND => ("ROUTE_NOT_FOUND", "Route not found", 5),
            StatusCode::METHOD_NOT_ALLOWED => ("METHOD_NOT_ALLOWED", "Method not allowed", 12),
            StatusCode::CONFLICT => ("STATE_CONFLICT", "Resource state conflict", 10),
            StatusCode::PRECONDITION_FAILED => ("PRECONDITION_FAILED", "Precondition failed", 9),
            StatusCode::PAYLOAD_TOO_LARGE => (
                "REQUEST_BODY_TOO_LARGE",
                "Request body exceeds the route limit",
                8,
            ),
            StatusCode::UNSUPPORTED_MEDIA_TYPE => (
                "UNSUPPORTED_MEDIA_TYPE",
                "Unsupported request media type",
                3,
            ),
            StatusCode::UNPROCESSABLE_ENTITY => {
                ("VALIDATION_FAILED", "Request validation failed", 3)
            }
            StatusCode::TOO_MANY_REQUESTS => ("RATE_LIMITED", "Request quota exceeded", 8),
            StatusCode::INTERNAL_SERVER_ERROR => ("INTERNAL_ERROR", "Internal server error", 13),
            StatusCode::BAD_GATEWAY => ("BAD_GATEWAY", "Invalid upstream response", 14),
            StatusCode::SERVICE_UNAVAILABLE => {
                ("SERVICE_UNAVAILABLE", "Service temporarily unavailable", 14)
            }
            StatusCode::GATEWAY_TIMEOUT => ("GATEWAY_TIMEOUT", "Upstream request timed out", 4),
            _ if status.is_client_error() => ("REQUEST_REJECTED", "Request rejected", 3),
            _ => ("SERVER_ERROR", "Server error", 13),
        };
{%- unless server_protobuf %}
        let _ = rpc;
{%- endunless %}
        Self {
            status,
            code,
            title,
{%- if server_protobuf %}
            rpc,
{%- endif %}
            violations: Vec::new(),
        }
    }

    /// Give a specific cause a stable code, a public title and a canonical RPC classification.
    pub(crate) const fn with_reason(
        mut self,
        code: &'static str,
        title: &'static str,
        rpc: i32,
    ) -> Self {
        self.code = code;
        self.title = title;
{%- if server_protobuf %}
        self.rpc = rpc;
{%- else %}
        let _ = rpc;
{%- endif %}
        self
    }

    /// Add a field path declared by the application and a public validation code.
    pub(crate) fn with_violation(mut self, field: &'static str, code: &'static str) -> Self {
        self.violations.push(Violation { field, code });
        self
    }

    /// Attach the typed error to a response, preserving its status and headers.
    pub(crate) fn annotate(self, response: &mut Response) {
        response.extensions_mut().insert(self);
    }
{%- if server_protobuf and server_rate_limit %}
    /// Return the selected RPC classification for a direct PB response.
    pub(crate) const fn rpc(&self) -> i32 {
        self.rpc
    }
{%- endif %}

    fn problem(&self, request_id: &str) -> Body {
        laravel::http::Json(Problem {
            kind: format!(
                "/problems/{}",
                self.code.to_ascii_lowercase().replace('_', "-")
            ),
            title: self.title,
            status: self.status.as_u16(),
            code: self.code,
            request_id,
            violations: &self.violations,
        })
        .into_response()
        .into_http()
        .into_body()
    }
{%- if server_protobuf %}
    fn protobuf(&self, request_id: &str) -> Vec<u8> {
        protobuf::encode_public_error(
            self.rpc,
            self.title,
            self.code,
            request_id,
            self.violations.iter().map(|item| (item.field, item.code)),
        )
    }
{%- endif %}
}

impl IntoResponse for ApiError {
    fn into_response(self) -> laravel::http::Response {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = self.status;
        self.annotate(&mut response);
        laravel::http::Response::from_http(response)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Json,
{%- if server_protobuf %}
    Protobuf,
{%- endif %}
}

fn encoding(path: &str) -> Option<Encoding> {
    if path == "/api" || path.starts_with("/api/") {
        return Some(Encoding::Json);
    }
{%- if server_protobuf %}
    if path == "/pb" || path.starts_with("/pb/") {
        return Some(Encoding::Protobuf);
    }
{%- endif %}
    None
}

/// The public validation fields declared at a route that owns the input schema.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PublicValidationFields(pub(crate) &'static [&'static str]);

impl Middleware for PublicValidationFields {
    async fn handle(
        &self,
        mut request: laravel::http::Request,
        next: Next,
    ) -> laravel::Result<laravel::http::Response> {
        request.extensions_mut().insert(*self);
        Ok(next.run(request).await)
    }
}

/// Capture safe details while Laravel still has the typed error and matched route.
pub(crate) fn capture(
    response: laravel::http::Response,
    source: &laravel::Error,
    request: &laravel::http::Request,
) -> laravel::http::Response {
    let Some(api) = ApiRequest::get(request) else {
        return response;
    };
    let mut response = response.into_http();
    let source_status = source.status();
    if response.status().is_redirection()
        && (source_status == StatusCode::UNPROCESSABLE_ENTITY
            || (source_status == StatusCode::UNAUTHORIZED
                && response
                    .headers()
                    .get_all(header::WWW_AUTHENTICATE)
                    .iter()
                    .any(|value| {
                        value
                            .to_str()
                            .is_ok_and(|challenge| !challenge.trim().is_empty())
                    })))
    {
        *response.status_mut() = source_status;
        response.headers_mut().remove(header::LOCATION);
    }
{%- if server_protobuf %}
    if api.encoding == Encoding::Protobuf
        && response.status() == StatusCode::PAYLOAD_TOO_LARGE
        && !protobuf::accepts_content_type(
            request
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
        )
    {
        *response.status_mut() = StatusCode::UNSUPPORTED_MEDIA_TYPE;
    }
{%- endif %}
    // A renderer may have already supplied a more specific public business error.
    if response.status() == StatusCode::UNPROCESSABLE_ENTITY
        && response
            .extensions()
            .get::<ApiError>()
            .is_none_or(|error| error.status != response.status())
        && let Some(invalid) = source.downcast_ref::<InvalidInput>()
        && let Some(fields) = request.extension::<PublicValidationFields>()
    {
        let mut error = ApiError::from_status(response.status());
        for &field in fields.0 {
            if invalid.errors().contains_key(field) {
                error = error.with_violation(field, "INVALID_FIELD");
            }
        }
        error.annotate(&mut response);
    }
    laravel::http::Response::from_http(api.render(response, || request.current_route().is_some()))
}

/// Normalize API errors before Laravel finalizes request logs and response streaming.
#[derive(Debug)]
pub(crate) struct RenderApiErrors;

impl Middleware for RenderApiErrors {
    async fn handle(
        &self,
        request: laravel::http::Request,
        next: Next,
    ) -> laravel::Result<laravel::http::Response> {
        let api = ApiRequest::get(&request);
        let response = next.run(request).await;
        let Some(api) = api else {
            return Ok(response);
        };
        Ok(laravel::http::Response::from_http(api.render(
            response.into_http(),
            || {
                // Laravel records the route in its request context after global middleware starts.
                laravel::http::Request::from_http(Request::new(Body::empty()))
                    .current_route()
                    .is_some()
            },
        )))
    }
}

/// Establish the API request ID before Laravel and cover earlier application rejections.
pub(crate) fn wrap(router: Router) -> Router {
    router.layer(from_fn(use_server_request_id))
}

async fn use_server_request_id(mut request: Request, next: AxumNext) -> Response {
    let Some(format) = encoding(request.uri().path()) else {
        return next.run(request).await;
    };
    request.headers_mut().remove(REQUEST_ID);
    let id = RequestId::of(request.headers());
    let Ok(id) = HeaderValue::from_str(id.as_str()) else {
        // Laravel RequestId emits ASCII header values. Keep its kernel fallback if that changes.
        return next.run(request).await;
    };
    request.headers_mut().insert(REQUEST_ID, id.clone());
    let api = Arc::new(ApiRequest::new(
        format,
        request.method(),
        request.headers(),
        id,
    ));
    request.extensions_mut().insert(Arc::clone(&api));

    let mut response = next.run(request).await;
    if needs_encoding(&response) {
        // A middleware prepended by the application can return before our Laravel middleware.
        // Finish the old error body within a bound so Laravel can record the completed response.
        let old_body = std::mem::replace(response.body_mut(), Body::empty());
        let _ =
            tokio::time::timeout(Duration::from_millis(50), to_bytes(old_body, 16 * 1024)).await;
    }
    api.render(response, || false)
}

#[derive(Debug, Clone)]
struct EncodedError;

fn needs_encoding(response: &Response) -> bool {
    let status = response.status();
    (status.is_client_error() || status.is_server_error())
        && response.extensions().get::<EncodedError>().is_none()
}

#[derive(Debug)]
struct ApiRequest {
    encoding: Encoding,
    head: bool,
    id: HeaderValue,
    accept: Vec<HeaderValue>,
}

impl ApiRequest {
    fn new(encoding: Encoding, method: &Method, headers: &HeaderMap, id: HeaderValue) -> Self {
        Self {
            encoding,
            head: method == Method::HEAD,
            id,
            accept: if encoding == Encoding::Json {
                headers.get_all(header::ACCEPT).iter().cloned().collect()
            } else {
                Vec::new()
            },
        }
    }

    fn get(request: &laravel::http::Request) -> Option<Arc<Self>> {
        if let Some(api) = request.extension::<Arc<Self>>() {
            return Some(Arc::clone(api));
        }
        let format = encoding(request.uri().path())?;
        let id = HeaderValue::from_str(request.id()?).ok()?;
        Some(Arc::new(Self::new(
            format,
            request.method(),
            request.headers(),
            id,
        )))
    }

    fn render(&self, mut response: Response, matched_route: impl FnOnce() -> bool) -> Response {
        response.headers_mut().insert(REQUEST_ID, self.id.clone());
        if !needs_encoding(&response) {
            return response;
        }
        let status = response.status();
        let error = response
            .extensions_mut()
            .remove::<ApiError>()
            .filter(|error| error.status == status)
            .unwrap_or_else(|| {
                let error = ApiError::from_status(status);
                if status == StatusCode::NOT_FOUND && matched_route() {
                    error.with_reason("RESOURCE_NOT_FOUND", "Resource not found", 5)
                } else {
                    error
                }
            });

        let request_id = self.id.to_str().unwrap_or_default();
        let (media_type, body) = match self.encoding {
            Encoding::Json => (
                json_media_type(&self.accept),
                if self.head {
                    Body::empty()
                } else {
                    error.problem(request_id)
                },
            ),
{%- if server_protobuf %}
            Encoding::Protobuf => (
                protobuf::CONTENT_TYPE,
                if self.head {
                    Body::empty()
                } else {
                    Body::from(error.protobuf(request_id))
                },
            ),
{%- endif %}
        };
        *response.body_mut() = body;
        let headers = response.headers_mut();
        for name in [
            header::CONTENT_LENGTH,
            header::CONTENT_ENCODING,
            header::ETAG,
            header::LAST_MODIFIED,
        ] {
            headers.remove(name);
        }
        if status != StatusCode::RANGE_NOT_SATISFIABLE {
            headers.remove(header::CONTENT_RANGE);
        }
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(media_type));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if self.encoding == Encoding::Json {
            headers.append(header::VARY, HeaderValue::from_static("Accept"));
        }
        response.extensions_mut().insert(EncodedError);
        response
    }
}

fn json_media_type(accept: &[HeaderValue]) -> &'static str {
    if quality(accept, JSON) > quality(accept, PROBLEM_JSON) {
        JSON
    } else {
        PROBLEM_JSON
    }
}

fn quality(accept: &[HeaderValue], media_type: &str) -> f32 {
    accept
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(split_media_ranges)
        .filter_map(|value| {
            let (range, weight) = value
                .split_once(';')
                .map_or((value, None), |(range, tail)| (range, Some(tail)));
            let range = range.trim();
            let specificity = if range.eq_ignore_ascii_case(media_type) {
                3
            } else if range.eq_ignore_ascii_case("application/*") {
                2
            } else if range == "*/*" {
                1
            } else {
                return None;
            };
            // Neither offered representation carries media parameters.
            let weight = match weight {
                None => 1.0,
                Some(weight) => {
                    let (name, value) = weight.trim().split_once('=')?;
                    if !name.trim().eq_ignore_ascii_case("q") {
                        return None;
                    }
                    value
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|q| (0.0..=1.0).contains(q))?
                }
            };
            Some((specificity, weight))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)))
        .map_or(0.0, |(_, quality)| quality)
}

fn split_media_ranges(value: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    value.split(move |character| {
        if escaped {
            escaped = false;
        } else if character == '\\' && quoted {
            escaped = true;
        } else if character == '"' {
            quoted = !quoted;
        } else if character == ',' && !quoted {
            return true;
        }
        false
    })
}

#[cfg(test)]
mod tests;
