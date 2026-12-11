//! Exercise admission decisions on a real listener with an application test adapter.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    num::NonZeroU64,
    time::Duration,
};

use anyhow::{Context, Error, Result, ensure};
use axum::extract::Request;
use laravel::{
    config::Env,
    http::{IntoResponse, Json},
};
use prost::Message;
use server_support::{
    protobuf::Status,
    rate_limit::{Bucket, Quota, Quotas},
};
use tokio::net::TcpListener;
use volo::net::DefaultIncoming;
use volo_http::server::Server;

use crate::{
    http::handlers::protobuf::{self, Payload},
    rate_limit::{RateLimiter, tests::MemoryStore},
    volo_adapter::LaravelService,
};

#[derive(Debug)]
struct HttpReply {
    status: u16,
    retry_after: Option<String>,
    body: Vec<u8>,
}

async fn post(
    address: SocketAddr,
    path: &'static str,
    media_type: &'static str,
    body: &'static [u8],
) -> Result<HttpReply> {
    tokio::task::spawn_blocking(move || {
        let timeout = Duration::from_secs(5);
        let mut connection = TcpStream::connect_timeout(&address, timeout)?;
        connection.set_read_timeout(Some(timeout))?;
        connection.set_write_timeout(Some(timeout))?;
        write!(
            connection,
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: \
             {media_type}\r\nContent-Length: {}\r\n\r\n",
            body.len(),
        )?;
        connection.write_all(body)?;

        let mut received = Vec::new();
        connection.read_to_end(&mut received)?;
        let end = received
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .context("HTTP response did not include headers")?;
        let (headers, framed_body) = received.split_at(end);
        let (_, body) = framed_body.split_at(4);
        let mut headers = std::str::from_utf8(headers)?.lines();
        let status = headers
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .context("HTTP response did not include a status code")?
            .parse()?;
        let retry_after = headers
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case("Retry-After"))
            .map(|(_, value)| value.trim().to_owned());
        Ok(HttpReply {
            status,
            retry_after,
            body: body.to_vec(),
        })
    })
    .await?
}

#[tokio::test]
async fn test_should_share_counters_between_real_json_and_protobuf_requests() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let minute = NonZeroU64::new(60).context("one minute is nonzero")?;
    let two_minutes = NonZeroU64::new(120).context("two minutes are nonzero")?;
    let personal = Bucket::new("person:verified-test-account", Quota::new(2, two_minutes));
    let shared = Quotas::new(
        Bucket::new("endpoint:shared", Quota::new(1, minute)),
        Some(personal),
    )?;
    let other = Quotas::new(
        Bucket::new("endpoint:other", Quota::new(10, minute)),
        Some(personal),
    )?;
    let limiter = RateLimiter::require(Some(MemoryStore::new()))?;

    let app = crate::app::configure(Env::from_iter([
        ("APP_BASE_PATH", directory.path().to_string_lossy().as_ref()),
        ("APP_ENV", "testing"),
        ("APP_URL", "http://localhost"),
        ("CACHE_STORE", "memory"),
    ]))?
    .with_routing(move |routing, _| {
        routing.routes(move |routes| {
            let json_limiter = limiter.clone();
            routes.post("/api/quota-test/json", move |body: Json<Payload>| {
                let limiter = json_limiter.clone();
                async move {
                    match limiter.check(shared).await {
                        Ok(()) => protobuf::json(body).await.into_response(),
                        Err(rejected) => rejected.into_response(),
                    }
                }
            });
            let binary_limiter = limiter.clone();
            routes.post("/pb/quota-test", move |request: Request| {
                let limiter = binary_limiter.clone();
                async move {
                    match limiter.check(shared).await {
                        Ok(()) => protobuf::binary(request).await,
                        Err(rejected) => Ok(rejected.into_protobuf_response()),
                    }
                }
            });
            routes.post("/api/quota-test/other", move || {
                let limiter = limiter.clone();
                async move {
                    match limiter.check(other).await {
                        Ok(()) => Json(serde_json::json!({"ok": true})).into_response(),
                        Err(rejected) => rejected.into_response(),
                    }
                }
            });
        });
    })
    .try_create()?;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(
        Server::new(LaravelService(crate::app::router(app))).run(DefaultIncoming::from(listener)),
    );
    let result = async {
        let json = b"{\"data\":[120]}";
        let pb = b"\x0a\x01x";
        let first = post(address, "/api/quota-test/json", "application/json", json).await?;
        assert_eq!(first.status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&first.body)?,
            serde_json::json!({"length": 1})
        );

        let blocked = post(address, "/pb/quota-test", "application/x-protobuf", pb).await?;
        assert_pb_rate_limit(&blocked, "60")?;

        let next = post(address, "/api/quota-test/other", "application/json", b"{}").await?;
        assert_eq!(next.status, 200);
        let personal = post(address, "/api/quota-test/other", "application/json", b"{}").await?;
        assert_eq!(
            (personal.status, personal.retry_after.as_deref()),
            (429, Some("120"))
        );

        let blocked_json = post(address, "/api/quota-test/json", "application/json", json).await?;
        let blocked_pb = post(address, "/pb/quota-test", "application/x-protobuf", pb).await?;
        assert_eq!(
            (blocked_json.status, blocked_json.retry_after.as_deref()),
            (429, Some("120"))
        );
        let problem: serde_json::Value = serde_json::from_slice(&blocked_json.body)?;
        assert_eq!(
            problem.get("code").and_then(serde_json::Value::as_str),
            Some("RATE_LIMITED")
        );
        assert_pb_rate_limit(&blocked_pb, "120")?;
        Ok(())
    }
    .await;

    server.abort();
    match server.await {
        Err(error) => ensure!(error.is_cancelled(), error),
        Ok(outcome) => outcome.map_err(Error::from_boxed)?,
    }
    result
}

fn assert_pb_rate_limit(reply: &HttpReply, delay: &str) -> Result<()> {
    assert_eq!(
        (reply.status, reply.retry_after.as_deref()),
        (429, Some(delay))
    );
    let status = Status::decode(reply.body.as_slice())?;
    assert_eq!(status.code, 8);
    let info = status
        .details
        .iter()
        .find(|detail| detail.type_url == "type.googleapis.com/google.rpc.ErrorInfo")
        .context("rate-limited response must include ErrorInfo")?;
    // Use the stable Google field tags rather than the production encoder's structs.
    assert_eq!(
        info.value.as_slice(),
        b"\x0a\x0cRATE_LIMITED\x12\x11rust-lib-template"
    );
    Ok(())
}
