//! The permission manifest of a service, and the constants next to it.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use std::collections::{BTreeMap, BTreeSet};
use syn::Ident;

/// One operation of a permission manifest.
pub struct ManifestEntry<'a> {
    /// The stable identifier within the service.
    pub id: String,
    /// The name in the service definition.
    pub name: String,
    /// What the constant for the requirement is named after.
    pub constant: String,
    /// A `ras_permission_manifest::OperationKind`.
    pub kind: TokenStream,
    /// A `ras_permission_manifest::WireTarget`.
    pub wire: TokenStream,
    /// Who can call the operation.
    pub auth: ManifestAuth<'a>,
    /// What [`AccessRules::manifest_fields`](crate::AccessRules::manifest_fields) gives.
    pub guard: TokenStream,
    /// The API version, when the operation has one.
    pub version: Option<String>,
    /// The `id` of the operation that this one is an older version of.
    pub canonical: Option<String>,
}

/// The auth requirement of a manifest entry.
#[derive(Clone, Copy)]
pub enum ManifestAuth<'a> {
    /// `UNAUTHORIZED`.
    Public,
    /// `OPTIONAL_AUTH`.
    Optional,
    /// `WITH_PERMISSIONS`, with its permission groups.
    Permissions(&'a [Vec<String>]),
}

impl<'a> ManifestAuth<'a> {
    /// The groups that matter. As `ras-auth-core` enforces: only empty groups mean any
    /// authenticated caller, and an empty group next to others is ignored.
    fn groups(self) -> impl Iterator<Item = &'a Vec<String>> {
        let groups: &[Vec<String>] = match self {
            Self::Permissions(groups) => groups,
            Self::Public | Self::Optional => &[],
        };
        groups.iter().filter(|group| !group.is_empty())
    }

    fn info(self) -> TokenStream {
        let info = quote! { ras_permission_manifest::AuthRequirementInfo };
        match self {
            Self::Public => quote! { #info::Public },
            Self::Optional => quote! { #info::Optional },
            Self::Permissions(_) if self.groups().next().is_none() => {
                quote! { #info::Authenticated }
            }
            Self::Permissions(_) => {
                let groups = self.groups();
                quote! {
                    #info::Permissions {
                        any_of: ::std::vec![#(ras_permission_manifest::PermissionGroupInfo {
                            all_of: ::std::vec![#(#groups.to_string()),*],
                        }),*],
                    }
                }
            }
        }
    }

    /// The constant for a protected operation.
    fn requirement(self) -> Option<TokenStream> {
        let requirement = quote! { ras_permission_manifest::StaticPermissionRequirement };
        match self {
            Self::Public | Self::Optional => None,
            Self::Permissions(_) if self.groups().next().is_none() => {
                Some(quote! { #requirement::authenticated_only() })
            }
            Self::Permissions(_) => {
                let groups = self.groups();
                Some(quote! { #requirement::new(&[#(&[#(#groups),*]),*]) })
            }
        }
    }
}

/// `generate_<service>_permission_manifest`, and the module `<service>_permissions` with a
/// constant for each permission and each protected operation.
///
/// `transport` is a variant of `ras_permission_manifest::TransportKind`.
pub fn permission_manifest(
    service: &Ident,
    transport: &Ident,
    entries: &[ManifestEntry<'_>],
) -> TokenStream {
    let service_name = service.to_string();
    let lower = service_name.to_lowercase();
    let manifest = format_ident!("generate_{lower}_permission_manifest");
    let module = format_ident!("{lower}_permissions");

    let permissions: BTreeSet<&str> = entries
        .iter()
        .flat_map(|entry| entry.auth.groups().flatten())
        .map(String::as_str)
        .collect();
    let permissions = constants(permissions.iter().copied());
    let permissions = permissions.iter().map(|(permission, constant)| {
        quote! {
            pub const #constant: ras_permission_manifest::PermissionRef =
                ras_permission_manifest::PermissionRef::new(#permission);
        }
    });

    let protected = || {
        entries.iter().filter_map(|entry| {
            let requirement = entry.auth.requirement()?;
            Some((entry.constant.as_str(), requirement))
        })
    };
    let names = constants(protected().map(|(name, _)| name));
    let requirements = protected().map(|(name, requirement)| {
        let constant = &names[name];
        quote! {
            pub const #constant: ras_permission_manifest::StaticPermissionRequirement = #requirement;
        }
    });

    let operations = entries.iter().map(|entry| {
        let ManifestEntry {
            id,
            name,
            kind,
            wire,
            guard,
            ..
        } = entry;
        let auth = entry.auth.info();
        let version = optional_string(entry.version.as_deref());
        let canonical = optional_string(entry.canonical.as_deref());
        quote! {
            ras_permission_manifest::OperationPermissions {
                operation_id: #id.to_string(),
                operation_name: #name.to_string(),
                kind: ras_permission_manifest::OperationKind::#kind,
                wire: ras_permission_manifest::WireTarget::#wire,
                auth: #auth,
                #guard
                version: #version,
                canonical_operation_id: #canonical,
            }
        }
    });

    quote! {
        /// What each operation of the service requires.
        pub fn #manifest() -> ras_permission_manifest::ServicePermissions {
            ras_permission_manifest::ServicePermissions {
                service_name: #service_name.to_string(),
                transport: ras_permission_manifest::TransportKind::#transport,
                operations: ::std::vec![#(#operations),*],
            }
        }

        /// The permissions of the service, as constants.
        pub mod #module {
            #(#permissions)*

            /// What each protected operation requires.
            pub mod operations {
                #(#requirements)*
            }
        }
    }
}

fn optional_string(value: Option<&str>) -> TokenStream {
    match value {
        Some(value) => quote! { ::std::option::Option::Some(#value.to_string()) },
        None => quote! { ::std::option::Option::None },
    }
}

/// A constant name for each value. Values that would get the same name get a suffix that depends
/// on the value only, so that adding another one does not rename them.
fn constants<'a>(values: impl IntoIterator<Item = &'a str>) -> BTreeMap<&'a str, Ident> {
    let mut by_name: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for value in values {
        by_name
            .entry(constant_name(value))
            .or_default()
            .insert(value);
    }
    let mut constants = BTreeMap::new();
    for (name, values) in by_name {
        let collides = values.len() > 1;
        for value in values {
            let constant = if collides {
                format_ident!("{name}_{}", hash(value))
            } else {
                format_ident!("{name}")
            };
            constants.insert(value, constant);
        }
    }
    constants
}

fn constant_name(value: &str) -> String {
    let words: Vec<String> = value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    let name = words.join("_");
    if name.is_empty() {
        "PERMISSION".to_string()
    } else if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("PERMISSION_{name}")
    } else {
        name
    }
}

/// FNV-1a, which stays the same between compiler versions.
fn hash(value: &str) -> String {
    let hash = value.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{:08X}", hash as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_constant_name_that_two_values_share_gets_a_stable_suffix() {
        let names = |values: &[&'static str]| {
            let constants = constants(values.iter().copied());
            constants.values().map(Ident::to_string).collect::<Vec<_>>()
        };
        assert_eq!(names(&["user:read"]), ["USER_READ"]);
        assert_eq!(names(&["2fa", "::"]), ["PERMISSION_2FA", "PERMISSION"][..]);
        let both = names(&["user:read", "user.read"]);
        assert_ne!(both[0], both[1]);
        assert!(both.iter().all(|name| name.starts_with("USER_READ_")));
        assert_eq!(both, names(&["user.read", "user:read", "user:write"])[..2]);
    }

    #[test]
    fn an_empty_group_next_to_others_does_not_weaken_the_requirement() {
        let groups = |groups: &[&[&str]]| -> Vec<Vec<String>> {
            let group = |group: &&[&str]| group.iter().map(|name| name.to_string()).collect();
            groups.iter().map(group).collect()
        };
        let info = |groups: &[Vec<String>]| {
            let auth = ManifestAuth::Permissions(groups);
            (
                auth.info().to_string(),
                auth.requirement().unwrap().to_string(),
            )
        };
        assert_eq!(
            info(&groups(&[&["a", "b"], &[]])),
            info(&groups(&[&["a", "b"]]))
        );
        let (any, constant) = info(&groups(&[&[], &[]]));
        assert!(any.ends_with("Authenticated"));
        assert!(constant.contains("authenticated_only"));
        assert!(ManifestAuth::Public.requirement().is_none());
        assert!(ManifestAuth::Optional.requirement().is_none());
    }
}
