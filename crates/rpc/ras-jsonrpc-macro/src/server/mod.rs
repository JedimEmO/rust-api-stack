//! JSON-RPC service trait and builder.

use crate::ast::*;
use quote::quote;
use ras_access_codegen::HookStyle;

mod dispatch;
mod http;

pub(crate) use dispatch::jsonrpc_method_wire_name;

pub(crate) fn generate_server_code(service_def: &ServiceDefinition) -> proc_macro2::TokenStream {
    let service_name = &service_def.service_name;
    let service_trait_name = quote::format_ident!("{}Trait", service_name);
    let builder_name = quote::format_ident!("{}Builder", service_name);

    let trait_methods = service_def.methods.iter().map(|method| {
        let method_name = &method.name;
        let request_type = &method.request_type;
        let response_type = &method.response_type;

        let caller = match &method.auth {
            AuthRequirement::Unauthorized => quote! {},
            AuthRequirement::OptionalAuth => quote! { caller: ras_jsonrpc_core::Caller, },
            AuthRequirement::WithPermissions(_) => {
                quote! { user: &ras_jsonrpc_core::AuthenticatedUser, }
            }
        };
        let guarded = service_def
            .access
            .handler_parameters(&quote! { ras_jsonrpc_core }, method.guard());

        quote! {
            fn #method_name(&self, #caller #guarded request: #request_type) -> impl std::future::Future<Output = Result<#response_type, Box<dyn std::error::Error + Send + Sync>>> + Send;
        }
    });

    let http_methods = http::generate_http_methods(service_def);
    let access_definitions = service_def.access.definitions();
    let access_items = service_def
        .access
        .trait_items(&quote! { ras_jsonrpc_core }, HookStyle::ReturnsFuture);

    quote! {
        #access_definitions

        /// Generated service trait
        #[allow(private_interfaces, private_bounds)]
        pub trait #service_trait_name: Send + Sync + 'static {
            #access_items
            #(#trait_methods)*
        }

        /// Generated builder for the JSON-RPC service
        pub struct #builder_name<T: #service_trait_name> {
            base_url: String,
            service: std::sync::Arc<T>,
            auth_provider: Option<Box<dyn ras_jsonrpc_core::AuthProvider>>,
            auth_transport: ras_jsonrpc_core::AuthTransportConfig,
            usage_tracker: Option<Box<dyn Fn(&axum::http::HeaderMap, Option<&ras_jsonrpc_core::AuthenticatedUser>, &ras_jsonrpc_types::JsonRpcRequest) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>>,
            method_duration_tracker: Option<Box<dyn Fn(&str, Option<&ras_jsonrpc_core::AuthenticatedUser>, std::time::Duration, bool) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>>,
        }

        impl<T: #service_trait_name> #builder_name<T> {
            /// Create a new builder with the service implementation.
            ///
            /// The JSON-RPC route defaults to `/rpc`; use `base_url` to override it.
            pub fn new(service: T) -> Self {
                Self {
                    base_url: "/rpc".to_string(),
                    service: std::sync::Arc::new(service),
                    auth_provider: None,
                    auth_transport: ras_jsonrpc_core::AuthTransportConfig::default(),
                    usage_tracker: None,
                    method_duration_tracker: None,
                }
            }

            /// Override the JSON-RPC route path.
            pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
                self.base_url = base_url.into();
                self
            }

            /// Set the auth provider
            pub fn auth_provider<A: ras_jsonrpc_core::AuthProvider>(mut self, provider: A) -> Self {
                self.auth_provider = Some(Box::new(provider));
                self
            }

            /// Enable cookie authentication alongside bearer tokens.
            ///
            /// Installs a default double-submit CSRF config when none is set,
            /// because cookie credentials are CSRF-exploitable on unsafe methods.
            /// Override with `csrf_protection`.
            pub fn auth_cookie(mut self, cookie: ras_jsonrpc_core::AuthCookieConfig) -> Self {
                self.auth_transport.cookie = Some(cookie);
                if self.auth_transport.csrf.is_none() {
                    self.auth_transport.csrf = Some(ras_jsonrpc_core::CsrfConfig::default());
                }
                self
            }

            /// Replace the full auth transport configuration.
            pub fn auth_transport(mut self, transport: ras_jsonrpc_core::AuthTransportConfig) -> Self {
                self.auth_transport = transport;
                self
            }

            /// Require CSRF validation for cookie-authenticated JSON-RPC requests.
            pub fn csrf_protection(mut self, csrf: ras_jsonrpc_core::CsrfConfig) -> Self {
                self.auth_transport.csrf = Some(csrf);
                self
            }

            /// Set the usage tracker.
            ///
            /// Called once for each call to a declared method that passes authorization,
            /// before its params are decoded. It receives the request headers (credentials
            /// redacted), the authenticated user (if any) and the JSON-RPC request. Calls
            /// rejected for a missing or invalid credential or a missing permission, and
            /// calls to unknown methods, reach neither tracker.
            pub fn with_usage_tracker<F, Fut>(mut self, tracker: F) -> Self
            where
                F: Fn(&axum::http::HeaderMap, Option<&ras_jsonrpc_core::AuthenticatedUser>, &ras_jsonrpc_types::JsonRpcRequest) -> Fut + Send + Sync + 'static,
                Fut: std::future::Future<Output = ()> + Send + 'static,
            {
                self.usage_tracker = Some(Box::new(move |headers, user, request| {
                    Box::pin(tracker(headers, user, request))
                }));
                self
            }

            /// Set the method duration tracker.
            ///
            /// Called once for every call the usage tracker saw, after the response is
            /// built. It receives the method's wire name, the authenticated user (if any),
            /// the time from the usage tracker to the finished response, and whether the
            /// call succeeded: `false` when the response is a JSON-RPC error, such as
            /// invalid params or a handler error.
            pub fn with_method_duration_tracker<F, Fut>(mut self, tracker: F) -> Self
            where
                F: Fn(&str, Option<&ras_jsonrpc_core::AuthenticatedUser>, std::time::Duration, bool) -> Fut + Send + Sync + 'static,
                Fut: std::future::Future<Output = ()> + Send + 'static,
            {
                self.method_duration_tracker = Some(Box::new(move |method, user, duration, success| {
                    Box::pin(tracker(method, user, duration, success))
                }));
                self
            }

            #http_methods
        }
    }
}
