//! Entry point for the {{ project-name }} server.

mod telemetry;

use std::net::SocketAddr;

use anyhow::{Context, Result};
use axum::{Router, routing::get};
use tokio::net::TcpListener;

const DEFAULT_ADDR: &str = "127.0.0.1:8080";

#[tokio::main]
async fn main() -> Result<()> {
    use {{ project-name | replace: "-", "_" }}_core::VERSION;

    telemetry::init()?;
    let addr = std::env::var("SERVER_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_owned());
    let addr = addr.parse::<SocketAddr>().context("invalid SERVER_ADDR")?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed to listen on {addr}"))?;
    let address = listener
        .local_addr()
        .context("failed to read listener address")?;
    tracing::info!(version = VERSION, %address, "server started");

    axum::serve(listener, router())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server failed")
}

fn router() -> Router {
    Router::new().route("/health", get(|| async { "ok" }))
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::warn!(%error, "failed to listen for Ctrl+C");
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_returns_ok() -> anyhow::Result<()> {
        let request = Request::builder().uri("/health").body(Body::empty())?;
        let response = super::router().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 16).await?;
        assert_eq!(body.as_ref(), b"ok");
        Ok(())
    }
}
