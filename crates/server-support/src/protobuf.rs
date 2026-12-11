//! Encode and decode single Protobuf messages transported over HTTP.

use prost::Message;
pub use prost_types::Any;

/// The media type used for single-message Protobuf HTTP bodies.
pub const CONTENT_TYPE: &str = "application/x-protobuf";

/// The wire representation of `google.rpc.Status`.
#[derive(Clone, PartialEq, Message)]
pub struct Status {
    /// The canonical numeric RPC status code selected by the caller.
    #[prost(int32, tag = "1")]
    pub code: i32,
    /// A public error message safe to return to the caller.
    #[prost(string, tag = "2")]
    pub message: String,
    /// Typed details defined by the application.
    #[prost(message, repeated, tag = "3")]
    pub details: Vec<Any>,
}

/// Check for the Protobuf media type before consuming the request body.
#[must_use]
pub fn accepts_content_type(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .is_some_and(|value| value.essence_str() == CONTENT_TYPE)
}

/// Decode a bounded body after the application has accepted its media type.
///
/// # Errors
///
/// Returns a decoding error when the body is invalid for the expected message.
pub fn decode_body<T: Message + Default>(bounded_body: &[u8]) -> Result<T, prost::DecodeError> {
    T::decode(bounded_body)
}

/// Encode an application-mapped error using the `google.rpc.Status` wire format.
#[must_use]
pub fn encode_status(code: i32, message: impl Into<String>, details: Vec<Any>) -> Vec<u8> {
    Status {
        code,
        message: message.into(),
        details,
    }
    .encode_to_vec()
}

#[derive(Clone, PartialEq, Message)]
struct ErrorInfo {
    #[prost(string, tag = "1")]
    reason: String,
    #[prost(string, tag = "2")]
    domain: String,
}

#[derive(Clone, PartialEq, Message)]
struct RequestInfo {
    #[prost(string, tag = "1")]
    request_id: String,
}

#[derive(Clone, PartialEq, Message)]
struct BadRequest {
    #[prost(message, repeated, tag = "1")]
    field_violations: Vec<FieldViolation>,
}

#[derive(Clone, PartialEq, Message)]
struct FieldViolation {
    #[prost(string, tag = "1")]
    field: String,
    #[prost(string, tag = "3")]
    reason: String,
}

/// Encode the public API error contract with standard Google RPC details.
#[must_use]
pub fn encode_public_error<'a>(
    code: i32,
    title: &str,
    reason: &str,
    request_id: &str,
    violations: impl Iterator<Item = (&'a str, &'a str)>,
) -> Vec<u8> {
    let mut details = vec![
        detail(
            "ErrorInfo",
            &ErrorInfo {
                reason: reason.to_owned(),
                domain: "rust-lib-template".into(),
            },
        ),
        detail(
            "RequestInfo",
            &RequestInfo {
                request_id: request_id.to_owned(),
            },
        ),
    ];
    let field_violations: Vec<_> = violations
        .map(|(field, reason)| FieldViolation {
            field: field.to_owned(),
            reason: reason.to_owned(),
        })
        .collect();
    if !field_violations.is_empty() {
        details.push(detail("BadRequest", &BadRequest { field_violations }));
    }

    encode_status(code, title, details)
}

fn detail(name: &str, message: &impl Message) -> Any {
    Any {
        type_url: format!("type.googleapis.com/google.rpc.{name}"),
        value: message.encode_to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_use_google_rpc_field_tags_for_public_error_details()
    -> Result<(), prost::DecodeError> {
        let status = Status::decode(
            encode_public_error(
                3,
                "Validation failed",
                "VALIDATION_FAILED",
                "sample-id",
                [("count", "INVALID")].into_iter(),
            )
            .as_slice(),
        )?;
        assert_eq!(status.code, 3);
        assert_eq!(status.details.len(), 3);
        for (name, value) in [
            (
                "ErrorInfo",
                b"\x0a\x11VALIDATION_FAILED\x12\x11rust-lib-template".as_slice(),
            ),
            ("RequestInfo", b"\x0a\x09sample-id".as_slice()),
            (
                "BadRequest",
                b"\x0a\x10\x0a\x05count\x1a\x07INVALID".as_slice(),
            ),
        ] {
            let url = format!("type.googleapis.com/google.rpc.{name}");
            assert_eq!(
                status
                    .details
                    .iter()
                    .find(|detail| detail.type_url == url)
                    .map(|detail| detail.value.as_slice()),
                Some(value),
            );
        }
        Ok(())
    }
}
