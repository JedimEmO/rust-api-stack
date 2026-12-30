//! The generated server: the service trait, the router builder, and the checks of each channel.

use crate::{
    names::channel_type,
    parser::{Auth, Channel, Message, MessageAccess, ServiceDefinition},
    protocol::codec,
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use ras_access_codegen::{Checks, Enforcement, HookStyle};
use syn::{Ident, ext::IdentExt};

pub fn generate(service: &ServiceDefinition) -> TokenStream {
    let runtime = runtime();
    let service_name = &service.service_name;
    let trait_name = format_ident!("{service_name}Trait");
    let access_definitions = service.access.definitions();
    let access_items = service
        .access
        .trait_items(&runtime, HookStyle::ReturnsFuture);

    let aliases = service.channels.iter().map(|channel| {
        let alias = channel_type(service, channel, "Channel");
        let incoming = channel_type(service, channel, "Incoming");
        let send = &channel.send;
        let doc = format!("The handler's end of the channel `{}`.", channel.name);
        quote! {
            #[doc = #doc]
            pub type #alias = ::ras_channel_core::Channel<#incoming, #send>;
        }
    });
    let methods = service.channels.iter().map(|channel| {
        let docs = &channel.docs;
        let method = &channel.name;
        let alias = channel_type(service, channel, "Channel");
        let caller = match &channel.auth {
            Auth::Unauthorized => quote! {},
            Auth::Optional => quote! { caller: #runtime::Caller, },
            Auth::Permissions(_) => quote! { user: &#runtime::AuthenticatedUser, },
        };
        let guarded = service.access.handler_parameters(&runtime, channel.guard());
        let names = channel.params.iter().map(|param| &param.name);
        let types = channel.params.iter().map(|param| &param.ty);
        quote! {
            #(#docs)*
            fn #method(
                &self, #caller #guarded #(#names: #types,)* channel: #alias,
            ) -> impl ::std::future::Future<Output = ::ras_channel_core::ChannelResult> + Send;
        }
    });
    let channels = service
        .channels
        .iter()
        .map(|channel| ChannelCode::new(service, channel).generate());
    let builder = builder(service);

    quote! {
        #access_definitions
        #(#aliases)*

        /// The channels of the service.
        ///
        /// A handler runs until it returns, which closes the connection. When the connection
        /// ends first, `channel.recv()` gives `None`, and the handler has a moment to clean up.
        #[allow(private_interfaces, private_bounds)]
        pub trait #trait_name: Send + Sync + 'static {
            #access_items
            #(#methods)*
        }

        #builder
        #(#channels)*
    }
}

fn builder(service: &ServiceDefinition) -> TokenStream {
    let service_name = &service.service_name;
    let trait_name = format_ident!("{service_name}Trait");
    let builder = format_ident!("{service_name}Builder");
    let doc = format!("Builds the router of `{service_name}`.");
    let routes = service.channels.iter().map(|channel| {
        let path = format!("{}{}", service.base_path, channel.path);
        let open = open_function(channel);
        // `any`, because a WebSocket over HTTP/2 is a CONNECT and not a GET.
        quote! { .route(#path, ::ras_channel_core::server::__private::any(#open::<S>)) }
    });
    quote! {
        #[doc = #doc]
        pub struct #builder<S> {
            service: S,
            auth_provider: ::std::option::Option<::std::sync::Arc<dyn ::ras_channel_core::auth::AuthProvider>>,
            auth_transport: ::ras_channel_core::auth::AuthTransportConfig,
            allowed_origins: ::std::vec::Vec<::std::string::String>,
            config: ::ras_channel_core::ChannelConfig,
            shutdown: ::ras_channel_core::Shutdown,
        }

        impl<S: #trait_name> #builder<S> {
            /// A builder without an auth provider, which `WITH_PERMISSIONS` channels need.
            pub fn new(service: S) -> Self {
                Self {
                    service,
                    auth_provider: ::std::option::Option::None,
                    auth_transport: ::std::default::Default::default(),
                    allowed_origins: ::std::vec::Vec::new(),
                    config: ::std::default::Default::default(),
                    shutdown: ::std::default::Default::default(),
                }
            }

            /// Sets what turns a credential into a user.
            pub fn auth_provider(
                mut self,
                provider: impl ::ras_channel_core::auth::AuthProvider + 'static,
            ) -> Self {
                self.auth_provider = ::std::option::Option::Some(::std::sync::Arc::new(provider));
                self
            }

            /// Accepts the session cookie next to bearer tokens.
            ///
            /// The cookie counts only for a page of the same host as the server, or of an
            /// origin from [`allow_origin`](Self::allow_origin).
            pub fn auth_cookie(mut self, cookie: ::ras_channel_core::auth::AuthCookieConfig) -> Self {
                self.auth_transport = self.auth_transport.with_cookie(cookie);
                self
            }

            /// Replaces how credentials are read. The CSRF part has no effect here: the check of
            /// the origin takes its place.
            pub fn auth_transport(mut self, transport: ::ras_channel_core::auth::AuthTransportConfig) -> Self {
                self.auth_transport = transport;
                self
            }

            /// Lets pages of another origin, such as `https://app.example.com`, sign in with
            /// the session cookie. Behind a proxy that changes the `Host` header, the origin of
            /// your own pages is another origin too.
            pub fn allow_origin(mut self, origin: impl ::std::convert::Into<::std::string::String>) -> Self {
                self.allowed_origins.push(origin.into());
                self
            }

            /// Replaces the limits and intervals.
            pub fn config(mut self, config: ::ras_channel_core::ChannelConfig) -> Self {
                self.config = config;
                self
            }

            /// Lets the owner of the server close the channels before it stops.
            pub fn shutdown(mut self, shutdown: ::ras_channel_core::Shutdown) -> Self {
                self.shutdown = shutdown;
                self
            }

            /// The router with all channels.
            ///
            /// # Panics
            ///
            /// When the auth transport, an allowed origin or the config is invalid.
            pub fn build(self) -> ::ras_channel_core::server::__private::Router {
                let state = ::std::sync::Arc::new(__RasState {
                    service: ::std::sync::Arc::new(self.service),
                    server: ::ras_channel_core::server::ChannelServer::new(
                        self.auth_provider,
                        self.auth_transport,
                        self.allowed_origins,
                        self.config,
                        self.shutdown,
                    ),
                });
                ::ras_channel_core::server::__private::Router::new()
                    #(#routes)*
                    .with_state(state)
            }
        }

        struct __RasState<S> {
            service: ::std::sync::Arc<S>,
            server: ::ras_channel_core::server::ChannelServer,
        }
    }
}

/// The function that answers the request to open a channel.
fn open_function(channel: &Channel) -> Ident {
    format_ident!("__ras_open_{}", channel.name)
}

struct ChannelCode<'a> {
    service: &'a ServiceDefinition,
    channel: &'a Channel,
    trait_name: Ident,
    guard_type: Ident,
    path_type: Ident,
    /// The method and path, or the message, in logs.
    operation: String,
}

impl<'a> ChannelCode<'a> {
    fn new(service: &'a ServiceDefinition, channel: &'a Channel) -> Self {
        Self {
            service,
            channel,
            trait_name: format_ident!("{}Trait", service.service_name),
            guard_type: channel_type(service, channel, "__RasGuard"),
            path_type: channel_type(service, channel, "__RasPath"),
            operation: format!("CHANNEL {}{}", service.base_path, channel.path),
        }
    }

    fn generate(&self) -> TokenStream {
        let path_type = &self.path_type;
        let names = self.channel.params.iter().map(|param| &param.name);
        let types = self.channel.params.iter().map(|param| &param.ty);
        let open = self.open();
        let guard = self.guard();
        quote! {
            #[allow(non_camel_case_types)]
            #[derive(Clone)]
            struct #path_type { #(#names: #types),* }
            #open
            #guard
        }
    }

    /// Answers the request: identify the caller, decode the path, check the access, upgrade.
    fn open(&self) -> TokenStream {
        let Self {
            channel,
            trait_name,
            guard_type,
            path_type,
            ..
        } = self;
        let open = open_function(channel);
        let method = &channel.name;
        let requirement = match &channel.auth {
            Auth::Unauthorized => quote! { Unauthorized },
            Auth::Optional => quote! { Optional },
            Auth::Permissions(groups) => {
                let groups = permission_groups(groups);
                quote! { Permissions(#groups) }
            }
        };

        // Bound inside the match arm only, so that a parameter may have any name.
        let names: Vec<_> = channel.params.iter().map(|param| &param.name).collect();
        let types: Vec<_> = channel.params.iter().map(|param| &param.ty).collect();
        let path = match names.as_slice() {
            [] => quote! { #path_type {} },
            _ => {
                let (pattern, ty) = match (names.as_slice(), types.as_slice()) {
                    ([name], [ty]) => (quote! { #name }, quote! { #ty }),
                    _ => (quote! { (#(#names),*) }, quote! { (#(#types),*) }),
                };
                quote! {
                    match handshake.path::<#ty>().await {
                        ::std::result::Result::Ok(#pattern) => #path_type { #(#names),* },
                        ::std::result::Result::Err(response) => return response,
                    }
                }
            }
        };

        let identify = bind_user(
            &channel.auth,
            &quote! {
                return handshake.deny(::ras_channel_core::auth::AccessError::Forbidden)
            },
        );
        let Checks {
            tenant,
            access,
            arguments: _,
        } = self.service.access.enforce(
            channel.guard(),
            Enforcement {
                runtime: &runtime(),
                service: quote! { state.service },
                operation: &self.operation,
                caller: caller_expression(&channel.auth),
                parameter: &|name| quote! { path.#name },
                request: None,
                deny: &|error| quote! { return handshake.deny(#error); },
            },
        );

        let identify_connected = bind_user(&channel.auth, &quote! { return });
        let caller_argument = match &channel.auth {
            Auth::Unauthorized => quote! {},
            Auth::Optional => quote! { caller.clone(), },
            Auth::Permissions(_) => quote! { user, },
        };
        // The check borrows the tenant from the caller, which moves into the connection.
        let requires_tenant = self.service.access.requires_tenant(channel.guard());
        let own_tenant = requires_tenant.then(|| {
            quote! { let __ras_tenant = ::std::clone::Clone::clone(__ras_tenant); }
        });
        let tenant_argument = requires_tenant.then(|| quote! { &__ras_tenant, });
        let resource_argument = channel
            .options
            .checks_resource()
            .then(|| quote! { __ras_resource, });

        quote! {
            #[allow(unused_mut, unused_variables)]
            async fn #open<S: #trait_name>(
                ::ras_channel_core::server::__private::State(state):
                    ::ras_channel_core::server::__private::State<::std::sync::Arc<__RasState<S>>>,
                request: ::ras_channel_core::server::__private::Request,
            ) -> ::ras_channel_core::server::__private::Response {
                let mut handshake = match state
                    .server
                    .begin(request, ::ras_channel_core::server::Requirement::#requirement)
                    .await
                {
                    ::std::result::Result::Ok(handshake) => handshake,
                    ::std::result::Result::Err(response) => return response,
                };
                let path = #path;
                let caller = handshake.caller();
                #identify
                #tenant
                #access
                #own_tenant
                let service = ::std::sync::Arc::clone(&state.service);
                handshake
                    .accept(move |session, caller, config, shutdown| move |socket| async move {
                        let checked_at = session.identified_at();
                        let guard = #guard_type {
                            service: ::std::sync::Arc::clone(&service),
                            session,
                            path: path.clone(),
                        };
                        let connected = caller.clone();
                        let caller = &caller;
                        #identify_connected
                        ::ras_channel_core::server::run(
                            socket,
                            guard,
                            connected,
                            checked_at,
                            &config,
                            &shutdown,
                            |channel| service.#method(
                                #caller_argument
                                #tenant_argument
                                #resource_argument
                                #(path.#names,)*
                                channel,
                            ),
                        )
                        .await;
                    })
                    .await
            }
        }
    }

    /// The checks that repeat while the connection is open, and those of each message.
    fn guard(&self) -> TokenStream {
        let Self {
            channel,
            trait_name,
            guard_type,
            path_type,
            operation,
            ..
        } = self;
        let incoming = channel_type(self.service, channel, "Incoming");
        let outgoing = &channel.send;
        let codec = codec(self.service);

        let identify = bind_user(
            &channel.auth,
            &quote! {
                return ::std::result::Result::Err(::ras_channel_core::CloseReason::SessionEnded)
            },
        );
        let Checks { tenant, access, .. } = self.service.access.enforce(
            channel.guard(),
            Enforcement {
                runtime: &runtime(),
                service: quote! { self.service },
                operation,
                caller: caller_expression(&channel.auth),
                parameter: &|name| quote! { self.path.#name },
                request: None,
                deny: &|error| {
                    quote! {
                        return ::std::result::Result::Err(
                            ::ras_channel_core::CloseReason::from(&#error),
                        );
                    }
                },
            },
        );

        // A reference to an enum without variants needs the dereference to match nothing.
        let (matched, refuse) = if channel.receive.is_some() {
            (
                quote! { message },
                quote! {
                    ::std::option::Option::Some(
                        <#outgoing as ::std::convert::From<::ras_channel_core::Refusal>>::from(refusal),
                    )
                },
            )
        } else {
            (quote! { *message }, quote! { ::std::option::Option::None })
        };
        let names = channel.messages().iter().map(|message| {
            let variant = &message.name;
            let name = variant.unraw().to_string();
            quote! { #incoming::#variant { .. } => #name }
        });
        let admissions = channel.messages().iter().map(|message| {
            let variant = &message.name;
            let pattern = message.payload.is_some().then(|| quote! { (message) });
            let checks = self.admit(message);
            quote! { #incoming::#variant #pattern => { #checks } }
        });

        quote! {
            #[allow(non_camel_case_types, dead_code)]
            struct #guard_type<S> {
                service: ::std::sync::Arc<S>,
                session: ::ras_channel_core::server::Session,
                path: #path_type,
            }

            #[allow(unused_variables)]
            impl<S: #trait_name> ::ras_channel_core::server::Guard for #guard_type<S> {
                type Incoming = #incoming;
                type Outgoing = #outgoing;
                type Codec = #codec;

                const OPERATION: &'static str = #operation;

                fn name(message: &Self::Incoming) -> &'static str {
                    match #matched { #(#names),* }
                }

                async fn admit(
                    &self,
                    caller: &::ras_channel_core::auth::Caller,
                    message: &Self::Incoming,
                ) -> ::std::result::Result<(), ::ras_channel_core::RefusalReason> {
                    match #matched { #(#admissions)* }
                }

                fn refuse(
                    refusal: ::ras_channel_core::Refusal,
                ) -> ::std::option::Option<Self::Outgoing> {
                    #refuse
                }

                async fn recheck(
                    &self,
                    caller: &::ras_channel_core::auth::Caller,
                ) -> ::std::result::Result<
                    ::ras_channel_core::auth::Caller,
                    ::ras_channel_core::CloseReason,
                > {
                    let checked = self.session.identify_again(caller).await?;
                    {
                        let caller = &checked;
                        #identify
                        #tenant
                        #access
                    }
                    ::std::result::Result::Ok(checked)
                }
            }
        }
    }

    /// The checks of one message: its permission, its tenant, its resource.
    fn admit(&self, message: &Message) -> TokenStream {
        let operation = format!("{} {}", self.operation, message.name.unraw());
        let permission = match &message.auth {
            Auth::Unauthorized | Auth::Optional => quote! {},
            Auth::Permissions(groups) => {
                let groups = permission_groups(groups);
                quote! {
                    static GROUPS: ::std::sync::LazyLock<
                        ::std::vec::Vec<::std::vec::Vec<::std::string::String>>,
                    > = ::std::sync::LazyLock::new(|| #groups);
                    self.session.permit(#operation, caller, &GROUPS)?;
                }
            }
        };
        let identify = bind_user(
            &message.auth,
            &quote! {
                return ::std::result::Result::Err(::ras_channel_core::RefusalReason::Forbidden)
            },
        );
        let Checks { tenant, access, .. } = self.service.access.enforce(
            self.channel.message_guard(message),
            Enforcement {
                runtime: &runtime(),
                service: quote! { self.service },
                operation: &operation,
                caller: caller_expression(&message.auth),
                parameter: &|name| {
                    if name == "message" {
                        quote! { #name }
                    } else {
                        quote! { self.path.#name }
                    }
                },
                request: None,
                deny: &|error| {
                    quote! {
                        return ::std::result::Result::Err(
                            ::ras_channel_core::RefusalReason::from(&#error),
                        );
                    }
                },
            },
        );
        // `access: channel` relies on the check that opened the connection and that repeats.
        let access = match &message.access {
            MessageAccess::Channel(_) => quote! {},
            MessageAccess::Own(_) => access,
        };
        quote! {
            #permission
            #identify
            #tenant
            #access
            ::std::result::Result::Ok(())
        }
    }
}

/// Where the generated code reaches the items of `ras-auth-core`.
fn runtime() -> TokenStream {
    quote! { ::ras_channel_core::auth }
}

/// Binds `user` for an operation that needs one. `otherwise` leaves the function.
fn bind_user(auth: &Auth, otherwise: &TokenStream) -> TokenStream {
    match auth {
        Auth::Unauthorized | Auth::Optional => quote! {},
        Auth::Permissions(_) => quote! {
            let ::std::option::Option::Some(user) = caller.authenticated() else { #otherwise };
        },
    }
}

/// What the checks get as the caller, where `caller` is a `&Caller` and `bind_user` ran.
fn caller_expression(auth: &Auth) -> TokenStream {
    match auth {
        Auth::Unauthorized | Auth::Optional => quote! { caller },
        Auth::Permissions(_) => quote! { user },
    }
}

fn permission_groups(groups: &[Vec<String>]) -> TokenStream {
    let groups = groups.iter().map(|group| {
        quote! { ::std::vec![#(::std::string::String::from(#group)),*] }
    });
    quote! { ::std::vec![#(#groups),*] }
}
