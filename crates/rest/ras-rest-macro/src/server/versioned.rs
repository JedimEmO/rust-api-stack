//! Request and response adaptation for versioned routes.

use super::handlers::{context_args, enforce_guard, identify_caller, tracked_handler};
use super::request::{
    effective_body_limit_tokens, generate_body_extraction, generate_rest_parts_init,
    rest_canonical_args_from_parts, rest_request_part_idents,
};
use crate::ast::*;
use quote::quote;
use ras_access_codegen::Checks;
use syn::Ident;

pub(super) fn generate_legacy_handler_body(
    service_def: &ServiceDefinition,
    endpoint: &EndpointDefinition,
    version: &EndpointVersionDefinition,
) -> proc_macro2::TokenStream {
    let service_name = &service_def.service_name;
    let handler_name = &endpoint.handler_name;
    let method = endpoint.method.as_str();
    let path = &version.path;
    let migration_type = &version.migration_type;
    let canonical_response_type = &endpoint.response_type;
    let legacy_response_type = &version.response_type;
    let canonical_version = endpoint.version.as_deref().unwrap_or("current");
    let (canonical_request_ident, _, _) =
        rest_request_part_idents(service_name, handler_name, canonical_version);
    let (legacy_request_ident, _, _) =
        rest_request_part_idents(service_name, handler_name, &version.version);
    let legacy_parts_init = generate_rest_parts_init(
        service_name,
        handler_name,
        &version.version,
        &version.path_params,
        &version.query_params,
        version.request_type.as_ref(),
    );
    let canonical_parts_ident = quote::format_ident!("canonical_parts");
    let canonical_args = rest_canonical_args_from_parts(endpoint, &canonical_parts_ident);
    let context = context_args(endpoint);

    let json_handling = if version.request_type.is_some() {
        generate_body_extraction(
            service_def.require_json_content_type,
            &effective_body_limit_tokens(endpoint),
            method,
            path,
        )
    } else {
        quote! {}
    };

    // The keys come from the migrated request, which is what the handler acts on. The access check
    // therefore runs after the body is read and migrated, unlike on the canonical route.
    let parameter = |name: &Ident| {
        let in_path = endpoint.path_params.iter().any(|param| param.name == *name);
        if in_path {
            quote! { #canonical_parts_ident.path.#name }
        } else {
            quote! { #canonical_parts_ident.query.#name }
        }
    };
    let Checks {
        tenant: tenant_check,
        access: access_check,
        arguments: guarded,
    } = enforce_guard(service_def, endpoint, method, path, &parameter);

    let tracked = tracked_handler(
        method,
        path,
        quote! {
            #tenant_check
            #json_handling

            let legacy_parts: #legacy_request_ident = #legacy_parts_init;
            let #canonical_parts_ident: #canonical_request_ident =
                match <#migration_type as ras_rest_core::VersionMigration<#legacy_request_ident, #canonical_request_ident>>::migrate(legacy_parts) {
                    Ok(parts) => parts,
                    // The error type of a migration may be `Infallible`, and rustc then reports this arm as
                    // unreachable code in the crate that invokes the macro.
                    #[allow(unreachable_code)]
                    Err(e) => {
                        use axum::response::IntoResponse;
                        ras_rest_core::tracing::warn!(
                            detail = %ras_auth_core::sanitize_log_detail(&e.to_string()),
                            "rejected request: migration failed"
                        );
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            axum::Json(serde_json::json!({
                                "error": "Invalid request"
                            }))
                        ).into_response();
                    },
                };

            #access_check

            match service.#handler_name(#context #guarded #(#canonical_args),*).await {
                Ok(rest_response) => {
                    use axum::response::IntoResponse;
                    let status_code = axum::http::StatusCode::from_u16(rest_response.status)
                        .unwrap_or(axum::http::StatusCode::OK);
                    match <#migration_type as ras_rest_core::VersionMigration<#canonical_response_type, #legacy_response_type>>::migrate(rest_response.body) {
                        Ok(body) => __ras_success_response(status_code, body),
                        #[allow(unreachable_code)]
                        Err(e) => {
                            ras_rest_core::tracing::error!(error = %e, "Response migration failed");
                            (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                axum::Json(serde_json::json!({
                                    "error": "Internal server error"
                                }))
                            ).into_response()
                        },
                    }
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
