//! The SDK's batch threads poll exports outside Tokio. Poll network I/O and
//! its spawned connection tasks on a private current-thread runtime with no
//! tracing dispatcher. Ordinary application HTTP clients remain observable.
use std::{env, time::Duration};

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, Response};
use opentelemetry_http::{HttpClient, HttpError};
use tokio::runtime::Runtime;

#[derive(Debug)]
pub(super) struct Client {
    client: reqwest::Client,
    runtime: Runtime,
}

impl Client {
    pub(super) fn new(signal: &str) -> Result<Self> {
        let variable = format!("OTEL_EXPORTER_OTLP_{signal}_TIMEOUT");
        let timeout = env::var(&variable)
            .or_else(|_| env::var("OTEL_EXPORTER_OTLP_TIMEOUT"))
            .ok();
        let millis = timeout
            .map_or(Ok(10_000), |v| v.parse::<u64>())
            .map_err(|_| anyhow!("invalid {variable} or OTEL_EXPORTER_OTLP_TIMEOUT"))?;
        anyhow::ensure!(
            millis > 0,
            "invalid {variable} or OTEL_EXPORTER_OTLP_TIMEOUT"
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(millis))
            .build()
            .map_err(|_| anyhow!("could not build OTLP HTTP client"))?;
        Ok(Self {
            client,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        })
    }
}

#[async_trait]
impl HttpClient for Client {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let result = tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
            self.runtime.block_on(self.client.send_bytes(request))
        });
        if !result.as_ref().is_ok_and(|r| r.status().is_success()) {
            super::TRANSPORT_FAILURE.add(1);
        }
        result
    }
}
