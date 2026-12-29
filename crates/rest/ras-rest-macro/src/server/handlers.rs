//! The steps every generated route runs, and the canonical handler invocation.
//!
//! A canonical and a legacy route differ in where the handler's arguments come from. They share
//! [`identify_caller`], [`enforce_guard`] and [`tracked_handler`], so neither can skip a step
//! the other runs.

use super::request::{effective_body_limit_tokens, generate_body_extraction};
use crate::ast::*;
use proc_macro2::TokenStream;
use quote::quote;
use ras_access_codegen::{Checks, Enforcement};
use syn::Ident;

pub(super) fn generate_handler_body(
    service_def: &ServiceDefinition,
    endpoint: &EndpointDefinition,
) -> TokenStream {
    let handler_name = &endpoint.handler_name;
    let method = endpoint.method.as_str();
    let path = &endpoint.path;

    let path_values: Vec<TokenStream> = if endpoint.path_params.len() == 1 {
        vec![quote! { path_params }]
    } else {
        (0..endpoint.path_params.len())
            .map(|index| {
                let index = syn::Index::from(index);
                quote! { path_params.#index }
            })
            .collect()
    };
    let query_names = endpoint.query_params.iter().map(|param| &param.name);
    let query_values = query_names.map(|name| quote! { query_params.#name });

    let parameter = |name: &Ident| {
        let position = endpoint
            .path_params
            .iter()
            .position(|param| param.name == *name);
        match position {
            Some(index) => path_values[index].clone(),
            None => quote! { query_params.#name },
        }
    };
    let Checks {
        tenant: tenant_check,
        access: access_check,
        arguments: guarded,
    } = enforce_guard(service_def, endpoint, method, path, &parameter);

    let (body_extraction, body) = if endpoint.request_type.is_some() {
        let limit = effective_body_limit_tokens(endpoint);
        (
            generate_body_extraction(service_def.require_json_content_type, &limit, method, path),
            quote! { body },
        )
    } else {
        (quote! {}, quote! {})
    };

    let context = context_args(endpoint);
    let tracked = tracked_handler(
        method,
        path,
        quote! {
            #tenant_check
            #access_check
            #body_extraction
            match service.#handler_name(#context #guarded #(#path_values,)* #(#query_values,)* #body).await {
                Ok(rest_response) => {
                    let status_code = axum::http::StatusCode::from_u16(rest_response.status)
                        .unwrap_or(axum::http::StatusCode::OK);
                    __ras_success_response(status_code, rest_response.body)
                },
                Err(rest_error) => __ras_rest_error_response(rest_error),
            }
        },
    );
    let identify_caller = identify_caller(endpoint, method);

    quote! {
        #identify_caller
        #tracked
    }
}

/// The leading handler arguments, each with a trailing comma: the caller or user, then the
/// headers and the extensions when the endpoint asks for them.
pub(super) fn context_args(endpoint: &EndpointDefinition) -> TokenStream {
    let caller = match &endpoint.auth {
        AuthRequirement::Unauthorized => quote! {},
        AuthRequirement::OptionalAuth => quote! { caller, },
        AuthRequirement::WithPermissions(_) => quote! { &user, },
    };
    let headers = endpoint.with_headers.then(|| quote! { headers.clone(), });
    let extensions = endpoint
        .with_extensions
        .then(|| quote! { __ras_extensions.clone(), });
    quote! { #caller #headers #extensions }
}

/// Authenticates the caller and checks the permissions, before the path, query or body is used.
///
/// Binds `user` or `caller` according to the auth requirement, and `__ras_tracker_user` always.
/// Returns early with the rejection of a `WITH_PERMISSIONS` endpoint.
pub(super) fn identify_caller(endpoint: &EndpointDefinition, method: &str) -> TokenStream {
    match &endpoint.auth {
        AuthRequirement::Unauthorized => quote! {
            let __ras_tracker_user: Option<&ras_auth_core::AuthenticatedUser> = None;
        },
        AuthRequirement::OptionalAuth => quote! {
            // Best-effort authentication for an OPTIONAL_AUTH route: never
            // rejected — Caller::Anonymous when no/invalid credential is
            // present, Caller::Authenticated otherwise.
            let caller = ras_auth_core::resolve_caller_with_extensions(
                #method,
                &headers,
                &__ras_extensions,
                &auth_transport,
                auth_provider.as_deref(),
            ).await;
            // Snapshot the user for tracking; `caller` is moved into the handler.
            let __ras_caller_user = caller.authenticated().cloned();
            let __ras_tracker_user: Option<&ras_auth_core::AuthenticatedUser> = __ras_caller_user.as_ref();
        },
        AuthRequirement::WithPermissions(_) => quote! {
            // Authenticate and authorize: credential → CSRF → authenticate
            // → OR-of-AND permission groups (shared ras-auth-core pipeline)
            let user = match ras_auth_core::authorize_request_with_extensions(
                #method,
                &headers,
                &__ras_extensions,
                &auth_transport,
                auth_provider.as_deref(),
                &required_permission_groups,
            ).await {
                Ok(user) => user,
                Err(error) => return __ras_authorize_error_response(error),
            };
            let __ras_tracker_user: Option<&ras_auth_core::AuthenticatedUser> = Some(&user);
        },
    }
}

/// The tenant and access checks of the endpoint, and the handler arguments they give. `parameter`
/// gives the value that the handler receives under a name.
pub(super) fn enforce_guard(
    service_def: &ServiceDefinition,
    endpoint: &EndpointDefinition,
    method: &str,
    path: &str,
    parameter: &dyn Fn(&Ident) -> TokenStream,
) -> Checks {
    service_def.access.enforce(
        endpoint.guard(),
        Enforcement {
            runtime: &quote! { ras_auth_core },
            service: quote! { service },
            operation: &format!("{method} {path}"),
            caller: match &endpoint.auth {
                AuthRequirement::WithPermissions(_) => quote! { &user },
                AuthRequirement::OptionalAuth | AuthRequirement::Unauthorized => {
                    quote! { &caller }
                }
            },
            parameter,
            request: None,
            deny: &|error| quote! { return __ras_rest_error_response(#error.into()); },
        },
    )
}

/// Wraps the access check, request decoding and the handler call in the usage and duration
/// trackers.
///
/// Authentication and the permission check run before this code and may return
/// early; such a rejection reaches neither tracker. `body` runs inside an async
/// block, so an early `return` there (a denied access check, a body that does not
/// decode, a failed migration) still produces a response that the duration tracker
/// records. The request counts as a success unless the response status is 4xx or 5xx.
///
/// Expects `__ras_tracker_user: Option<&AuthenticatedUser>` in scope.
pub(super) fn tracked_handler(method: &str, path: &str, body: TokenStream) -> TokenStream {
    quote! {
        if let Some(tracker) = &with_usage_tracker {
            let tracker_headers =
                ras_auth_core::redact_sensitive_headers_for_auth_transport(&headers, &auth_transport);
            tracker(&tracker_headers, __ras_tracker_user, #method, #path).await;
        }

        let __ras_start = std::time::Instant::now();
        let __ras_response: axum::response::Response = async {
            #body
        }
        .await;

        if let Some(tracker) = &with_method_duration_tracker {
            let __ras_status = __ras_response.status();
            let __ras_success = !(__ras_status.is_client_error() || __ras_status.is_server_error());
            tracker(#method, #path, __ras_tracker_user, __ras_start.elapsed(), __ras_success).await;
        }

        __ras_response
    }
}
