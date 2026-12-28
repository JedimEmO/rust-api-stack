//! What the errors of a service become on the wire.

use ras_auth_core::AccessError;
use ras_jsonrpc_types::{HandlerErrorOutcome, JsonRpcError, error_codes};
use std::error::Error;

/// The JSON-RPC error for a denied access check.
///
/// `-32005` for a resource that is missing or hidden from the caller, `-32002` for a forbidden
/// action, and `-32603` without detail for a check that could not be made and for any outcome
/// this crate does not know.
pub fn access_error_to_rpc(error: &AccessError) -> JsonRpcError {
    match error {
        AccessError::NotFound => JsonRpcError::resource_not_found(),
        AccessError::Forbidden => JsonRpcError::new(
            error_codes::INSUFFICIENT_PERMISSIONS,
            "Insufficient permissions".to_string(),
            None,
        ),
        _ => JsonRpcError::internal_error(String::new()),
    }
}

/// The JSON-RPC error for what a handler of the method `method` returned.
///
/// An [`AccessError`], as from a handler that calls an `authorize_<resource>` method with `?`,
/// answers like the check before the handler does. Every other error follows
/// [`HandlerErrorOutcome`]; a reserved code is logged.
pub fn handler_error_to_rpc(
    method: &str,
    error: &(dyn Error + Send + Sync + 'static),
) -> JsonRpcError {
    if let Some(denied) = error.downcast_ref::<AccessError>() {
        return access_error_to_rpc(denied);
    }
    let outcome = HandlerErrorOutcome::from_handler_error(error);
    if let HandlerErrorOutcome::ReservedCode(code) = outcome {
        tracing::warn!(
            method,
            code,
            "handler returned a PublicRpcError with a reserved code; sending -32603"
        );
    }
    outcome.into_error()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ras_jsonrpc_types::PublicRpcError;

    #[test]
    fn access_errors_map_to_codes_and_hide_the_cause() {
        let code = |error: AccessError| access_error_to_rpc(&error).code;
        assert_eq!(code(AccessError::NotFound), error_codes::RESOURCE_NOT_FOUND);
        assert_eq!(
            code(AccessError::Forbidden),
            error_codes::INSUFFICIENT_PERMISSIONS
        );

        let failed = access_error_to_rpc(&AccessError::internal("password=hunter2"));
        assert_eq!(failed, JsonRpcError::internal_error(String::new()));
        assert!(!format!("{failed:?}").contains("hunter2"));
    }

    #[test]
    fn a_handler_denies_like_the_check_before_it() {
        let sent = |error: Box<dyn Error + Send + Sync>| handler_error_to_rpc("m", error.as_ref());
        assert_eq!(
            sent(AccessError::NotFound.into()),
            JsonRpcError::resource_not_found()
        );
        assert_eq!(
            sent(PublicRpcError::new(1001, "Taken").into()),
            JsonRpcError::new(1001, "Taken".to_string(), None)
        );
        // A handler still cannot forge the code by hand.
        assert_eq!(
            sent(PublicRpcError::new(error_codes::RESOURCE_NOT_FOUND, "x").into()).code,
            error_codes::INTERNAL_ERROR
        );
    }
}
