//! The permission manifest: an entry for each method, and for each older version of it.

use crate::{AuthRequirement, ServiceDefinition};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use ras_access_codegen::{ManifestAuth, ManifestEntry, permission_manifest};

pub fn generate_permissions_code(service_def: &ServiceDefinition) -> TokenStream {
    let service = &service_def.service_name;
    let mut entries = Vec::new();
    for method in &service_def.methods {
        let name = method.name.to_string();
        let entry = |id, constant, wire_name: &str| ManifestEntry {
            id,
            name: name.clone(),
            constant,
            kind: quote! { JsonRpcMethod },
            wire: quote! { JsonRpc { method: #wire_name.to_string() } },
            auth: auth(&method.auth),
            guard: service_def.access.manifest_fields(method.guard()),
            version: method.version.clone(),
            canonical: None,
        };
        let canonical = format!("{service}.{name}");
        let wire_name = method.wire_name.as_deref().unwrap_or(&name);
        entries.push(entry(canonical.clone(), name.clone(), wire_name));
        for old in &method.versions {
            let version = &old.version;
            entries.push(ManifestEntry {
                version: Some(version.clone()),
                canonical: Some(canonical.clone()),
                ..entry(
                    format!("{canonical}@{version}"),
                    format!("{name}_{version}"),
                    &old.wire_name,
                )
            });
        }
    }
    permission_manifest(service, &format_ident!("JsonRpc"), &entries)
}

fn auth(auth: &AuthRequirement) -> ManifestAuth<'_> {
    match auth {
        AuthRequirement::Unauthorized => ManifestAuth::Public,
        AuthRequirement::OptionalAuth => ManifestAuth::Optional,
        AuthRequirement::WithPermissions(groups) => ManifestAuth::Permissions(groups),
    }
}
