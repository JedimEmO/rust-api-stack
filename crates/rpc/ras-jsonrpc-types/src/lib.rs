//! JSON-RPC 2.0 wire types: requests, responses, errors and error codes.
//!
//! The RAS JSON-RPC macros and runtime crates build on these types, and they
//! work in any other JSON-RPC client or server. Most users reach them through
//! `ras-jsonrpc-core` or the code `ras-jsonrpc-macro` generates.
//!
//! - [`JsonRpcRequest`] tells a missing `params` or `id` apart from an
//!   explicit `null`. A request without an `id` is a notification
//!   ([`JsonRpcRequest::is_notification`]).
//! - [`JsonRpcResponse`] always serializes `id`, as `null` when it is unknown.
//! - [`JsonRpcError`] has a constructor per code in [`error_codes`], including
//!   this project's authentication, CSRF and access codes `-32001` to `-32006`.
//! - [`PublicRpcError`] is the one handler error the generated servers send to
//!   the client as written; [`HandlerErrorOutcome`] decides what every other
//!   handler error becomes.
//! - [`SpecGenerationError`] is re-exported from `ras-spec-components` for the
//!   generated OpenRPC functions.
//!
//! The crate has no Cargo features. See the
//! [README](https://github.com/JedimEmO/rust-api-stack/blob/master/crates/rpc/ras-jsonrpc-types/README.md).

use serde::{Deserialize, Serialize};

mod handler_error;
pub use handler_error::{HandlerErrorOutcome, PublicRpcError, handler_code_allowed};
pub use ras_spec_components::SpecGenerationError;

/// JSON-RPC 2.0 request structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    /// The JSON-RPC version (always "2.0").
    pub jsonrpc: String,

    /// The method name to call.
    pub method: String,

    /// Parameters for the method call.
    ///
    /// `None` when the field is missing. An explicit `"params": null` is
    /// `Some(Value::Null)`, so the two can be told apart.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub params: Option<serde_json::Value>,

    /// Request identifier for matching responses.
    ///
    /// `None` when the field is missing, which makes the request a
    /// notification: the server runs it and sends no response. An explicit
    /// `"id": null` is `Some(Value::Null)`, a request answered with `"id": null`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub id: Option<serde_json::Value>,
}

impl JsonRpcRequest {
    /// Whether this is a notification: a request without an `id` field,
    /// which gets no response.
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

/// Wraps any present value, `null` included, in `Some`; `default` covers a missing field.
fn deserialize_present<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

/// JSON-RPC 2.0 response structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    /// The JSON-RPC version (always "2.0").
    pub jsonrpc: String,

    /// The result of the method call (present on success).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,

    /// Error information (present on failure).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,

    /// Request identifier for matching with requests.
    ///
    /// Always serialized, as `null` when the request's id is unknown or `null`,
    /// because JSON-RPC 2.0 requires the member in every response.
    pub id: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 error structure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    /// Error code indicating the type of error.
    pub code: i32,

    /// Human-readable error message.
    pub message: String,

    /// Additional error information.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// Standard JSON-RPC error codes.
pub mod error_codes {
    /// Invalid JSON was received by the server.
    pub const PARSE_ERROR: i32 = -32700;

    /// The JSON sent is not a valid Request object.
    pub const INVALID_REQUEST: i32 = -32600;

    /// The method does not exist / is not available.
    pub const METHOD_NOT_FOUND: i32 = -32601;

    /// Invalid method parameter(s).
    pub const INVALID_PARAMS: i32 = -32602;

    /// Internal JSON-RPC error.
    pub const INTERNAL_ERROR: i32 = -32603;

    /// Authentication required.
    pub const AUTHENTICATION_REQUIRED: i32 = -32001;

    /// Insufficient permissions.
    pub const INSUFFICIENT_PERMISSIONS: i32 = -32002;

    /// Token expired.
    pub const TOKEN_EXPIRED: i32 = -32003;

    /// CSRF validation failed.
    pub const CSRF_VALIDATION_FAILED: i32 = -32004;

    /// The resource does not exist, or the caller may not know that it does.
    pub const RESOURCE_NOT_FOUND: i32 = -32005;

    /// The server could not check the credential. It says nothing about the credential itself.
    pub const AUTHENTICATION_UNAVAILABLE: i32 = -32006;
}

impl JsonRpcRequest {
    /// Creates a new JSON-RPC request.
    pub fn new(
        method: String,
        params: Option<serde_json::Value>,
        id: Option<serde_json::Value>,
    ) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            method,
            params,
            id,
        }
    }
}

impl JsonRpcResponse {
    /// Creates a successful JSON-RPC response.
    pub fn success(result: serde_json::Value, id: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            result: Some(result),
            error: None,
            id,
        }
    }

    /// Creates an error JSON-RPC response.
    pub fn error(error: JsonRpcError, id: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            result: None,
            error: Some(error),
            id,
        }
    }
}

impl JsonRpcError {
    /// Creates a new JSON-RPC error.
    pub fn new(code: i32, message: String, data: Option<serde_json::Value>) -> Self {
        Self {
            code,
            message,
            data,
        }
    }

    /// Creates a parse error.
    pub fn parse_error() -> Self {
        Self::new(error_codes::PARSE_ERROR, "Parse error".to_string(), None)
    }

    /// Creates an invalid request error.
    pub fn invalid_request() -> Self {
        Self::new(
            error_codes::INVALID_REQUEST,
            "Invalid Request".to_string(),
            None,
        )
    }

    /// Creates a method not found error.
    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            error_codes::METHOD_NOT_FOUND,
            format!("Method not found: {}", method),
            None,
        )
    }

    /// Creates an invalid params error with the message `Invalid params` and no data.
    ///
    /// `_details` is discarded so internal detail cannot reach the client; use
    /// [`JsonRpcError::new`] to send more.
    pub fn invalid_params(_details: String) -> Self {
        Self::new(
            error_codes::INVALID_PARAMS,
            "Invalid params".to_string(),
            None,
        )
    }

    /// Creates an internal error with the message `Internal error` and no data.
    ///
    /// `_details` is discarded so internal detail cannot reach the client; use
    /// [`JsonRpcError::new`] to send more.
    pub fn internal_error(_details: String) -> Self {
        Self::new(
            error_codes::INTERNAL_ERROR,
            "Internal error".to_string(),
            None,
        )
    }

    /// Creates an authentication required error.
    pub fn authentication_required() -> Self {
        Self::new(
            error_codes::AUTHENTICATION_REQUIRED,
            "Authentication required".to_string(),
            None,
        )
    }

    /// Creates an insufficient permissions error.
    ///
    /// Only `required` is included in the error data so clients know what to
    /// request. The caller's actual grant set is deliberately never echoed back
    /// — surfacing it would let any authenticated user enumerate their own (and
    /// internal) permission names by probing privileged methods.
    pub fn insufficient_permissions(required: Vec<String>) -> Self {
        Self::new(
            error_codes::INSUFFICIENT_PERMISSIONS,
            "Insufficient permissions".to_string(),
            Some(serde_json::json!({
                "required": required,
            })),
        )
    }

    /// Creates a token expired error.
    pub fn token_expired() -> Self {
        Self::new(
            error_codes::TOKEN_EXPIRED,
            "Token expired".to_string(),
            None,
        )
    }

    /// Creates a CSRF validation error.
    pub fn csrf_validation_failed() -> Self {
        Self::new(
            error_codes::CSRF_VALIDATION_FAILED,
            "CSRF validation failed".to_string(),
            None,
        )
    }

    /// Creates an error for a credential that the server could not check.
    pub fn authentication_unavailable() -> Self {
        Self::new(
            error_codes::AUTHENTICATION_UNAVAILABLE,
            "Authentication unavailable".to_string(),
            None,
        )
    }

    /// Creates a resource not found error.
    ///
    /// The same error answers for a missing resource and for one that is
    /// hidden from the caller, so it does not say which of the two it is.
    pub fn resource_not_found() -> Self {
        Self::new(
            error_codes::RESOURCE_NOT_FOUND,
            "Resource not found".to_string(),
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_null_ids_are_distinct() {
        let notification: JsonRpcRequest =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"m"}"#).unwrap();
        assert!(notification.is_notification());

        let null_id: JsonRpcRequest =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"m","id":null}"#).unwrap();
        assert!(!null_id.is_notification());
        assert_eq!(null_id.id, Some(serde_json::Value::Null));
    }

    #[test]
    fn responses_always_carry_an_id() {
        let response = JsonRpcResponse::error(JsonRpcError::parse_error(), None);
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json.get("id"), Some(&serde_json::Value::Null));
    }

    #[test]
    fn missing_and_null_params_are_distinct() {
        let missing: JsonRpcRequest =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"m","id":1}"#).unwrap();
        assert_eq!(missing.params, None);

        let null: JsonRpcRequest =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"m","params":null,"id":1}"#).unwrap();
        assert_eq!(null.params, Some(serde_json::Value::Null));
        assert_eq!(
            serde_json::to_value(&null).unwrap()["params"],
            serde_json::Value::Null
        );
        assert!(
            serde_json::to_value(&missing)
                .unwrap()
                .get("params")
                .is_none()
        );
    }

    #[test]
    fn jsonrpc_request_constructor_sets_version() {
        let r = JsonRpcRequest::new(
            "m".into(),
            Some(serde_json::json!(1)),
            Some(serde_json::json!("rid")),
        );
        assert_eq!(r.jsonrpc, "2.0");
        assert_eq!(r.method, "m");
    }

    #[test]
    fn jsonrpc_response_success_and_error() {
        let s = JsonRpcResponse::success(serde_json::json!("ok"), Some(serde_json::json!(1)));
        assert_eq!(s.jsonrpc, "2.0");
        assert!(s.error.is_none());
        assert_eq!(s.result, Some(serde_json::json!("ok")));

        let e = JsonRpcResponse::error(JsonRpcError::parse_error(), Some(serde_json::json!(1)));
        assert!(e.result.is_none());
        assert_eq!(e.error.unwrap().code, error_codes::PARSE_ERROR);
    }

    #[test]
    fn json_rpc_error_constructors_use_canonical_codes() {
        assert_eq!(JsonRpcError::parse_error().code, error_codes::PARSE_ERROR);
        assert_eq!(
            JsonRpcError::invalid_request().code,
            error_codes::INVALID_REQUEST
        );
        let nf = JsonRpcError::method_not_found("m");
        assert_eq!(nf.code, error_codes::METHOD_NOT_FOUND);
        assert!(nf.message.contains("m"));
        assert_eq!(
            JsonRpcError::invalid_params("bad".into()).code,
            error_codes::INVALID_PARAMS
        );
        assert_eq!(
            JsonRpcError::internal_error("e".into()).code,
            error_codes::INTERNAL_ERROR
        );
        assert_eq!(
            JsonRpcError::authentication_required().code,
            error_codes::AUTHENTICATION_REQUIRED
        );
        assert_eq!(
            JsonRpcError::token_expired().code,
            error_codes::TOKEN_EXPIRED
        );
        assert_eq!(
            JsonRpcError::csrf_validation_failed().code,
            error_codes::CSRF_VALIDATION_FAILED
        );
    }

    #[test]
    fn insufficient_permissions_carries_required_but_not_caller_grants() {
        let err = JsonRpcError::insufficient_permissions(vec!["admin".into()]);
        assert_eq!(err.code, error_codes::INSUFFICIENT_PERMISSIONS);
        let data = err.data.unwrap();
        assert_eq!(data["required"], serde_json::json!(["admin"]));
        // The caller's grant set must never be surfaced.
        assert!(data.get("has").is_none());
    }

    #[test]
    fn request_with_no_id_skips_field_in_serialization() {
        let req = JsonRpcRequest::new("notify".into(), None, None);
        let s = serde_json::to_string(&req).unwrap();
        assert!(!s.contains("\"id\""));
        assert!(!s.contains("\"params\""));
    }

    #[test]
    fn request_serializes_canonical_jsonrpc_wire_shape() {
        let request = JsonRpcRequest::new(
            "subtract".to_string(),
            Some(serde_json::json!([42, 23])),
            Some(serde_json::json!(1)),
        );

        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "subtract",
                "params": [42, 23],
                "id": 1
            })
        );
    }

    #[test]
    fn success_response_omits_error_field() {
        let response = JsonRpcResponse::success(
            serde_json::json!({ "value": 19 }),
            Some(serde_json::json!("req-1")),
        );

        assert_eq!(
            serde_json::to_value(response).unwrap(),
            serde_json::json!({
                "jsonrpc": "2.0",
                "result": { "value": 19 },
                "id": "req-1"
            })
        );
    }

    #[test]
    fn error_response_omits_result_field_and_keeps_error_data() {
        let response = JsonRpcResponse::error(
            JsonRpcError::new(
                error_codes::INVALID_PARAMS,
                "Invalid params".to_string(),
                Some(serde_json::json!({ "field": "name" })),
            ),
            Some(serde_json::json!("req-2")),
        );

        assert_eq!(
            serde_json::to_value(response).unwrap(),
            serde_json::json!({
                "jsonrpc": "2.0",
                "error": {
                    "code": -32602,
                    "message": "Invalid params",
                    "data": { "field": "name" }
                },
                "id": "req-2"
            })
        );
    }
}
