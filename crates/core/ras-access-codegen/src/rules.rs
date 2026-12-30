//! Validation of the access syntax against a service's operations.

use crate::syntax::{Access, Check, Declarations, GuardOptions, Resource, Source};
use syn::{Error, Ident, Result};

/// Who can call an operation, from its auth requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerKind {
    /// `UNAUTHORIZED`: the server reads no credential.
    Unidentified,
    /// `OPTIONAL_AUTH`: the caller may be anonymous.
    Optional,
    /// `WITH_PERMISSIONS`: the caller is authenticated.
    Authenticated {
        /// Whether the operation requires a permission. False for `WITH_PERMISSIONS([])`.
        permission: bool,
    },
}

impl CallerKind {
    /// The kind of caller that `WITH_PERMISSIONS` with these groups lets through.
    pub fn with_permissions(groups: &[Vec<String>]) -> Self {
        Self::Authenticated {
            permission: groups.iter().any(|group| !group.is_empty()),
        }
    }
}

/// How an operation is guarded: who can call it, and its `access` and `tenant` options.
#[derive(Debug, Clone, Copy)]
pub struct Guard<'a> {
    /// Who can call the operation.
    pub caller: CallerKind,
    /// The options of the operation.
    pub options: &'a GuardOptions,
}

/// What an operation's `access` clause may take key values from.
#[derive(Debug)]
pub enum Inputs<'a> {
    /// These named parameters, all decoded before the body is read.
    Parameters(Vec<&'a Ident>),
    /// The decoded request value and its fields. The compiler checks the field names.
    Request,
    /// These named parameters of a channel, and the fields of one of its messages as
    /// `message.field`.
    Message(Vec<&'a Ident>),
}

/// The parts of an operation that the access rules depend on.
#[derive(Debug)]
pub struct Operation<'a> {
    /// The handler name. Diagnostics about a missing clause point here.
    pub name: &'a Ident,
    /// What the `access` clause may refer to.
    pub inputs: Inputs<'a>,
    /// How the operation is guarded.
    pub guard: Guard<'a>,
}

/// The validated access rules of one service.
///
/// Holding one means that every operation that identifies its caller states how access is
/// decided, and that every `resource.action(keys)` clause names a declared resource and action and
/// gives each key exactly once. In a service with `tenancy`, it also means that every such
/// operation needs a tenant unless it says `tenant: none`, and that no check runs without one.
/// A service without `resources` and `tenancy` has empty rules.
#[derive(Debug)]
pub struct AccessRules {
    pub(crate) service: Ident,
    pub(crate) tenancy: bool,
    pub(crate) resources: Vec<GuardedResource>,
}

/// A resource, and whether an anonymous caller can reach its check.
#[derive(Debug)]
pub(crate) struct GuardedResource {
    pub(crate) resource: Resource,
    pub(crate) allows_anonymous: bool,
}

impl AccessRules {
    /// Checks the `declarations` and the options of all `operations` against each other.
    ///
    /// # Errors
    ///
    /// Returns every violation at once, combined into one error.
    pub fn new<'a>(
        service: &Ident,
        declarations: Declarations,
        operations: impl IntoIterator<Item = Operation<'a>>,
    ) -> Result<Self> {
        let tenancy = declarations.tenancy.is_some();
        let declared = declarations.resources.is_some();
        let mut resources: Vec<GuardedResource> = declarations
            .resources
            .map(|resources| resources.list)
            .unwrap_or_default()
            .into_iter()
            .map(|resource| GuardedResource {
                resource,
                allows_anonymous: false,
            })
            .collect();

        let errors = operations
            .into_iter()
            .flat_map(|operation| {
                [
                    check_tenant(&operation, tenancy),
                    check_access(&operation, declared, &mut resources),
                ]
            })
            .filter_map(Result::err)
            .reduce(|mut all, error| {
                all.combine(error);
                all
            });
        match errors {
            Some(errors) => Err(errors),
            None => Ok(Self {
                service: service.clone(),
                tenancy,
                resources,
            }),
        }
    }

    /// Whether the service definition says `tenancy: required`.
    pub fn has_tenancy(&self) -> bool {
        self.tenancy
    }

    /// Whether the operation runs only for a session with a tenant.
    pub fn requires_tenant(&self, guard: Guard<'_>) -> bool {
        self.tenancy
            && guard.caller != CallerKind::Unidentified
            && guard.options.tenant_none.is_none()
    }

    pub(crate) fn guarded(&self, check: &Check) -> &GuardedResource {
        self.resources
            .iter()
            .find(|guarded| guarded.resource.name == check.resource)
            .expect("AccessRules::new accepts only declared resources")
    }
}

fn check_tenant(operation: &Operation<'_>, tenancy: bool) -> Result<()> {
    let Guard { caller, options } = operation.guard;
    let Some(none) = &options.tenant_none else {
        if tenancy && caller == CallerKind::Optional {
            return Err(Error::new(
                operation.name.span(),
                format!(
                    "`{}` is OPTIONAL_AUTH, and an anonymous caller has no tenant. Add \
                     `tenant: none` to serve callers without one, or use WITH_PERMISSIONS",
                    operation.name
                ),
            ));
        }
        return Ok(());
    };
    if !tenancy {
        return Err(Error::new(
            none.span(),
            "`tenant` needs `tenancy: required` in the service definition",
        ));
    }
    if caller == CallerKind::Unidentified {
        return Err(Error::new(
            none.span(),
            "an UNAUTHORIZED operation never has a tenant; remove `tenant`",
        ));
    }
    if let Some(Access::Check(check)) = &options.access {
        return Err(Error::new(
            check.resource.span(),
            "a resource belongs to a tenant, so an operation with `tenant: none` cannot check one; \
             remove `tenant: none`, or use `access: in_handler`",
        ));
    }
    Ok(())
}

fn check_access(
    operation: &Operation<'_>,
    declared: bool,
    resources: &mut [GuardedResource],
) -> Result<()> {
    let Guard { caller, options } = operation.guard;
    let Some(access) = &options.access else {
        if declared && caller != CallerKind::Unidentified {
            return Err(Error::new(
                operation.name.span(),
                format!(
                    "`{}` does not say how access to the resource is decided. This service \
                     declares `resources`, so every operation that identifies its caller needs \
                     an `access` option: `access: resource.action(keys)` to have the server check \
                     before the handler runs, `access: in_handler` when the handler decides, \
                     {}or `access: permission_only` when the permission is enough for every \
                     resource",
                    operation.name,
                    match operation.inputs {
                        Inputs::Message(_) =>
                            "`access: channel` when the check of the channel is enough, ",
                        Inputs::Parameters(_) | Inputs::Request => "",
                    }
                ),
            ));
        }
        return Ok(());
    };

    if !declared {
        return Err(Error::new(
            access.span(),
            "`access` needs a `resources: { ... }` block in the service definition",
        ));
    }
    if caller == CallerKind::Unidentified {
        return Err(Error::new(
            access.span(),
            "an UNAUTHORIZED operation has no caller whose access could be checked; use \
             OPTIONAL_AUTH or WITH_PERMISSIONS, or remove `access`",
        ));
    }

    match access {
        Access::InHandler(_) => Ok(()),
        Access::PermissionOnly(word) if caller == CallerKind::Optional => Err(Error::new(
            word.span(),
            "an OPTIONAL_AUTH operation requires no permission, so `permission_only` would \
                 let anyone in; use `resource.action(keys)` or `in_handler`",
        )),
        Access::PermissionOnly(word)
            if caller == CallerKind::Authenticated { permission: false } =>
        {
            Err(Error::new(
                word.span(),
                "WITH_PERMISSIONS([]) requires no permission, so `permission_only` would let every \
                 signed-in caller in; use `resource.action(keys)` or `in_handler`",
            ))
        }
        Access::PermissionOnly(_) => Ok(()),
        Access::Check(check) => {
            let Some(guarded) = resources
                .iter_mut()
                .find(|guarded| guarded.resource.name == check.resource)
            else {
                return Err(Error::new(
                    check.resource.span(),
                    format!(
                        "resource `{}` is not declared in `resources`",
                        check.resource
                    ),
                ));
            };
            check_clause(check, &guarded.resource, &operation.inputs)?;
            guarded.allows_anonymous |= caller == CallerKind::Optional;
            Ok(())
        }
    }
}

fn check_clause(check: &Check, resource: &Resource, inputs: &Inputs<'_>) -> Result<()> {
    if !resource.actions.contains(&check.action) {
        return Err(Error::new(
            check.action.span(),
            format!(
                "resource `{}` has no action `{}`; it declares {}",
                resource.name,
                check.action,
                name_list(&resource.actions)
            ),
        ));
    }

    for binding in &check.bindings {
        if !resource.keys.iter().any(|key| key.name == binding.key) {
            return Err(Error::new(
                binding.key.span(),
                format!(
                    "resource `{}` has no key `{}`; it declares {}",
                    resource.name,
                    binding.key,
                    name_list(resource.keys.iter().map(|key| &key.name))
                ),
            ));
        }
        check_source(&binding.source, inputs)?;
    }

    let missing: Vec<&Ident> = resource
        .keys
        .iter()
        .map(|key| &key.name)
        .filter(|name| !check.bindings.iter().any(|binding| binding.key == **name))
        .collect();
    if !missing.is_empty() {
        return Err(Error::new(
            check.resource.span(),
            format!(
                "`{}.{}` does not give the key {}",
                check.resource,
                check.action,
                name_list(missing)
            ),
        ));
    }
    Ok(())
}

fn check_source(source: &Source, inputs: &Inputs<'_>) -> Result<()> {
    let parameters = match inputs {
        Inputs::Request => return Ok(()),
        Inputs::Parameters(parameters) => parameters,
        Inputs::Message(parameters) => {
            return match source {
                Source::Path(path) if path[0] == "message" => Ok(()),
                Source::Path(path) if path.len() == 1 && parameters.contains(&&path[0]) => Ok(()),
                Source::Path(path) => Err(Error::new(
                    path[0].span(),
                    "a key must come from a parameter of the channel, or from the message as \
                     `message.field`",
                )),
                Source::Request(span) => {
                    Err(Error::new(*span, "write `message` for the message itself"))
                }
            };
        }
    };
    match source {
        Source::Path(path) if path.len() == 1 && parameters.contains(&&path[0]) => Ok(()),
        Source::Path(path) => Err(Error::new(
            path[0].span(),
            format!(
                "a key must come from a parameter of this endpoint, which has {}; the body is \
                 not read until access is granted",
                if parameters.is_empty() {
                    "none".to_string()
                } else {
                    name_list(parameters.iter().copied())
                }
            ),
        )),
        Source::Request(span) => Err(Error::new(
            *span,
            "`self` refers to the request value of a JSON-RPC method; here a key must come from \
             a parameter of this endpoint",
        )),
    }
}

fn name_list<'a>(names: impl IntoIterator<Item = &'a Ident>) -> String {
    names
        .into_iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}
