use std::{
    io::{self, Write},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    body::Body as ServerBody,
    extract::{Request, State},
    http::{StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::{net::TcpListener, task::JoinHandle};

use super::{
    CallOptions, Client, ClientError, Operation, Protocol, Retry, Upstream, UpstreamSettings,
};

type TestResult = anyhow::Result<()>;

#[tokio::test]
async fn test_should_resolve_configured_client_from_laravel() -> TestResult {
    let env = laravel::config::Env::from_iter([(
        "HTTP_CLIENT_UPSTREAMS",
        r#"{"directory":{"url":"https://example.test","settings":{"response_bytes":16384}}}"#,
    )]);
    let app = crate::app::configure(env)?.try_create()?;
    let client = app.resolve::<Client>().await;
    let operation = Operation::new("directory", "lookup", http::Method::GET, &["users"])?;
    assert_eq!(client.endpoint(&operation)?.settings.response_bytes, 16_384);
    Ok(())
}

#[test]
fn test_should_reject_duplicate_upstream_aliases_from_environment() {
    let env = laravel::config::Env::from_iter([(
        "HTTP_CLIENT_UPSTREAMS",
        r#"{"directory":{"url":"https://first.example.test"},"directory":{"url":"https://second.example.test"}}"#,
    )]);
    assert!(matches!(
        Client::from_env(&env),
        Err(ClientError::Configuration)
    ));
}

#[derive(Clone, PartialEq, Message)]
struct Item {
    #[prost(uint32, tag = "1")]
    id: u32,
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
struct JsonItem {
    id: u32,
}

struct Fixture {
    client: Client,
    attempts: Arc<AtomicUsize>,
    requests: RecordedRequests,
    task: JoinHandle<std::io::Result<()>>,
}

type RecordedRequests = Arc<Mutex<Vec<(Option<http::HeaderValue>, bytes::Bytes)>>>;

impl Fixture {
    fn assert_replay(&self, key: &str, body: &[u8]) {
        let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(requests.len(), 3);
        for (actual_key, actual_body) in requests.iter() {
            assert_eq!(actual_key.as_ref().and_then(|v| v.to_str().ok()), Some(key));
            assert_eq!(actual_body.as_ref(), body);
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(failures: usize, protocol: Protocol) -> anyhow::Result<Fixture> {
    let attempts = Arc::new(AtomicUsize::new(0));
    let requests = RecordedRequests::default();
    let router = Router::new()
        .route(
            "/resource",
            post(
                |State((attempts, protocol, failures, requests)): State<(
                    Arc<AtomicUsize>,
                    Protocol,
                    usize,
                    RecordedRequests,
                )>,
                 request: Request| async move {
                    let count = attempts.fetch_add(1, Ordering::SeqCst);
                    if request
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        != Some(protocol.media_type())
                    {
                        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
                    }
                    let key = request.headers().get("idempotency-key").cloned();
                    let Ok(body) = axum::body::to_bytes(request.into_body(), 1024).await else {
                        return StatusCode::BAD_REQUEST.into_response();
                    };
                    requests
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((key, body.clone()));
                    if count < failures {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [(header::CONTENT_TYPE, "text/html")],
                            "proxy unavailable",
                        )
                            .into_response();
                    }
                    (
                        [(header::CONTENT_TYPE, protocol.media_type())],
                        ServerBody::from(body),
                    )
                        .into_response()
                },
            ),
        )
        .with_state((
            Arc::clone(&attempts),
            protocol,
            failures,
            Arc::clone(&requests),
        ));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream = Upstream::fixture("test", listener.local_addr()?, UpstreamSettings::default())?;
    let client = Client::new([upstream])?;
    let task = tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(Fixture {
        client,
        attempts,
        requests,
        task,
    })
}

#[tokio::test]
async fn test_should_send_json_for_at_most_three_attempts() -> TestResult {
    let fixture = fixture(2, Protocol::Json).await?;
    let operation = Operation::new("test", "echo", axum::http::Method::POST, &["resource"])?
        .retry(Retry::Idempotent);
    let item = JsonItem { id: 41 };
    let response: JsonItem = fixture
        .client
        .send_json(
            &operation,
            Some(&item),
            CallOptions {
                idempotency_key: Some("key-41"),
                ..CallOptions::default()
            },
        )
        .await?;
    assert_eq!(response, item);
    assert_eq!(fixture.attempts.load(Ordering::SeqCst), 3);
    fixture.assert_replay("key-41", &serde_json::to_vec(&item)?);
    Ok(())
}

#[tokio::test]
async fn test_should_resend_protobuf_and_stop_at_three_attempts() -> TestResult {
    let operation = Operation::new("test", "echo", axum::http::Method::POST, &["resource"])?
        .retry(Retry::Idempotent);
    let item = Item { id: 71 };

    let available = fixture(2, Protocol::Protobuf).await?;
    let response: Item = available
        .client
        .send_protobuf(
            &operation,
            Some(&item),
            Protocol::Protobuf,
            CallOptions {
                idempotency_key: Some("key-71"),
                ..CallOptions::default()
            },
        )
        .await?;
    assert_eq!(response, item);
    assert_eq!(available.attempts.load(Ordering::SeqCst), 3);
    available.assert_replay("key-71", &item.encode_to_vec());

    let unavailable = fixture(usize::MAX, Protocol::Protobuf).await?;
    let response = unavailable
        .client
        .send_protobuf::<_, Item>(
            &operation,
            Some(&item),
            Protocol::Protobuf,
            CallOptions {
                idempotency_key: Some("key-71"),
                ..CallOptions::default()
            },
        )
        .await;
    assert!(matches!(
        response,
        Err(ClientError::Status {
            status: StatusCode::SERVICE_UNAVAILABLE,
            ..
        })
    ));
    assert_eq!(unavailable.attempts.load(Ordering::SeqCst), 3);
    unavailable.assert_replay("key-71", &item.encode_to_vec());
    Ok(())
}

#[tokio::test]
async fn test_should_send_a_write_once_by_default() -> TestResult {
    let fixture = fixture(1, Protocol::Json).await?;
    let operation = Operation::new("test", "write", axum::http::Method::POST, &["resource"])?;
    let response = fixture
        .client
        .send_json::<_, JsonItem>(
            &operation,
            Some(&JsonItem { id: 4 }),
            CallOptions::default(),
        )
        .await;
    assert!(matches!(
        response,
        Err(ClientError::Status {
            status: StatusCode::SERVICE_UNAVAILABLE,
            ..
        })
    ));
    assert_eq!(fixture.attempts.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn test_should_require_explicit_empty_responses_for_json_and_protobuf() -> TestResult {
    let operation = Operation::new("test", "empty", http::Method::POST, &["resource"])?;
    for (protocol, response) in [
        (Protocol::Json, &b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 0\r\n\r\n"[..]),
        (Protocol::Protobuf, &b"HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\n\r\n"[..]),
    ] {
        let (upstream, task) = raw_upstream("test", response, UpstreamSettings::default()).await?;
        let client = Client::new([upstream])?;
        let result = if protocol == Protocol::Json {
            client
                .send_json::<(), JsonItem>(&operation, None, CallOptions::default())
                .await
                .map(|_| ())
        } else {
            client
                .send_protobuf::<Item, Item>(&operation, None, protocol, CallOptions::default())
                .await
                .map(|_| ())
        };
        task.abort();
        assert!(matches!(result, Err(ClientError::Decode)), "{protocol:?}");
    }
    Ok(())
}

async fn raw_upstream(
    name: &str,
    reply: &'static [u8],
    settings: UpstreamSettings,
) -> anyhow::Result<(Upstream, JoinHandle<anyhow::Result<()>>)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream = Upstream::fixture(name, listener.local_addr()?, settings)?;
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            anyhow::ensure!(head.len() < 8192, "fixture received oversized headers");
            head.push(stream.read_u8().await?);
        }
        stream.write_all(reply).await?;
        // Hold the connection open to exercise timeouts and early status handling.
        std::future::pending::<()>().await;
        Ok(())
    });
    Ok((upstream, task))
}

{%- if traceway %}
// Called by the isolated Traceway process fixture with the real application logger installed.
#[cfg(unix)]
pub(crate) async fn exercise_outbound_logging() -> TestResult {
    use volo::net::DefaultIncoming;
    use volo_http::server::{
        Server,
        route::{Router as VoloRouter, get},
    };

    let (tls, authority) = tls_fixture().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut upstream = Upstream::new("test", "https://origin.test", UpstreamSettings::default())?;
    upstream.fixture = Some(listener.local_addr()?);
    upstream.fixture_ca = Some(authority);
    let server = Server::new(VoloRouter::new().route(
        "/resource",
        get(|| async { ([(header::CONTENT_TYPE, "application/json")], r#"{"id":7}"#) }),
    ))
    .tls_config(tls);
    let task = tokio::spawn(server.run(DefaultIncoming::from(listener)));
    let client = Client::new([upstream])?;
    let operation = Operation::new("test", "outbound_fixture", http::Method::GET, &["resource"])?;
    let result = client
        .send_json::<_, JsonItem>(
            &operation,
            None::<&()>,
            CallOptions {
                query: &[("code", "private-fixture-query")],
                authorization: Some(&http::HeaderValue::from_static(
                    "Bearer private-fixture-auth",
                )),
                ..CallOptions::default()
            },
        )
        .await;
    task.abort();
    let _ = task.await;
    assert_eq!(result?.id, 7);
    tracing::debug!(target: "volo_http::client::transport::tls", "private-fixture-native");
    Ok(())
}
{%- endif %}

#[tokio::test]
async fn test_should_preserve_retry_after_without_waiting_for_error_body() -> TestResult {
    let reply =
        b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 30\r\nContent-Length: 2000000\r\n\r\n";
    let (upstream, task) = raw_upstream("test", reply, UpstreamSettings::default()).await?;
    let client = Client::new([upstream])?;
    let operation =
        Operation::new("test", "read", http::Method::GET, &["resource"])?.retry(Retry::ReadOnly);
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        client.send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default()),
    )
    .await?;
    task.abort();
    assert!(matches!(
        response,
        Err(ClientError::Status {
            status: StatusCode::SERVICE_UNAVAILABLE,
            retry_after: Some(super::RetryAfter::Seconds(30))
        })
    ));
    Ok(())
}

#[tokio::test]
async fn test_should_limit_a_chunked_success_response() -> TestResult {
    let reply = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nabcdefgh\r\n8\r\nijklmnop\r\n";
    let settings = UpstreamSettings::default().with_body_limits(256, 15);
    let (upstream, task) = raw_upstream("test", reply, settings).await?;
    let client = Client::new([upstream])?;
    let operation = Operation::new("test", "read", http::Method::GET, &["resource"])?;
    let response = client
        .send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default())
        .await;
    task.abort();
    assert!(matches!(response, Err(ClientError::ResponseTooLarge)));
    Ok(())
}

#[tokio::test]
async fn test_should_include_a_stalled_success_body_in_the_deadline() -> TestResult {
    let reply = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 9\r\n\r\n{";
    let settings = UpstreamSettings {
        headers_timeout_ms: 100,
        attempt_timeout_ms: 200,
        total_timeout_ms: 250,
        ..UpstreamSettings::default()
    };
    let (upstream, task) = raw_upstream("test", reply, settings).await?;
    let client = Client::new([upstream])?;
    let operation = Operation::new("test", "read", http::Method::GET, &["resource"])?;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default()),
    )
    .await?;
    task.abort();
    assert!(matches!(response, Err(ClientError::Timeout)));
    Ok(())
}

#[tokio::test]
async fn test_should_keep_healthy_upstreams_available_while_one_is_delayed() -> TestResult {
    use std::time::Duration;

    use tokio::sync::Notify;

    let blocker = Arc::new(Notify::new());
    let router = Router::new().route(
        "/resource",
        axum::routing::get({
            let blocker = Arc::clone(&blocker);
            move || {
                let blocker = Arc::clone(&blocker);
                async move {
                    blocker.notify_one();
                    (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "2")])
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let slow = Upstream::fixture(
        "slow",
        listener.local_addr()?,
        UpstreamSettings {
            max_in_flight: 1,
            ..UpstreamSettings::default()
        },
    )?;
    let task = tokio::spawn(async move { axum::serve(listener, router).await });

    let ok =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 8\r\n\r\n{\"id\":7}";
    let (healthy, healthy_task) = raw_upstream("healthy", ok, UpstreamSettings::default()).await?;
    let client = Client::new([slow, healthy])?;
    let slow_operation =
        Operation::new("slow", "read", http::Method::GET, &["resource"])?.retry(Retry::ReadOnly);
    let busy_operation = slow_operation.clone();
    let reader = client.clone();
    let pending = tokio::spawn(async move {
        reader
            .send_json::<_, JsonItem>(&slow_operation, None::<&()>, CallOptions::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), blocker.notified()).await?;

    let rejected = client
        .send_json::<_, JsonItem>(&busy_operation, None::<&()>, CallOptions::default())
        .await;
    assert!(matches!(rejected, Err(ClientError::Busy)));
    let operation = Operation::new("healthy", "read", http::Method::GET, &["resource"])?;
    let healthy: JsonItem = client
        .send_json(&operation, None::<&()>, CallOptions::default())
        .await?;
    assert_eq!(healthy.id, 7);

    pending.abort();
    task.abort();
    healthy_task.abort();
    Ok(())
}

#[test]
fn test_should_reject_mixed_public_and_private_dns_answers() -> TestResult {
    let permitted = "1.1.1.1:443".parse()?;
    let local = "[::ffff:127.0.0.1]:443".parse()?;
    assert_eq!(
        super::transport::checked_addresses([permitted])?,
        [permitted]
    );
    assert!(matches!(
        super::transport::checked_addresses([permitted, local]),
        Err(ClientError::Destination)
    ));
    Ok(())
}

#[cfg(unix)]
async fn tls_fixture() -> anyhow::Result<(volo::net::tls::ServerTlsConfig, Vec<u8>)> {
    let temporary = tempfile::tempdir()?;
    // Generate an ephemeral test CA and leaf, so no private keys live in the repository.
    tokio::fs::write(
        temporary.path().join("extensions.cnf"),
        r"
[req]
distinguished_name = dn
[dn]
[ca]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
[server]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:origin.test
",
    )
    .await?;
    openssl(
        temporary.path(),
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=fixture CA",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
            "-config",
            "extensions.cnf",
            "-extensions",
            "ca",
        ],
    )
    .await?;
    openssl(
        temporary.path(),
        &[
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            "/CN=origin.test",
            "-keyout",
            "server.key",
            "-out",
            "server.csr",
            "-config",
            "extensions.cnf",
        ],
    )
    .await?;
    openssl(
        temporary.path(),
        &[
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "1",
            "-out",
            "server.pem",
            "-extfile",
            "extensions.cnf",
            "-extensions",
            "server",
        ],
    )
    .await?;

    let certificate = tokio::fs::read(temporary.path().join("server.pem")).await?;
    let key = tokio::fs::read(temporary.path().join("server.key")).await?;
    let authority = tokio::fs::read(temporary.path().join("ca.pem")).await?;
    Ok((
        volo::net::tls::ServerTlsConfig::from_pem(certificate, key)?,
        authority,
    ))
}

#[cfg(unix)]
async fn openssl(directory: &std::path::Path, arguments: &[&str]) -> TestResult {
    let output = tokio::process::Command::new("openssl")
        .current_dir(directory)
        .args(arguments)
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "test certificate creation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn test_should_pin_the_socket_and_verify_the_original_https_hostname() -> TestResult {
    use volo::net::DefaultIncoming;
    use volo_http::server::{
        Server,
        route::{Router as VoloRouter, get},
    };

    let (tls, authority) = tls_fixture().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let mut correct = Upstream::new(
        "correct",
        "https://origin.test",
        UpstreamSettings::default(),
    )?;
    correct.fixture = Some(address);
    correct.fixture_ca = Some(authority);
    let mut wrong = Upstream::new("wrong", "https://wrong.test", UpstreamSettings::default())?;
    wrong.fixture = Some(address);
    wrong.fixture_ca.clone_from(&correct.fixture_ca);
    let client = Client::new([correct, wrong])?;
    let server = Server::new(VoloRouter::new().route(
        "/resource",
        get(|| async { ([(header::CONTENT_TYPE, "application/json")], r#"{"id":7}"#) }),
    ))
    .tls_config(tls);
    let task = tokio::spawn(server.run(DefaultIncoming::from(listener)));

    let operation = Operation::new("correct", "read", http::Method::GET, &["resource"])?;
    let success = client
        .send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default())
        .await;
    let operation =
        Operation::new("wrong", "read", http::Method::GET, &["resource"])?.retry(Retry::ReadOnly);
    let failure = client
        .send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default())
        .await;
    task.abort();

    assert_eq!(success?.id, 7);
    assert!(matches!(failure, Err(ClientError::Transport)));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn test_should_close_stalled_tls_handshake_after_request_timeout() -> TestResult {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::oneshot,
        time::timeout,
    };

    let (tls, authority) = tls_fixture().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut upstream = Upstream::new(
        "origin",
        "https://origin.test",
        UpstreamSettings {
            headers_timeout_ms: 1_000,
            ..UpstreamSettings::default()
        },
    )?;
    upstream.fixture = Some(listener.local_addr()?);
    upstream.fixture_ca = Some(authority);
    let client = Client::new([upstream])?;
    let operation = Operation::new("origin", "read", http::Method::GET, &["resource"])?;
    let (first_ready, start_second) = oneshot::channel();

    let server = async {
        let (stream, _) = listener.accept().await?;
        let mut first = tls.acceptor.accept(stream).await?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            anyhow::ensure!(head.len() < 8192, "oversized fixture request");
            head.push(first.read_u8().await?);
        }
        first_ready
            .send(())
            .map_err(|()| anyhow::anyhow!("second request canceled"))?;

        let (mut stalled, _) = listener.accept().await?;
        assert_eq!(stalled.read_u8().await?, 22, "expected a TLS ClientHello");
        first
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await?;
        first.flush().await?;
        // Keep the first socket open. Old Volo could reuse it and detach the stalled handshake.
        let mut remaining = Vec::new();
        stalled.read_to_end(&mut remaining).await?;
        Ok::<_, anyhow::Error>(())
    };
    let first = client.send_empty(&operation, CallOptions::default());
    let second = async {
        start_second.await?;
        Ok::<_, anyhow::Error>(client.send_empty(&operation, CallOptions::default()).await)
    };
    let (server, first, second) = timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(server, first, second)
    })
    .await?;
    server?;
    first?;
    assert!(matches!(second?, Err(ClientError::Timeout)));
    Ok(())
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + 'static {
        let writer = self.clone();
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish()
    }
}

#[tokio::test]
async fn test_should_keep_query_and_authorization_out_of_timeout_logs() -> TestResult {
    use tracing::instrument::WithSubscriber as _;

    let reply = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 9\r\n\r\n{";
    let settings = UpstreamSettings {
        headers_timeout_ms: 100,
        attempt_timeout_ms: 200,
        total_timeout_ms: 250,
        ..UpstreamSettings::default()
    };
    let (upstream, task) = raw_upstream("test", reply, settings).await?;
    let client = Client::new([upstream])?;
    let operation = Operation::new("test", "read", http::Method::GET, &["resource"])?;
    let capture = Capture::default();
    let subscriber = capture.subscriber();
    let options = CallOptions {
        query: &[("code", "private-query-canary")],
        authorization: Some(&http::HeaderValue::from_static(
            "Bearer private-auth-canary",
        )),
        request_id: Some("request-7"),
        ..CallOptions::default()
    };
    let result = client
        .send_json::<_, JsonItem>(&operation, None::<&()>, options)
        .with_subscriber(subscriber)
        .await;
    task.abort();
    assert!(matches!(result, Err(ClientError::Timeout)));

    let bytes = capture.0.lock().unwrap_or_else(PoisonError::into_inner);
    let log = std::str::from_utf8(&bytes)?;
    assert!(log.contains("outbound HTTP attempt"));
    assert!(log.contains("request-7"));
    assert!(!log.contains("private-query-canary"));
    assert!(!log.contains("private-auth-canary"));
    Ok(())
}

#[tokio::test]
async fn test_should_bound_waiting_for_headers_before_the_total_deadline() -> TestResult {
    use std::time::Duration;

    let settings = UpstreamSettings {
        headers_timeout_ms: 100,
        attempt_timeout_ms: 1_000,
        total_timeout_ms: 1_500,
        ..UpstreamSettings::default()
    };
    let (upstream, task) = raw_upstream("test", b"", settings).await?;
    let client = Client::new([upstream])?;
    let operation = Operation::new("test", "read", http::Method::GET, &["resource"])?;
    let response = tokio::time::timeout(
        Duration::from_millis(600),
        client.send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default()),
    )
    .await;
    task.abort();
    assert!(matches!(response, Ok(Err(ClientError::Timeout))));
    Ok(())
}

#[tokio::test]
async fn test_should_log_malformed_success_as_a_decode_failure() -> TestResult {
    use tracing::instrument::WithSubscriber as _;

    let reply =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5\r\n\r\nfalse";
    let (upstream, task) = raw_upstream("test", reply, UpstreamSettings::default()).await?;
    let client = Client::new([upstream])?;
    let operation =
        Operation::new("test", "read", http::Method::GET, &["resource"])?.retry(Retry::ReadOnly);
    let capture = Capture::default();
    let result = client
        .send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default())
        .with_subscriber(capture.subscriber())
        .await;
    task.abort();
    assert!(matches!(result, Err(ClientError::Decode)));
    let bytes = capture.0.lock().unwrap_or_else(PoisonError::into_inner);
    let log = std::str::from_utf8(&bytes)?;
    assert!(log.contains("invalid_response"));
    assert!(log.contains("status=200"));
    assert!(!log.contains("outcome=\"success\""));
    Ok(())
}

#[test]
fn test_should_reject_an_upstream_limit_above_its_share() {
    assert!(matches!(
        Upstream::new(
            "single",
            "https://example.test",
            UpstreamSettings {
                max_in_flight: 5,
                ..UpstreamSettings::default()
            }
        ),
        Err(ClientError::Configuration)
    ));
}

#[tokio::test]
async fn test_should_try_again_after_a_clean_disconnect_before_headers() -> TestResult {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let upstream = Upstream::fixture("test", socket.local_addr()?, UpstreamSettings::default())?;
    let task = tokio::spawn(async move {
        for index in 0..2 {
            let (mut stream, _) = socket.accept().await?;
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                anyhow::ensure!(head.len() < 8192, "fixture received oversized headers");
                head.push(stream.read_u8().await?);
            }
            if index == 1 {
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 8\r\n\r\n{\"id\":7}").await?;
            }
        }
        Ok::<_, anyhow::Error>(())
    });
    let client = Client::new([upstream])?;
    let operation =
        Operation::new("test", "read", http::Method::GET, &["resource"])?.retry(Retry::ReadOnly);
    let response = client
        .send_json::<_, JsonItem>(&operation, None::<&()>, CallOptions::default())
        .await;
    task.abort();
    assert_eq!(response?.id, 7);
    Ok(())
}

#[test]
fn test_should_reject_attempt_timeouts_outside_the_contract() {
    for attempt_timeout_ms in [0, 3_001] {
        assert!(matches!(
            Upstream::new(
                "single",
                "https://example.test",
                UpstreamSettings {
                    attempt_timeout_ms,
                    ..UpstreamSettings::default()
                }
            ),
            Err(ClientError::Configuration)
        ));
    }
}

#[tokio::test]
async fn test_should_send_encoded_writes_that_expect_an_empty_response() -> TestResult {
    use axum::extract::State;
    use tokio::sync::mpsc;

    let (sender, mut sent) = mpsc::channel(2);
    let router = Router::new()
        .route(
            "/resource",
            post(
                |State(sender): State<mpsc::Sender<(String, axum::body::Bytes)>>,
                 request: Request| async move {
                    let content_type = request
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    let Ok(body) = axum::body::to_bytes(request.into_body(), 1024).await else {
                        return StatusCode::BAD_REQUEST;
                    };
                    if sender.send((content_type, body)).await.is_err() {
                        return StatusCode::INTERNAL_SERVER_ERROR;
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(sender);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream = Upstream::fixture("test", listener.local_addr()?, UpstreamSettings::default())?;
    let task = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = Client::new([upstream])?;
    let operation = Operation::new("test", "write", http::Method::POST, &["resource"])?;
    client
        .send_json_empty(
            &operation,
            Some(&JsonItem { id: 7 }),
            CallOptions::default(),
        )
        .await?;
    client
        .send_protobuf_empty(
            &operation,
            Some(&Item { id: 7 }),
            Protocol::Protobuf,
            CallOptions::default(),
        )
        .await?;
    task.abort();

    let (json_media, json) = sent.try_recv()?;
    let (pb_media, pb) = sent.try_recv()?;
    assert_eq!(json_media, "application/json");
    assert_eq!(json.as_ref(), br#"{"id":7}"#);
    assert_eq!(pb_media, "application/x-protobuf");
    assert_eq!(pb.as_ref(), &[0x08, 0x07]);
    Ok(())
}
