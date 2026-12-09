//! Typed transport error.
//!
//! Generated clients expose distinct connection, HTTP status, serialization,
//! body, and JSON-RPC errors so callers can handle each failure separately.

use thiserror::Error;

/// Errors produced by an [`crate::HttpTransport`] or by the helpers that build
/// requests / decode responses.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TransportError {
    /// The request never produced an HTTP response (DNS, TCP, TLS, connect, etc).
    #[error("connection error: {0}")]
    Connection(String),

    /// The request exceeded its configured timeout before a response arrived.
    #[error("timeout: {0}")]
    Timeout(String),

    /// The server returned a non-success HTTP status.
    ///
    /// Produced by [`crate::TransportResponse::error_for_status`]; transports
    /// themselves never inspect status (they are dumb pipes).
    #[error("http status {status}: {body}")]
    Status {
        /// The HTTP status code.
        status: http::StatusCode,
        /// The (best-effort, lossy-UTF8) response body captured for diagnostics.
        body: String,
    },

    /// Serializing a request body / query value failed.
    #[error("serialize error: {0}")]
    Serialize(#[source] serde_json::Error),

    /// Deserializing a response body failed.
    #[error("deserialize error: {0}")]
    Deserialize(#[source] serde_json::Error),

    /// Reading or writing a streaming body failed mid-flight.
    #[error("body error: {0}")]
    Body(String),

    /// A header value could not be encoded (e.g. a bearer token containing a
    /// control character). Surfaced instead of silently dropping the header,
    /// so an auth-bearing request is never sent unauthenticated.
    ///
    /// The offending value is deliberately not included to avoid leaking
    /// secrets (tokens) into error messages/logs.
    #[error("invalid header value: {0}")]
    InvalidHeader(String),

    /// A path parameter cannot be sent as a single URL path segment: it is
    /// `.`, `..` or empty. The request is not sent, because the URL would
    /// name a different endpoint. Produced by [`crate::encode_path_segment`].
    #[error("invalid path segment: {0}")]
    InvalidPathSegment(String),

    /// A response body was longer than the limit for collecting it into
    /// memory. See [`crate::TransportResponse::with_body_limit`].
    #[error("response body exceeds the {limit}-byte limit")]
    BodyTooLarge {
        /// The limit in bytes.
        limit: usize,
    },

    /// A JSON-RPC 2.0 error object was returned in the response envelope.
    #[error("json-rpc error {code}: {message}")]
    JsonRpc {
        /// The JSON-RPC error code.
        code: i64,
        /// The JSON-RPC error message.
        message: String,
        /// The error object's `data`, when the server sent one.
        data: Option<serde_json::Value>,
    },
}

impl TransportError {
    /// Construct a [`TransportError::Status`] from a status code and a body.
    pub fn http_status(status: http::StatusCode, body: impl Into<String>) -> Self {
        TransportError::Status {
            status,
            body: body.into(),
        }
    }
}

#[cfg(feature = "reqwest-no-provider")]
impl From<reqwest::Error> for TransportError {
    fn from(err: reqwest::Error) -> Self {
        // Timeouts get their own variant (the per-request timeout this crate
        // plumbs through surfaces here); decode/body-read failures map to
        // `Body`; everything else is treated as a connection-level problem.
        if err.is_timeout() {
            TransportError::Timeout(err.to_string())
        } else if err.is_decode() {
            TransportError::Body(err.to_string())
        } else {
            TransportError::Connection(err.to_string())
        }
    }
}
