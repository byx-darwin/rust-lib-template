//! Example JSON and Protobuf endpoints for a single application operation.

use std::future::{Ready, ready};

use axum::extract::{FromRequest, Request as RawRequest};
use laravel::http::{Json, Request, Response, StatusCode, header};
use prost::Message;
use serde::Serialize;
use server_support::protobuf;

const INVALID_ARGUMENT: i32 = 3;
const RESOURCE_EXHAUSTED: i32 = 8;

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
    dispatch_binary(request, |payload| payload_length(&payload)).await
}

/// Decode bounded input before calling the application's operation.
///
/// # Errors
///
/// Returns Laravel's error when reading or bounding the request body fails.
pub(crate) async fn dispatch_binary<T: Message + Default, U: Message>(
    request: RawRequest,
    operation: impl FnOnce(T) -> U,
) -> laravel::Result<Response> {
    let content_type = request.headers().get(header::CONTENT_TYPE);
    if !protobuf::accepts_content_type(content_type.and_then(|value| value.to_str().ok())) {
        return Ok(error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            INVALID_ARGUMENT,
            "expected application/x-protobuf",
        ));
    }

    let request = Request::from_request(request, &()).await?;
    let body = request.content().map_or(&[][..], AsRef::as_ref);
    Ok(match protobuf::decode_body(body) {
        Ok(payload) => protobuf_response(operation(payload).encode_to_vec(), StatusCode::OK),
        Err(_) => error_response(
            StatusCode::BAD_REQUEST,
            INVALID_ARGUMENT,
            "invalid protobuf body",
        ),
    })
}

pub(crate) fn body_limit_error(mut response: Response) -> Response {
    if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
        *response.body_mut() = axum::body::Body::from(protobuf::encode_status(
            RESOURCE_EXHAUSTED,
            "protobuf body exceeds the route limit",
            Vec::new(),
        ));
        response.headers_mut().remove(header::CONTENT_LENGTH);
        response = response.with_header(header::CONTENT_TYPE, protobuf::CONTENT_TYPE);
    }
    response
}

fn error_response(status: StatusCode, code: i32, message: &str) -> Response {
    protobuf_response(protobuf::encode_status(code, message, Vec::new()), status)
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
                                    payload_length(&payload)
                                })
                                .await
                            }
                        })
                        .middleware(LimitBody::bytes(4));
                });
            })
            .try_create()?;
        let router = app.into_router();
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
            let body = to_bytes(response.into_body(), 256).await?;
            let status = protobuf::Status::decode(body)?;
            let code = if expected == StatusCode::PAYLOAD_TOO_LARGE {
                RESOURCE_EXHAUSTED
            } else {
                INVALID_ARGUMENT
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
