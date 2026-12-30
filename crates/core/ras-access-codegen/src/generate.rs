//! Code generated from validated access rules.
//!
//! Generated code names runtime items through `runtime`, a path at which the items of
//! `ras-auth-core` are reachable from the invoking crate.

use crate::{
    rules::{AccessRules, CallerKind, Guard, GuardedResource},
    syntax::{Access, Check, Source},
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Ident, ext::IdentExt};

/// How the generated service trait declares async methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookStyle {
    /// `async fn`, in a trait with the `async_trait` attribute.
    AsyncTrait,
    /// `fn(...) -> impl Future + Send`.
    ReturnsFuture,
}

/// What a transport supplies to run the checks inside its generated handler.
pub struct Enforcement<'a> {
    /// Path to the items of `ras-auth-core`.
    pub runtime: &'a TokenStream,
    /// Expression for the service implementation.
    pub service: TokenStream,
    /// Name of the operation in logs.
    pub operation: &'a str,
    /// Expression for the caller: a `&AuthenticatedUser` for `WITH_PERMISSIONS` and a `&Caller`
    /// for `OPTIONAL_AUTH`. Not used for `UNAUTHORIZED`.
    pub caller: TokenStream,
    /// Turns a parameter name into a place expression. For a transport with
    /// [`Inputs::Request`](crate::Inputs::Request) it is called with the first field of a path.
    pub parameter: &'a dyn Fn(&Ident) -> TokenStream,
    /// Place expression for the whole request value, when the transport has one.
    pub request: Option<TokenStream>,
    /// Diverging statement that sends the denial, given the name of the `AccessError`.
    pub deny: &'a dyn Fn(&Ident) -> TokenStream,
}

/// The generated checks of one operation. Each statement is empty when there is nothing to check.
pub struct Checks {
    /// Settles the tenant. It needs only the caller, so it goes before the request is decoded.
    pub tenant: TokenStream,
    /// Asks the service about the resource. It goes after `tenant` and where the keys are bound.
    pub access: TokenStream,
    /// The handler arguments the statements bind: the tenant, then the resource.
    pub arguments: TokenStream,
}

impl AccessRules {
    /// The action enum and the key struct of every resource.
    pub fn definitions(&self) -> TokenStream {
        let items = self.resources.iter().map(|GuardedResource { resource, .. }| {
            let action_type = self.action_type(&resource.name);
            let key_type = self.key_type(&resource.name);
            let variants = resource.actions.iter().map(upper_camel);
            let names = resource.keys.iter().map(|key| &key.name);
            let types = resource.keys.iter().map(|key| &key.ty);
            let action_doc = format!(
                "What a caller asks to do with a `{}`. Matching it without a wildcard arm makes \
                 an action added to the service definition a compile error in the policy.",
                resource.name.unraw()
            );
            let key_doc = format!("Identifies one `{}`.", resource.name.unraw());
            quote! {
                #[doc = #action_doc]
                #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
                pub enum #action_type { #(#variants),* }

                #[doc = #key_doc]
                #[derive(Clone, Copy)]
                #[allow(private_interfaces)]
                pub struct #key_type<'a> { #(pub #names: &'a #types),* }
            }
        });
        quote! { #(#items)* }
    }

    /// The associated type and the `authorize_<resource>` method of every resource, for the
    /// service trait. Neither has a default, so a service cannot be built without its checks.
    pub fn trait_items(&self, runtime: &TokenStream, style: HookStyle) -> TokenStream {
        let items = self.resources.iter().map(|guarded| {
            let resource = &guarded.resource;
            let docs = &resource.docs;
            let associated = upper_camel(&resource.name);
            let hook = hook_name(&resource.name);
            let action_type = self.action_type(&resource.name);
            let key_type = self.key_type(&resource.name);
            let (tenant, owned) = if self.tenancy {
                (
                    quote! { tenant: &#runtime::TenantId, },
                    quote! { + #runtime::TenantOwned },
                )
            } else {
                (quote! {}, quote! {})
            };
            let (caller, caller_note) = if guarded.allows_anonymous {
                (
                    quote! { caller: &#runtime::Caller },
                    "`caller` may be anonymous: an `OPTIONAL_AUTH` operation uses this resource.",
                )
            } else {
                (
                    quote! { user: &#runtime::AuthenticatedUser },
                    "The caller is authenticated and holds the permission of the operation.",
                )
            };
            let result = quote! { #runtime::AccessResult<Self::#associated> };
            let args = quote! { &self, #caller, #tenant action: #action_type, key: #key_type<'_> };
            let signature = match style {
                HookStyle::AsyncTrait => quote! { async fn #hook(#args) -> #result; },
                HookStyle::ReturnsFuture => quote! {
                    fn #hook(#args) -> impl ::std::future::Future<Output = #result> + Send;
                },
            };
            let tenant_note = self.tenancy.then(|| {
                quote! {
                    ///
                    /// The two must not tell whether another tenant has the resource, so return
                    /// `Forbidden` only for one that belongs to `tenant`.
                }
            });
            let name = resource.name.unraw();
            let type_doc = format!(
                "The loaded `{name}` that `{hook}` returns and the handler receives, such as a \
                 database row."
            );
            let summary = format!(
                "Decides whether the caller may perform `action` on the `{name}` with this `key`, \
                 and loads it."
            );
            quote! {
                #[doc = #type_doc]
                type #associated: Send #owned;

                #(#docs)*
                #[doc = ""]
                #[doc = #summary]
                #[doc = ""]
                #[doc = #caller_note]
                ///
                /// The generated server calls this before the handler, and the handler runs only
                /// when it returns `Ok`. Return `AccessError::NotFound` when the caller may not
                /// know that the resource exists, and `AccessError::Forbidden` when they may see
                /// it but not perform `action`.
                #tenant_note
                #signature
            }
        });
        quote! { #(#items)* }
    }

    /// The handler parameters for the tenant and the resource, in that order. Empty for what the
    /// operation does not have.
    pub fn handler_parameters(&self, runtime: &TokenStream, guard: Guard<'_>) -> TokenStream {
        let tenant = self
            .requires_tenant(guard)
            .then(|| quote! { tenant: &#runtime::TenantId, });
        let resource = match &guard.options.access {
            Some(Access::Check(check)) => {
                let associated = upper_camel(&check.resource);
                Some(quote! { resource: Self::#associated, })
            }
            _ => None,
        };
        quote! { #tenant #resource }
    }

    /// The checks that run before the handler of an operation.
    pub fn enforce(&self, guard: Guard<'_>, with: Enforcement<'_>) -> Checks {
        let tenant = self.enforce_tenant(guard, &with);
        let tenant_argument = self
            .requires_tenant(guard)
            .then(|| quote! { __ras_tenant, });
        let (access, resource_argument) = match &guard.options.access {
            Some(Access::Check(check)) => (
                self.enforce_access(check, guard, with),
                Some(quote! { __ras_resource, }),
            ),
            _ => (quote! {}, None),
        };
        Checks {
            tenant,
            access,
            arguments: quote! { #tenant_argument #resource_argument },
        }
    }

    /// Requires a tenant, or refuses one where the operation requires a permission: a permission
    /// granted in a tenant says nothing about an operation that is not limited to it.
    fn enforce_tenant(&self, guard: Guard<'_>, with: &Enforcement<'_>) -> TokenStream {
        let (runtime, operation, user) = (with.runtime, with.operation, &with.caller);
        let (binding, check) = if self.requires_tenant(guard) {
            (quote! { let __ras_tenant = }, quote! { require_tenant })
        } else if guard.caller == (CallerKind::Authenticated { permission: true }) {
            (quote! {}, quote! { refuse_tenant })
        } else {
            return quote! {};
        };
        let error = format_ident!("__ras_access_error");
        let deny = (with.deny)(&error);
        quote! {
            #binding match #runtime::#check(#operation, #user) {
                ::std::result::Result::Ok(tenant) => tenant,
                ::std::result::Result::Err(#error) => { #deny }
            };
        }
    }

    fn enforce_access(
        &self,
        check: &Check,
        guard: Guard<'_>,
        with: Enforcement<'_>,
    ) -> TokenStream {
        let Enforcement {
            runtime,
            service,
            operation,
            caller,
            parameter,
            request,
            deny,
        } = with;

        let guarded = self.guarded(check);
        let hook = hook_name(&check.resource);
        let action_type = self.action_type(&check.resource);
        let action = upper_camel(&check.action);
        let key_type = self.key_type(&check.resource);
        let keys = check.bindings.iter().map(|binding| {
            let key = &binding.key;
            let value = match &binding.source {
                Source::Request(_) => request
                    .clone()
                    .expect("AccessRules::new accepts `self` only for request values"),
                Source::Path(path) => {
                    let root = parameter(&path[0]);
                    let fields = &path[1..];
                    quote! { #root #(.#fields)* }
                }
            };
            quote! { #key: &#value }
        });
        let user = match guard.caller {
            CallerKind::Authenticated { .. } => quote! { ::std::option::Option::Some(#caller) },
            CallerKind::Optional | CallerKind::Unidentified => {
                quote! { (#caller).authenticated() }
            }
        };
        let caller = match guard.caller {
            CallerKind::Authenticated { .. } if guarded.allows_anonymous => quote! {
                &#runtime::Caller::Authenticated(#runtime::AuthenticatedUser::clone(#caller))
            },
            _ => caller,
        };
        let (tenant, confirm) = if self.tenancy {
            (
                quote! { __ras_tenant, },
                quote! { .and_then(|resource| #runtime::confirm_tenant(resource, __ras_tenant)) },
            )
        } else {
            (quote! {}, quote! {})
        };
        let (resource_name, action_name) = check.names();
        let error = format_ident!("__ras_access_error");
        let deny = deny(&error);

        quote! {
            let __ras_resource = match #service
                .#hook(#caller, #tenant #action_type::#action, #key_type { #(#keys),* })
                .await
                #confirm
            {
                ::std::result::Result::Ok(resource) => resource,
                ::std::result::Result::Err(#error) => {
                    #runtime::log_access_denied(
                        #operation, #resource_name, #action_name, #user, &#error,
                    );
                    #deny
                }
            };
        }
    }

    /// The `access` and `tenant` fields of a `ras_permission_manifest::OperationPermissions`.
    pub fn manifest_fields(&self, guard: Guard<'_>) -> TokenStream {
        let info = quote! { ras_permission_manifest::AccessInfo };
        let access = match &guard.options.access {
            None => quote! { #info::Undeclared },
            Some(Access::InHandler(_)) => quote! { #info::InHandler },
            Some(Access::PermissionOnly(_)) => quote! { #info::PermissionOnly },
            Some(Access::Check(check)) => {
                let (resource, action) = check.names();
                quote! {
                    #info::Checked { resource: #resource.to_string(), action: #action.to_string() }
                }
            }
        };
        self.manifest_guard(guard, access)
    }

    /// As [`manifest_fields`](Self::manifest_fields), for a message with `access: channel`.
    pub fn channel_manifest_fields(&self, guard: Guard<'_>) -> TokenStream {
        self.manifest_guard(
            guard,
            quote! { ras_permission_manifest::AccessInfo::Channel },
        )
    }

    fn manifest_guard(&self, guard: Guard<'_>, access: TokenStream) -> TokenStream {
        let tenant = if self.requires_tenant(guard) {
            quote! { Required }
        } else if guard.options.tenant_none.is_some() {
            quote! { Exempt }
        } else {
            quote! { Undeclared }
        };
        quote! { access: #access, tenant: ras_permission_manifest::TenantInfo::#tenant, }
    }

    /// An `Option<(&str, &str)>` with the resource and action the server checks, for an API
    /// document.
    ///
    /// An operation without a check gives `None` whatever its reason, so that a published document
    /// does not point out the operations that rely on their handler.
    pub fn spec_access(&self, guard: Guard<'_>) -> TokenStream {
        match &guard.options.access {
            Some(Access::Check(check)) => {
                let (resource, action) = check.names();
                quote! { ::std::option::Option::Some((#resource, #action)) }
            }
            _ => quote! { ::std::option::Option::None },
        }
    }

    fn action_type(&self, resource: &Ident) -> Ident {
        format_ident!("{}{}Action", self.service, upper_camel(resource))
    }

    fn key_type(&self, resource: &Ident) -> Ident {
        format_ident!("{}{}Key", self.service, upper_camel(resource))
    }
}

fn hook_name(resource: &Ident) -> Ident {
    format_ident!("authorize_{}", resource.unraw(), span = resource.span())
}

/// `task_list` as `TaskList`, at the same place in the source.
fn upper_camel(name: &Ident) -> Ident {
    let camel: String = name
        .unraw()
        .to_string()
        .split('_')
        .flat_map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .into_iter()
                .flat_map(char::to_uppercase)
                .chain(chars)
        })
        .collect();
    Ident::new(&camel, name.span())
}
