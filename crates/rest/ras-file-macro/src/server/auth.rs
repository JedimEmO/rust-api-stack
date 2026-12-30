use crate::parser::{AuthRequirement, Endpoint, FileServiceDefinition};
use proc_macro2::TokenStream;
use quote::quote;
use ras_access_codegen::{Checks, Enforcement};

/// Resolves `user`, and rejects a caller that may not use the endpoint.
pub(super) fn generate_auth_check(auth: &AuthRequirement) -> TokenStream {
    match auth {
        AuthRequirement::Unauthorized => quote! {
            let user: Option<::ras_auth_core::AuthenticatedUser> = None;
        },
        AuthRequirement::OptionalAuth => quote! {
            // Best-effort authentication for an OPTIONAL_AUTH file route — never
            // rejected. Resolves to None for a missing/invalid credential (or a
            // cookie that fails CSRF on an unsafe method), Some(user) otherwise.
            // The caller is surfaced through FileRequestContext::new below.
            let user: Option<::ras_auth_core::AuthenticatedUser> =
                ::ras_auth_core::resolve_caller_with_extensions(method, &parts.headers, &parts.extensions, &state.4, state.1.as_deref())
                    .await
                    .into_authenticated();
        },
        AuthRequirement::WithPermissions(permission_groups) => {
            let groups = permission_groups.iter().map(|group| {
                quote! { ::std::vec![#(::std::string::String::from(#group)),*] }
            });
            quote! {
                // Credential, CSRF, authentication and OR-of-AND permission groups: the pipeline
                // that the REST servers use too.
                let user = match ::ras_auth_core::authorize_request_with_extensions(
                    method,
                    &parts.headers,
                    &parts.extensions,
                    &state.4,
                    state.1.as_deref(),
                    &[#(#groups),*],
                ).await {
                    Ok(user) => Some(user),
                    Err(error) => {
                        error.log();
                        return __ras_file_rejection(error.into());
                    }
                };
            }
        }
    }
}

/// The tenant and access checks of the endpoint, and the handler arguments they give. They need the
/// decoded `path_value`, and nothing of the body.
pub(super) fn generate_guard(
    definition: &FileServiceDefinition,
    endpoint: &Endpoint,
    method: &str,
) -> Checks {
    let caller = match &endpoint.auth {
        AuthRequirement::WithPermissions(_) => quote! {
            user.as_ref().expect("authenticated user exists after auth check")
        },
        AuthRequirement::OptionalAuth | AuthRequirement::Unauthorized => {
            quote! { &::ras_auth_core::Caller::from(user.clone()) }
        }
    };
    definition.access.enforce(
        endpoint.guard(),
        Enforcement {
            runtime: &quote! { ::ras_auth_core },
            service: quote! { state.0.0 },
            operation: &format!("{method} {}", endpoint.path.value()),
            caller,
            parameter: &|name| quote! { path_value.#name },
            request: None,
            deny: &|error| quote! { return __ras_file_rejection(#error.into()); },
        },
    )
}
