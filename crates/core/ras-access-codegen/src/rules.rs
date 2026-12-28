//! Validation of the access syntax against a service's operations.

use crate::syntax::{Access, Check, Resource, Resources, Source};
use syn::{Error, Ident, Result};

/// Who can call an operation, from its auth requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerKind {
    /// `UNAUTHORIZED`: the server reads no credential.
    Unidentified,
    /// `OPTIONAL_AUTH`: the caller may be anonymous.
    Optional,
    /// `WITH_PERMISSIONS`: the caller is authenticated.
    Authenticated,
}

/// What an operation's `access` clause may take key values from.
#[derive(Debug)]
pub enum Inputs<'a> {
    /// These named parameters, all decoded before the body is read.
    Parameters(Vec<&'a Ident>),
    /// The decoded request value and its fields. The compiler checks the field names.
    Request,
}

/// The parts of an operation that the access rules depend on.
#[derive(Debug)]
pub struct Operation<'a> {
    /// The handler name. Diagnostics about a missing clause point here.
    pub name: &'a Ident,
    /// Who can call the operation.
    pub caller: CallerKind,
    /// What the clause may refer to.
    pub inputs: Inputs<'a>,
    /// The `access` clause, if the operation has one.
    pub access: Option<&'a Access>,
}

/// The validated access rules of one service.
///
/// Holding one means that every operation that identifies its caller states how access is
/// decided, and that every `resource.action(keys)` clause names a declared resource and action and
/// gives each key exactly once. A service without `resources` has empty rules.
#[derive(Debug)]
pub struct AccessRules {
    pub(crate) service: Ident,
    pub(crate) resources: Vec<GuardedResource>,
}

/// A resource, and whether an anonymous caller can reach its check.
#[derive(Debug)]
pub(crate) struct GuardedResource {
    pub(crate) resource: Resource,
    pub(crate) allows_anonymous: bool,
}

impl AccessRules {
    /// Checks `resources` and the `access` clauses of all `operations` against each other.
    ///
    /// # Errors
    ///
    /// Returns every violation at once, combined into one error.
    pub fn new<'a>(
        service: &Ident,
        resources: Option<Resources>,
        operations: impl IntoIterator<Item = Operation<'a>>,
    ) -> Result<Self> {
        let declared = resources.is_some();
        let mut resources: Vec<GuardedResource> = resources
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
            .filter_map(|operation| check_operation(&operation, declared, &mut resources).err())
            .reduce(|mut all, error| {
                all.combine(error);
                all
            });
        match errors {
            Some(errors) => Err(errors),
            None => Ok(Self {
                service: service.clone(),
                resources,
            }),
        }
    }

    pub(crate) fn guarded(&self, check: &Check) -> &GuardedResource {
        self.resources
            .iter()
            .find(|guarded| guarded.resource.name == check.resource)
            .expect("AccessRules::new accepts only declared resources")
    }
}

fn check_operation(
    operation: &Operation<'_>,
    declared: bool,
    resources: &mut [GuardedResource],
) -> Result<()> {
    let Some(access) = operation.access else {
        if declared && operation.caller != CallerKind::Unidentified {
            return Err(Error::new(
                operation.name.span(),
                format!(
                    "`{}` does not say how access to the resource is decided. This service \
                     declares `resources`, so every operation that identifies its caller needs \
                     an `access` option: `access: resource.action(keys)` to have the server check \
                     before the handler runs, `access: in_handler` when the handler decides, or \
                     `access: permission_only` when the permission is enough for every resource",
                    operation.name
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
    if operation.caller == CallerKind::Unidentified {
        return Err(Error::new(
            access.span(),
            "an UNAUTHORIZED operation has no caller whose access could be checked; use \
             OPTIONAL_AUTH or WITH_PERMISSIONS, or remove `access`",
        ));
    }

    match access {
        Access::InHandler(_) => Ok(()),
        Access::PermissionOnly(word) if operation.caller == CallerKind::Optional => {
            Err(Error::new(
                word.span(),
                "an OPTIONAL_AUTH operation requires no permission, so `permission_only` would \
                 let anyone in; use `resource.action(keys)` or `in_handler`",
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
            guarded.allows_anonymous |= operation.caller == CallerKind::Optional;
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
    let Inputs::Parameters(parameters) = inputs else {
        return Ok(());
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
