//! Example JSON and Protobuf endpoints for a single application operation.

use std::future::{Ready, ready};

use axum::extract::{FromRequest, Request as RawRequest};
use laravel::http::{IntoResponse, Json, Request, Response, StatusCode, header};
use prost::Message;
use serde::Serialize;
use server_support::protobuf;

use crate::http::errors::ApiError;

#[laravel::input]
#[derive(Message)]
pub(crate) struct Payload {
    #[prost(bytes = "vec", tag = "1")]
    data: Vec<u8>,
}

#[derive(Message, Serialize)]
pub(crate) struct PayloadLength {
    #[prost(uint64, tag = "1")]
    length: u64,
}

fn payload_length(payload: &Payload) -> PayloadLength {
    PayloadLength {
        length: payload.data.len() as u64,
    }
}

pub(crate) fn json(Json(payload): Json<Payload>) -> Ready<Json<PayloadLength>> {
    ready(Json(payload_length(&payload)))
}

pub(crate) async fn binary(request: RawRequest) -> laravel::Result<Response> {
    dispatch_binary(request, |payload| Ok(payload_length(&payload))).await
}

/// Decode bounded input before calling the application's operation.
///
/// # Errors
///
/// Returns Laravel's error when reading or bounding the request body fails.
pub(crate) async fn dispatch_binary<T: Message + Default, U: Message>(
    request: RawRequest,
    operation: impl FnOnce(T) -> Result<U, ApiError>,
) -> laravel::Result<Response> {
    let content_type = request.headers().get(header::CONTENT_TYPE);
    if !protobuf::accepts_content_type(content_type.and_then(|value| value.to_str().ok())) {
        return Ok(ApiError::from_status(StatusCode::UNSUPPORTED_MEDIA_TYPE).into_response());
    }

    let request = Request::from_request(request, &()).await?;
    let body = request.content().map_or(&[][..], AsRef::as_ref);
    let result = protobuf::decode_body(body)
        .map_err(|_| ApiError::from_status(StatusCode::BAD_REQUEST))
        .and_then(operation);
    Ok(match result {
        Ok(value) => protobuf_response(value.encode_to_vec(), StatusCode::OK),
        Err(error) => error.into_response(),
    })
}

fn protobuf_response(body: Vec<u8>, status: StatusCode) -> Response {
    Response::new(body)
        .with_header(header::CONTENT_TYPE, protobuf::CONTENT_TYPE)
        .with_status(status)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use anyhow::Result;
    use axum::body::{Body, to_bytes};
    use laravel::http::{Method, middleware::LimitBody};
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn test_should_use_protobuf_errors_on_another_route() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let env = laravel::config::Env::from_iter([
            ("APP_BASE_PATH", directory.path().to_string_lossy().as_ref()),
            ("APP_URL", "http://localhost"),
        ]);
        let calls = Arc::new(AtomicUsize::new(0));
        let route_calls = Arc::clone(&calls);
        let app = crate::app::configure(env)?
            .with_routing(move |routing, _| {
                routing.routes(move |routes| {
                    routes
                        .post("/pb/custom", move |request: RawRequest| {
                            let calls = Arc::clone(&route_calls);
                            async move {
                                dispatch_binary(request, move |payload: Payload| {
                                    calls.fetch_add(1, Ordering::Relaxed);
                                    Ok(payload_length(&payload))
                                })
                                .await
                            }
                        })
                        .middleware(LimitBody::bytes(4));
                });
            })
            .try_create()?;
        let router = crate::app::router(app);
        let request = |content_type: &str, body: &'static [u8]| {
            RawRequest::builder()
                .method(Method::POST)
                .uri("/pb/custom")
                .header(header::HOST, "localhost")
                .header(header::CONTENT_TYPE, content_type)
                .header(header::CONTENT_LENGTH, body.len())
                .body(Body::from(body))
        };
        let errors: [(&str, &[u8], StatusCode); 3] = [
            ("application/json", b"{", StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (
                protobuf::CONTENT_TYPE,
                b"\x0a\x02x",
                StatusCode::BAD_REQUEST,
            ),
            (
                protobuf::CONTENT_TYPE,
                b"overs",
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
        ];
        for (content_type, body, expected) in errors {
            let response = router.clone().oneshot(request(content_type, body)?).await?;
            assert_eq!(response.status(), expected);
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok()),
                Some(protobuf::CONTENT_TYPE)
            );
            let body = to_bytes(response.into_body(), 1024).await?;
            let status = protobuf::Status::decode(body)?;
            let code = if expected == StatusCode::PAYLOAD_TOO_LARGE {
                8
            } else {
                3
            };
            assert_eq!(status.code, code);
            assert_eq!(calls.load(Ordering::Relaxed), 0);
        }
        let response = router
            .oneshot(request(protobuf::CONTENT_TYPE, b"\x0a\x01x")?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        Ok(())
    }
}
