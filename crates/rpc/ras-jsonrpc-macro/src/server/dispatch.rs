//! Method authorization, parameter decoding, invocation, and version adaptation.

use crate::ast::*;
use quote::quote;
use ras_access_codegen::{Checks, Enforcement};
use syn::{Ident, Type};

pub(super) fn jsonrpc_method_wire_name(method: &MethodDefinition) -> String {
    method
        .wire_name
        .clone()
        .unwrap_or_else(|| method.name.to_string())
}

fn jsonrpc_permission_groups_code(auth: &AuthRequirement) -> proc_macro2::TokenStream {
    let permission_groups = match auth {
        AuthRequirement::Unauthorized | AuthRequirement::OptionalAuth => Vec::new(),
        AuthRequirement::WithPermissions(groups) => groups.clone(),
    };

    if permission_groups.is_empty() {
        quote! { Vec::<Vec<String>>::new() }
    } else {
        let groups = permission_groups.iter().map(|group| {
            let perms = group.iter();
            quote! { vec![#(#perms.to_string()),*] }
        });
        quote! { vec![#(#groups),*] as Vec<Vec<String>> }
    }
}

fn jsonrpc_auth_check_code(
    auth: &AuthRequirement,
) -> (proc_macro2::TokenStream, proc_macro2::TokenStream) {
    match auth {
        AuthRequirement::Unauthorized => (quote! {}, quote! { None }),
        AuthRequirement::OptionalAuth => (
            quote! {
                // OPTIONAL_AUTH: surface the (optional) caller. The request-level
                // auth step already resolved `authenticated_user` best-effort; a
                // present-but-bad credential was downgraded to None for this method.
                // Cloned because `authenticated_user` is still needed for tracking below.
                let caller = ras_jsonrpc_core::Caller::from(authenticated_user.clone());
            },
            quote! { authenticated_user.as_ref() },
        ),
        AuthRequirement::WithPermissions(_) => {
            let permission_groups_code = jsonrpc_permission_groups_code(auth);
            (
                quote! {
                    let user = match &authenticated_user {
                        Some(u) => u,
                        None => return ras_jsonrpc_types::JsonRpcResponse::error(
                            ras_jsonrpc_types::JsonRpcError::authentication_required(),
                            request.id.clone()
                        ),
                    };

                    // OR-of-AND permission check (shared ras-auth-core implementation)
                    let required_permission_groups: Vec<Vec<String>> = #permission_groups_code;
                    let provider = self.auth_provider.as_ref().expect("auth provider required for WITH_PERMISSIONS methods");
                    if let Err(error) = ras_jsonrpc_core::check_permission_groups(provider.as_ref(), user, &required_permission_groups) {
                        // Only `required` is surfaced to the client; the caller's
                        // full grant set (`has`) stays server-side.
                        let required = match error {
                            ras_jsonrpc_core::AuthError::InsufficientPermissions { required, .. } => required,
                            _ => Vec::new(),
                        };
                        return ras_jsonrpc_types::JsonRpcResponse::error(
                            ras_jsonrpc_types::JsonRpcError::insufficient_permissions(required),
                            request.id.clone()
                        );
                    }
                },
                quote! { Some(user) },
            )
        }
    }
}

fn jsonrpc_parse_params_code(
    params_ident: &Ident,
    request_type: &Type,
) -> proc_macro2::TokenStream {
    quote! {
        let #params_ident: #request_type = match request.params {
            Some(params) => match serde_json::from_value(params) {
                Ok(p) => p,
                Err(e) => return ras_jsonrpc_types::JsonRpcResponse::error(
                    ras_jsonrpc_types::JsonRpcError::invalid_params(e.to_string()),
                    request.id.clone()
                ),
            },
            // `params` left out. `()` and `Option` requests decode from `null`;
            // a struct whose fields are all optional decodes from `{}`, which is
            // the call its by-name OpenRPC descriptors permit.
            None => match serde_json::from_value(serde_json::Value::Null)
                .or_else(|_| serde_json::from_value(serde_json::Value::Object(Default::default())))
            {
                Ok(p) => p,
                Err(e) => return ras_jsonrpc_types::JsonRpcResponse::error(
                    ras_jsonrpc_types::JsonRpcError::invalid_params(e.to_string()),
                    request.id.clone()
                ),
            }
        };
    }
}

pub(super) fn generate_jsonrpc_method_dispatches(
    service_def: &ServiceDefinition,
    method: &MethodDefinition,
) -> Vec<proc_macro2::TokenStream> {
    let canonical = generate_jsonrpc_canonical_dispatch(service_def, method);
    let legacy = method
        .versions
        .iter()
        .map(|version| generate_jsonrpc_legacy_dispatch(service_def, method, version));
    std::iter::once(canonical).chain(legacy).collect()
}

fn generate_jsonrpc_canonical_dispatch(
    service_def: &ServiceDefinition,
    method: &MethodDefinition,
) -> proc_macro2::TokenStream {
    let method_wire = jsonrpc_method_wire_name(method);
    let parse_params =
        jsonrpc_parse_params_code(&quote::format_ident!("params"), &method.request_type);
    let (tenant_check, access_check, handler_call) =
        guarded_handler_call(service_def, method, &method_wire);
    let handler_error = handler_error_response_code(&method_wire);

    let body = quote! {
        #tenant_check
        #parse_params
        #access_check

        match #handler_call {
            Ok(result) => {
                match serde_json::to_value(result) {
                    Ok(result_value) => ras_jsonrpc_types::JsonRpcResponse::success(result_value, request.id.clone()),
                    Err(e) => ras_jsonrpc_types::JsonRpcResponse::error(
                        ras_jsonrpc_types::JsonRpcError::internal_error(e.to_string()),
                        request.id.clone()
                    ),
                }
            }
            Err(e) => #handler_error,
        }
    };

    tracked_method_arm(&method.auth, &method_wire, body)
}

/// The tenant check, the access check on the canonical `params`, and the call that passes their
/// results on.
///
/// All come from here, for the current and the legacy methods, so that a handler call is never
/// generated without the checks in front of it.
fn guarded_handler_call(
    service_def: &ServiceDefinition,
    method: &MethodDefinition,
    method_wire: &str,
) -> (
    proc_macro2::TokenStream,
    proc_macro2::TokenStream,
    proc_macro2::TokenStream,
) {
    let method_name = &method.name;
    let (caller_arg, caller) = match &method.auth {
        AuthRequirement::Unauthorized => (quote! {}, quote! {}),
        AuthRequirement::OptionalAuth => (quote! { caller, }, quote! { &caller }),
        AuthRequirement::WithPermissions(_) => (quote! { user, }, quote! { user }),
    };
    let Checks {
        tenant,
        access,
        arguments,
    } = service_def.access.enforce(
        method.guard(),
        Enforcement {
            runtime: &quote! { ras_jsonrpc_core },
            service: quote! { self.service },
            operation: method_wire,
            caller,
            parameter: &|field| quote! { params.#field },
            request: Some(quote! { params }),
            deny: &|error| {
                quote! {
                    return ras_jsonrpc_types::JsonRpcResponse::error(
                        ras_jsonrpc_core::access_error_to_rpc(&#error),
                        request.id.clone()
                    );
                }
            },
        },
    );
    (
        tenant,
        access,
        quote! { self.service.#method_name(#caller_arg #arguments params).await },
    )
}

/// Wraps a method's decoding, access check and handler call in the usage and duration trackers.
///
/// Authentication and the permission check run first and may return early; such a
/// rejection reaches neither tracker. Everything after it runs inside an async block,
/// so an early `return` there (bad params, a failed migration, a denied access check)
/// still produces a response that the duration tracker records, with `success` false
/// for any error.
fn tracked_method_arm(
    auth: &AuthRequirement,
    method_wire: &str,
    body: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let (auth_check, tracker_user) = jsonrpc_auth_check_code(auth);
    quote! {
        #method_wire => {
            #auth_check

            if let Some(tracker) = &self.usage_tracker {
                let tracker_headers =
                    ras_jsonrpc_core::redact_sensitive_headers_for_auth_transport(&headers, &self.auth_transport);
                tracker(&tracker_headers, authenticated_user.as_ref(), &request).await;
            }

            let __ras_start = std::time::Instant::now();
            let __ras_response: ras_jsonrpc_types::JsonRpcResponse = async {
                #body
            }
            .await;

            if let Some(duration_tracker) = &self.method_duration_tracker {
                duration_tracker(
                    #method_wire,
                    #tracker_user,
                    __ras_start.elapsed(),
                    __ras_response.error.is_none(),
                )
                .await;
            }

            __ras_response
        }
    }
}

fn generate_jsonrpc_legacy_dispatch(
    service_def: &ServiceDefinition,
    method: &MethodDefinition,
    version: &MethodVersionDefinition,
) -> proc_macro2::TokenStream {
    let method_wire = &version.wire_name;
    let canonical_request_type = &method.request_type;
    let canonical_response_type = &method.response_type;
    let legacy_request_type = &version.request_type;
    let legacy_response_type = &version.response_type;
    let migration_type = &version.migration_type;
    let legacy_params_ident = quote::format_ident!("legacy_params");
    let params_ident = quote::format_ident!("params");
    let parse_params = jsonrpc_parse_params_code(&legacy_params_ident, legacy_request_type);
    let (tenant_check, access_check, handler_call) =
        guarded_handler_call(service_def, method, method_wire);
    let handler_error = handler_error_response_code(method_wire);

    let body = quote! {
            #tenant_check
            #parse_params

            let #params_ident: #canonical_request_type =
                match <#migration_type as ras_jsonrpc_core::VersionMigration<#legacy_request_type, #canonical_request_type>>::migrate(#legacy_params_ident) {
                    Ok(params) => params,
                    // The error type of a migration may be `Infallible`, and rustc then reports this arm as
                    // unreachable code in the crate that invokes the macro.
                    #[allow(unreachable_code)]
                    Err(e) => return ras_jsonrpc_types::JsonRpcResponse::error(
                        ras_jsonrpc_types::JsonRpcError::invalid_params(e.to_string()),
                        request.id.clone()
                    ),
                };

            #access_check

            match #handler_call {
                Ok(result) => {
                    let result: #legacy_response_type =
                        match <#migration_type as ras_jsonrpc_core::VersionMigration<#canonical_response_type, #legacy_response_type>>::migrate(result) {
                            Ok(result) => result,
                            #[allow(unreachable_code)]
                            Err(e) => return ras_jsonrpc_types::JsonRpcResponse::error(
                                ras_jsonrpc_types::JsonRpcError::internal_error(e.to_string()),
                                request.id.clone()
                            ),
                        };

                    match serde_json::to_value(result) {
                        Ok(result_value) => ras_jsonrpc_types::JsonRpcResponse::success(result_value, request.id.clone()),
                        Err(e) => ras_jsonrpc_types::JsonRpcResponse::error(
                            ras_jsonrpc_types::JsonRpcError::internal_error(e.to_string()),
                            request.id.clone()
                        ),
                    }
                }
                Err(e) => #handler_error,
            }
    };

    tracked_method_arm(&method.auth, method_wire, body)
}

/// Turns a handler's `Err(e)` into a response.
fn handler_error_response_code(method_wire: &str) -> proc_macro2::TokenStream {
    quote! {
        ras_jsonrpc_types::JsonRpcResponse::error(
            ras_jsonrpc_core::handler_error_to_rpc(#method_wire, e.as_ref()),
            request.id.clone()
        )
    }
}
