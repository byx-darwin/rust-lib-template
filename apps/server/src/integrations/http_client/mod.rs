//! Bounded JSON and Protobuf requests to configured HTTPS upstreams.

mod config;
mod dns;
mod transport;

#[cfg(test)]
pub(crate) mod tests;

use std::{
    collections::{HashMap, hash_map::Entry},
    fmt,
    io::{self, Write},
    num::NonZeroUsize,
    sync::Arc,
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode};
use laravel::config::Env;
use prost::Message;
use rand::RngExt;
use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::{Instant, sleep, timeout_at},
};
use url::Url;

pub use self::config::{Upstream, UpstreamSettings};
use self::{
    config::{PROCESS_LIMIT, identifier},
    transport::{Endpoint, OutboundRequest},
};

static PROCESS_PERMITS: Semaphore = Semaphore::const_new(PROCESS_LIMIT);

/// How an application allows a registered operation to be sent again.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Retry {
    /// Send the request once.
    #[default]
    Never,
    /// The application confirms that repeating the operation has no side effects.
    ReadOnly,
    /// The upstream explicitly deduplicates requests with the same idempotency key.
    Idempotent,
}

/// JSON or Protobuf representation on the wire.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Protocol {
    /// JSON with `application/json`.
    #[default]
    Json,
    /// Binary Protobuf using the template's `application/x-protobuf`.
    Protobuf,
    /// Binary Protobuf using `application/protobuf`.
    ProtobufStandard,
}

impl Protocol {
    /// Return the expected HTTP media type.
    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Protobuf => "application/x-protobuf",
            Self::ProtobufStandard => "application/protobuf",
        }
    }
}

#[derive(Clone, Copy)]
enum Representation {
    Message(Protocol),
    Empty(Option<Protocol>),
}

impl Representation {
    const fn request(self) -> Option<Protocol> {
        match self {
            Self::Message(protocol) => Some(protocol),
            Self::Empty(protocol) => protocol,
        }
    }

    const fn response(self) -> Option<Protocol> {
        match self {
            Self::Message(protocol) => Some(protocol),
            Self::Empty(_) => None,
        }
    }
}

/// Trusted application operation with a fixed method and path.
#[derive(Clone)]
pub struct Operation {
    upstream: String,
    name: String,
    method: Method,
    segments: Vec<String>,
    retry: Retry,
}

impl fmt::Debug for Operation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Operation")
            .field("upstream", &self.upstream)
            .field("name", &self.name)
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

impl Operation {
    /// Define a named operation relative to its configured upstream.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid names, an unsupported method, or invalid path segments.
    pub fn new(
        upstream: &str,
        name: &str,
        method: Method,
        segments: &[&str],
    ) -> Result<Self, ClientError> {
        if !identifier(upstream)
            || !identifier(name)
            || !matches!(
                method,
                Method::GET
                    | Method::HEAD
                    | Method::POST
                    | Method::PUT
                    | Method::PATCH
                    | Method::DELETE
            )
            || segments.len() > 32
            || segments.iter().any(|value| invalid_segment(value))
        {
            return Err(ClientError::InvalidRequest);
        }
        Ok(Self {
            upstream: upstream.to_owned(),
            name: name.to_owned(),
            method,
            segments: segments.iter().map(ToString::to_string).collect(),
            retry: Retry::Never,
        })
    }

    /// Allow retries under the application's knowledge of this operation.
    #[must_use]
    pub const fn retry(mut self, policy: Retry) -> Self {
        self.retry = policy;
        self
    }

    fn attempts(&self, key: Option<&str>) -> Result<usize, ClientError> {
        match self.retry {
            Retry::Never => Ok(1),
            Retry::ReadOnly if matches!(self.method, Method::GET | Method::HEAD) => Ok(3),
            Retry::Idempotent if key.is_some_and(identifier) => Ok(3),
            Retry::ReadOnly | Retry::Idempotent => Err(ClientError::InvalidRequest),
        }
    }

    fn url(&self, base: &Url, query: &[(&str, &str)]) -> Result<Url, ClientError> {
        let mut url = base.clone();
        url.path_segments_mut()
            .map_err(|()| ClientError::InvalidRequest)?
            .pop_if_empty()
            .extend(&self.segments);
        if !query.is_empty() {
            if query.len() > 32
                || query
                    .iter()
                    .any(|(key, value)| !identifier(key) || value.len() > 1024)
            {
                return Err(ClientError::InvalidRequest);
            }
            url.query_pairs_mut().extend_pairs(query);
        }
        if url.as_str().len() > 8192 {
            return Err(ClientError::InvalidRequest);
        }
        Ok(url)
    }
}

fn invalid_segment(value: &str) -> bool {
    value.is_empty()
        || value.len() > 128
        || matches!(value, "." | "..")
        || value
            .bytes()
            .any(|byte| byte.is_ascii_control() || matches!(byte, b'/' | b'\\' | b'%'))
}

/// Per-call values supplied by the application. Authentication and query values
/// are excluded from diagnostic formatting.
#[derive(Clone, Copy, Default)]
#[non_exhaustive]
pub struct CallOptions<'a> {
    /// Query parameters, encoded as URL data.
    pub query: &'a [(&'a str, &'a str)],
    /// Provider-specific Authorization header, marked sensitive by the client.
    pub authorization: Option<&'a HeaderValue>,
    /// Stable, non-secret upstream deduplication key.
    pub idempotency_key: Option<&'a str>,
    /// Request ID generated by the application or supplied by a trusted caller.
    pub request_id: Option<&'a str>,
    /// Trace parent generated by the application, for opted-in upstreams.
    pub traceparent: Option<&'a str>,
}

impl fmt::Debug for CallOptions<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CallOptions")
            .finish_non_exhaustive()
    }
}

/// A validated Retry-After value supplied by an upstream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetryAfter {
    /// Relative number of seconds.
    Seconds(u64),
    /// HTTP date.
    Date(SystemTime),
}

impl RetryAfter {
    fn parse(value: &HeaderValue) -> Option<Self> {
        let value = value.to_str().ok()?;
        if value.len() <= 20 && value.bytes().all(|byte| byte.is_ascii_digit()) {
            return value.parse().ok().map(Self::Seconds);
        }
        httpdate::parse_http_date(value).ok().map(Self::Date)
    }

    fn delay(self) -> Duration {
        match self {
            Self::Seconds(seconds) => Duration::from_secs(seconds),
            Self::Date(date) => date.duration_since(SystemTime::now()).unwrap_or_default(),
        }
    }
}

/// Sanitized failure from the outbound HTTP client.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ClientError {
    /// Invalid client or upstream configuration.
    #[error("invalid outbound HTTP configuration")]
    Configuration,
    /// The named upstream is not configured.
    #[error("outbound HTTP upstream is not configured")]
    UnknownUpstream,
    /// The operation or its input violates the request contract.
    #[error("invalid outbound HTTP request")]
    InvalidRequest,
    /// The application or upstream concurrency limit was reached.
    #[error("outbound HTTP capacity exhausted")]
    Busy,
    /// DNS returned a prohibited address.
    #[error("outbound HTTP destination rejected")]
    Destination,
    /// The attempt or whole call exceeded its allocated time.
    #[error("outbound HTTP deadline exceeded")]
    Timeout,
    /// A verified temporary network failure occurred.
    #[error("temporary outbound HTTP transport failure")]
    TemporaryTransport,
    /// DNS, TLS, or the transport encountered another failure.
    #[error("outbound HTTP transport failure")]
    Transport,
    /// The upstream responded with a non-success status.
    #[error("upstream returned HTTP {status}")]
    Status {
        /// Status received before reading any response body.
        status: StatusCode,
        /// Parsed upstream retry time when present and valid.
        retry_after: Option<RetryAfter>,
    },
    /// Request body exceeds the allowed encoded size.
    #[error("outbound HTTP request too large")]
    RequestTooLarge,
    /// Response body exceeds the configured size.
    #[error("outbound HTTP response too large")]
    ResponseTooLarge,
    /// The response does not declare the expected representation.
    #[error("unexpected outbound HTTP media type")]
    MediaType,
    /// The response could not be decoded.
    #[error("invalid outbound HTTP response")]
    Decode,
}

/// Shared Laravel service that owns the client connections and concurrency limits.
#[derive(Clone, Debug)]
pub struct Client {
    endpoints: Arc<HashMap<String, Endpoint>>,
}

impl Client {
    /// Build reusable clients for configured upstreams.
    ///
    /// # Errors
    ///
    /// Returns an error if two configured upstreams have the same name or transport setup fails.
    pub fn new(upstreams: impl IntoIterator<Item = Upstream>) -> Result<Self, ClientError> {
        let mut endpoints = HashMap::new();
        for upstream in upstreams {
            let Entry::Vacant(entry) = endpoints.entry(upstream.name.clone()) else {
                return Err(ClientError::Configuration);
            };
            entry.insert(Endpoint::new(upstream)?);
        }
        Ok(Self {
            endpoints: Arc::new(endpoints),
        })
    }

    /// Read `HTTP_CLIENT_UPSTREAMS` and build the Laravel service.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid configuration or transport setup.
    pub fn from_env(env: &Env) -> Result<Self, ClientError> {
        Self::new(Upstream::from_env(env)?)
    }

    /// Send an optional JSON body and decode a JSON success response.
    ///
    /// # Errors
    ///
    /// Returns a sanitized outbound request, response, or configuration error.
    pub async fn send_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        operation: &Operation,
        body: Option<&Req>,
        options: CallOptions<'_>,
    ) -> Result<Resp, ClientError> {
        self.json(
            operation,
            body,
            options,
            Representation::Message(Protocol::Json),
            |response| serde_json::from_slice(&response).map_err(|_| ClientError::Decode),
        )
        .await
    }

    /// Send a JSON body and require an empty successful response.
    ///
    /// # Errors
    ///
    /// Returns an error for a nonempty success response or an outbound failure.
    pub async fn send_json_empty<Req: Serialize>(
        &self,
        operation: &Operation,
        body: Option<&Req>,
        options: CallOptions<'_>,
    ) -> Result<(), ClientError> {
        self.json(
            operation,
            body,
            options,
            Representation::Empty(Some(Protocol::Json)),
            |_| Ok(()),
        )
        .await
    }

    async fn json<Req: Serialize, T>(
        &self,
        operation: &Operation,
        body: Option<&Req>,
        options: CallOptions<'_>,
        representation: Representation,
        decode: fn(Bytes) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        let endpoint = self.endpoint(operation)?;
        let _permits = Self::acquire(endpoint)?;
        let started = Instant::now();
        let body = body
            .map(|value| encode_json(value, endpoint.settings.request_bytes))
            .transpose()?;
        Self::execute(
            endpoint,
            operation,
            body,
            representation,
            options,
            started,
            decode,
        )
        .await
    }

    /// Send an optional binary Protobuf body and decode a Protobuf success response.
    ///
    /// # Errors
    ///
    /// Returns a sanitized outbound request, response, or configuration error.
    pub async fn send_protobuf<Req: Message, Resp: Message + Default>(
        &self,
        operation: &Operation,
        body: Option<&Req>,
        protocol: Protocol,
        options: CallOptions<'_>,
    ) -> Result<Resp, ClientError> {
        self.protobuf(
            operation,
            body,
            options,
            Representation::Message(protocol),
            |response| Resp::decode(response).map_err(|_| ClientError::Decode),
        )
        .await
    }

    /// Send a binary Protobuf body and require an empty successful response.
    ///
    /// # Errors
    ///
    /// Returns an error for a nonempty success response, an invalid protocol, or an outbound
    /// failure.
    pub async fn send_protobuf_empty<Req: Message>(
        &self,
        operation: &Operation,
        body: Option<&Req>,
        protocol: Protocol,
        options: CallOptions<'_>,
    ) -> Result<(), ClientError> {
        self.protobuf(
            operation,
            body,
            options,
            Representation::Empty(Some(protocol)),
            |_| Ok(()),
        )
        .await
    }

    async fn protobuf<Req: Message, T>(
        &self,
        operation: &Operation,
        body: Option<&Req>,
        options: CallOptions<'_>,
        representation: Representation,
        decode: fn(Bytes) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        if representation.request() == Some(Protocol::Json) {
            return Err(ClientError::InvalidRequest);
        }
        let endpoint = self.endpoint(operation)?;
        let _permits = Self::acquire(endpoint)?;
        let started = Instant::now();
        let body = body
            .map(|value| {
                if value.encoded_len() > endpoint.settings.request_bytes {
                    return Err(ClientError::RequestTooLarge);
                }
                Ok(Bytes::from(value.encode_to_vec()))
            })
            .transpose()?;
        Self::execute(
            endpoint,
            operation,
            body,
            representation,
            options,
            started,
            decode,
        )
        .await
    }

    /// Send a bodyless request whose successful response must have an empty body.
    ///
    /// # Errors
    ///
    /// Returns an error for a nonempty successful response or any outbound failure.
    pub async fn send_empty(
        &self,
        operation: &Operation,
        options: CallOptions<'_>,
    ) -> Result<(), ClientError> {
        let endpoint = self.endpoint(operation)?;
        let _permits = Self::acquire(endpoint)?;
        Self::execute(
            endpoint,
            operation,
            None,
            Representation::Empty(None),
            options,
            Instant::now(),
            |_| Ok(()),
        )
        .await
    }

    fn endpoint(&self, operation: &Operation) -> Result<&Endpoint, ClientError> {
        self.endpoints
            .get(&operation.upstream)
            .ok_or(ClientError::UnknownUpstream)
    }

    fn acquire(
        endpoint: &Endpoint,
    ) -> Result<(SemaphorePermit<'_>, SemaphorePermit<'static>), ClientError> {
        let upstream = endpoint
            .permits
            .try_acquire()
            .map_err(|_| ClientError::Busy)?;
        let process = PROCESS_PERMITS
            .try_acquire()
            .map_err(|_| ClientError::Busy)?;
        Ok((upstream, process))
    }

    async fn execute<T>(
        endpoint: &Endpoint,
        operation: &Operation,
        body: Option<Bytes>,
        representation: Representation,
        options: CallOptions<'_>,
        started: Instant,
        decode: impl Fn(Bytes) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        let attempts = operation.attempts(options.idempotency_key)?;
        let request_id = options.request_id.filter(|value| identifier(value));
        let url = operation.url(&endpoint.base, options.query)?;
        let request = OutboundRequest::new(
            &url,
            operation.method.clone(),
            body,
            representation,
            endpoint.settings,
            options,
        )?;
        let deadline = started + endpoint.settings.total_timeout();

        let mut attempt = 1;
        loop {
            let attempt_started = Instant::now();
            if attempt_started >= deadline {
                return Err(ClientError::Timeout);
            }
            let attempt_deadline = if attempts == 1 {
                deadline
            } else {
                deadline.min(
                    attempt_started + Duration::from_millis(endpoint.settings.attempt_timeout_ms),
                )
            };
            let headers_deadline = attempt_deadline
                .min(attempt_started + Duration::from_millis(endpoint.settings.headers_timeout_ms));
            let headers = timeout_at(headers_deadline, endpoint.request(&request, attempt))
                .await
                .unwrap_or(Err(ClientError::Timeout));
            let (status, result) = match headers {
                Ok(response) => (
                    Some(response.status().as_u16()),
                    timeout_at(attempt_deadline, endpoint.read_response(&request, response))
                        .await
                        .unwrap_or(Err(ClientError::Timeout))
                        .and_then(&decode),
                ),
                Err(error) => (None, Err(error)),
            };
            let delay = result
                .as_ref()
                .err()
                .and_then(|error| retry_delay(error, attempt, attempts));
            let wait =
                delay.filter(|delay| deadline.saturating_duration_since(Instant::now()) > *delay);
            log_attempt(
                operation,
                request_id,
                attempt,
                status,
                match &result {
                    Ok(_) => "success",
                    Err(error) => error.category(),
                },
                attempt_started.elapsed(),
                wait.is_some(),
            );
            if let Some(delay) = wait
                && timeout_at(deadline, sleep(delay)).await.is_ok()
                && Instant::now() < deadline
            {
                attempt += 1;
                continue;
            }
            return result;
        }
    }
}

pub(crate) fn log_attempt(
    operation: &Operation,
    request_id: Option<&str>,
    attempt: usize,
    status: Option<u16>,
    outcome: &'static str,
    elapsed: Duration,
    retry: bool,
) {
    tracing::debug!(
        name: "outbound_http.attempt",
        target: "outbound_http",
        upstream = operation.upstream.as_str(),
        operation = operation.name.as_str(),
        request_id,
        attempt,
        outcome,
        status,
        duration_ms = elapsed.as_secs_f64() * 1000.0,
        retry,
        "outbound HTTP attempt"
    );
}

pub(crate) fn trusted_log(meta: &tracing::Metadata<'_>) -> bool {
    meta.name() == "outbound_http.attempt" && meta.module_path() == Some(module_path!())
}

impl ClientError {
    const fn category(&self) -> &'static str {
        match self {
            Self::Configuration | Self::UnknownUpstream => "configuration",
            Self::InvalidRequest | Self::RequestTooLarge => "invalid_request",
            Self::Busy => "busy",
            Self::Destination => "destination",
            Self::Timeout => "timeout",
            Self::TemporaryTransport | Self::Transport => "transport",
            Self::Status { .. } => "upstream_status",
            Self::ResponseTooLarge => "response_too_large",
            Self::MediaType | Self::Decode => "invalid_response",
        }
    }
}

fn retry_delay(error: &ClientError, attempt: usize, max_attempts: usize) -> Option<Duration> {
    if attempt >= max_attempts {
        return None;
    }
    let upstream = match error {
        ClientError::Status {
            status:
                StatusCode::TOO_MANY_REQUESTS
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT,
            retry_after,
        } => retry_after.map_or(Duration::ZERO, RetryAfter::delay),
        ClientError::TemporaryTransport | ClientError::Timeout => Duration::ZERO,
        _ => return None,
    };
    let ceiling = if attempt == 1 { 200 } else { 400 };
    Some(upstream.max(Duration::from_millis(rand::rng().random_range(0..=ceiling))))
}

struct LimitedJson {
    bytes: Vec<u8>,
    limit: NonZeroUsize,
    exceeded: bool,
}

impl Write for LimitedJson {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        if chunk.len() > self.limit.get().saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(io::Error::other("outbound JSON size exceeded"));
        }
        self.bytes.extend_from_slice(chunk);
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_json(value: &impl Serialize, limit: usize) -> Result<Bytes, ClientError> {
    let mut writer = LimitedJson {
        bytes: Vec::new(),
        limit: NonZeroUsize::new(limit).ok_or(ClientError::Configuration)?,
        exceeded: false,
    };
    serde_json::to_writer(&mut writer, value).map_err(|_| {
        if writer.exceeded {
            ClientError::RequestTooLarge
        } else {
            ClientError::InvalidRequest
        }
    })?;
    Ok(Bytes::from(writer.bytes))
}
