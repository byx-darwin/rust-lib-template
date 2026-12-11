//! Example JSON and Protobuf endpoints for a single application operation.

use std::future::{Ready, ready};

use axum::extract::{FromRequest, Request as RawRequest};
use laravel::http::{Json, Method, Request, Response, StatusCode, header};
use prost::Message;
use serde::Serialize;
use server_support::protobuf;

/// The sample route that accepts a single Protobuf payload.
pub(crate) const PATH: &str = "/pb/payload-length";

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
    let content_type = request.headers().get(header::CONTENT_TYPE);
    if !protobuf::accepts_content_type(content_type.and_then(|value| value.to_str().ok())) {
        return Ok(error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            3,
            "expected application/x-protobuf",
        ));
    }

    let request = Request::from_request(request, &()).await?;
    let body = request.content().map_or(&[][..], AsRef::as_ref);
    Ok(match protobuf::decode_body(body) {
        Ok(payload) => protobuf_response(payload_length(&payload).encode_to_vec(), StatusCode::OK),
        Err(_) => error_response(StatusCode::BAD_REQUEST, 3, "invalid protobuf body"),
    })
}

pub(crate) fn body_limit_error(
    mut response: Response,
    _: &laravel::Error,
    request: &Request,
) -> Response {
    if request.method() == Method::POST
        && request.path() == PATH
        && response.status() == StatusCode::PAYLOAD_TOO_LARGE
    {
        *response.body_mut() = axum::body::Body::from(protobuf::encode_status(
            8,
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
