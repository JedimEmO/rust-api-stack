//! Static API explorer hosting for REST services

use crate::ServiceDefinition;
use proc_macro2::TokenStream;
use quote::quote;

/// Configuration for static file hosting.
#[derive(Debug, Clone)]
pub struct StaticHostingConfig {
    /// Whether to enable static hosting.
    pub serve_docs: bool,
    /// URL path for documentation (default "/docs").
    pub docs_path: String,
}

impl Default for StaticHostingConfig {
    fn default() -> Self {
        Self {
            serve_docs: false,
            docs_path: "/docs".to_string(),
        }
    }
}

/// Generates static API explorer handler code.
pub fn generate_static_hosting_code(
    service_def: &ServiceDefinition,
    static_config: &StaticHostingConfig,
) -> TokenStream {
    if !static_config.serve_docs {
        return quote! {};
    }

    const TEMPLATE_CONTENT: &str = ras_api_explorer_assets::TEMPLATE;

    let service_name = &service_def.service_name;
    let base_path = service_def.base_path.trim_end_matches('/').to_string();
    let docs_path = ensure_leading_slash(&static_config.docs_path);
    let openapi_route = format!("{}/openapi.json", docs_path.trim_end_matches('/'));
    let spec_path = join_paths(&base_path, &openapi_route);
    let api_base_path = if base_path.is_empty() {
        "/".to_string()
    } else {
        base_path
    };

    let openapi_fn_name = quote::format_ident!(
        "try_generate_{}_openapi",
        service_name.to_string().to_lowercase()
    );
    let docs_handler_name =
        quote::format_ident!("{}_docs_handler", service_name.to_string().to_lowercase());
    let template_lit = syn::LitStr::new(TEMPLATE_CONTENT, proc_macro2::Span::call_site());
    let config_placeholder = ras_api_explorer_assets::CONFIG_PLACEHOLDER;

    quote! {
        async fn #docs_handler_name() -> ::axum::response::Html<String> {
            static HTML: ::std::sync::OnceLock<String> = ::std::sync::OnceLock::new();

            let html = HTML.get_or_init(|| {
                const TEMPLATE: &str = #template_lit;
                let config_json = ::serde_json::json!({
                    "serviceName": stringify!(#service_name),
                    "protocol": "rest",
                    "specPath": #spec_path,
                    "apiBasePath": #api_base_path
                })
                .to_string()
                .replace("<", "\\u003c");

                TEMPLATE.replace(#config_placeholder, &config_json)
            });

            ::axum::response::Html(html.clone())
        }

        // Built on first request and kept, failure included, so a failing
        // example runs once. Authorization runs before this handler, so an
        // unauthorized request never reaches the cache.
        async fn openapi_json_handler() -> ::axum::response::Response {
            use ::axum::response::IntoResponse;

            static DOC: ::std::sync::OnceLock<
                ::std::result::Result<::serde_json::Value, ras_rest_core::SpecGenerationError>,
            > = ::std::sync::OnceLock::new();

            match DOC.get_or_init(#openapi_fn_name) {
                Ok(doc) => ::axum::Json(doc.clone()).into_response(),
                Err(error) => {
                    ras_rest_core::tracing::error!(%error, "OpenAPI document could not be generated");
                    (
                        ::axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        "OpenAPI document unavailable",
                    )
                        .into_response()
                }
            }
        }
    }
}

/// Generates route registrations for static hosting.
pub fn generate_static_routes(
    service_def: &ServiceDefinition,
    static_config: &StaticHostingConfig,
) -> TokenStream {
    if !static_config.serve_docs {
        return quote! {};
    }

    let docs_path = ensure_leading_slash(&static_config.docs_path);
    let openapi_path = format!("{}/openapi.json", docs_path.trim_end_matches('/'));
    let docs_handler_name = quote::format_ident!(
        "{}_docs_handler",
        service_def.service_name.to_string().to_lowercase()
    );

    if !service_def.docs_require_auth {
        // Default: docs and openapi.json are public (conventional API-explorer
        // behavior). Documented as such on the `docs_require_auth` field.
        return quote! {
            {
                router = router
                    .route(#docs_path, ::axum::routing::get(#docs_handler_name))
                    .route(#openapi_path, ::axum::routing::get(openapi_json_handler));
            }
        };
    }

    // Gated: require an authenticated caller (any authenticated user — empty
    // permission groups) before serving the docs page or the OpenAPI document.
    // Uses the same shared authorization pipeline as the endpoints.
    quote! {
        {
            let auth_provider = self.auth_provider.clone();
            let auth_transport = self.auth_transport.clone();
            router = router
                .route(#docs_path, ::axum::routing::get({
                    let auth_provider = auth_provider.clone();
                    let auth_transport = auth_transport.clone();
                    move |headers: ::axum::http::HeaderMap, __ras_extensions: ::axum::http::Extensions| {
                        let auth_provider = auth_provider.clone();
                        let auth_transport = auth_transport.clone();
                        async move {
                            use ::axum::response::IntoResponse;
                            let __ras_docs_groups: Vec<Vec<String>> = Vec::new();
                            match ras_auth_core::authorize_request_with_extensions(
                                "GET",
                                &headers,
                                &__ras_extensions,
                                &auth_transport,
                                auth_provider.as_deref(),
                                &__ras_docs_groups,
                            ).await {
                                Ok(_) => #docs_handler_name().await.into_response(),
                                Err(error) => __ras_authorize_error_response(error),
                            }
                        }
                    }
                }))
                .route(#openapi_path, ::axum::routing::get({
                    let auth_provider = auth_provider.clone();
                    let auth_transport = auth_transport.clone();
                    move |headers: ::axum::http::HeaderMap, __ras_extensions: ::axum::http::Extensions| {
                        let auth_provider = auth_provider.clone();
                        let auth_transport = auth_transport.clone();
                        async move {
                            use ::axum::response::IntoResponse;
                            let __ras_docs_groups: Vec<Vec<String>> = Vec::new();
                            match ras_auth_core::authorize_request_with_extensions(
                                "GET",
                                &headers,
                                &__ras_extensions,
                                &auth_transport,
                                auth_provider.as_deref(),
                                &__ras_docs_groups,
                            ).await {
                                Ok(_) => openapi_json_handler().await.into_response(),
                                Err(error) => __ras_authorize_error_response(error),
                            }
                        }
                    }
                }));
        }
    }
}

fn ensure_leading_slash(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn join_paths(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let path = ensure_leading_slash(path);

    if base.is_empty() {
        path
    } else {
        format!("{base}{path}")
    }
}
