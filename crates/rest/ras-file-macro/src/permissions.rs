//! The permission manifest: an entry for each endpoint.

use crate::parser::{AuthRequirement, FileServiceDefinition, Operation};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use ras_access_codegen::{ManifestAuth, ManifestEntry, permission_manifest};

pub fn generate_permissions_code(definition: &FileServiceDefinition) -> TokenStream {
    let entries: Vec<_> = definition
        .endpoints
        .iter()
        .map(|endpoint| {
            let name = endpoint.name.to_string();
            let path = join_paths(&definition.base_path.value(), &endpoint.path.value());
            let (method, kind) = match endpoint.operation {
                Operation::Upload { .. } => ("POST", quote! { FileUpload }),
                Operation::Download { .. } => ("GET", quote! { FileDownload }),
            };
            ManifestEntry {
                id: format!("{}.{name}", definition.service_name),
                constant: name.clone(),
                name,
                kind,
                wire: quote! { File { method: #method.to_string(), path: #path.to_string() } },
                auth: auth(&endpoint.auth),
                guard: definition.access.manifest_fields(endpoint.guard()),
                version: None,
                canonical: None,
            }
        })
        .collect();
    permission_manifest(&definition.service_name, &format_ident!("File"), &entries)
}

fn join_paths(base_path: &str, path: &str) -> String {
    let base = base_path.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    match (base.is_empty(), path.is_empty()) {
        (true, true) => "/".to_string(),
        (true, false) => format!("/{path}"),
        (false, true) => base.to_string(),
        (false, false) => format!("{base}/{path}"),
    }
}

fn auth(auth: &AuthRequirement) -> ManifestAuth<'_> {
    match auth {
        AuthRequirement::Unauthorized => ManifestAuth::Public,
        AuthRequirement::OptionalAuth => ManifestAuth::Optional,
        AuthRequirement::WithPermissions(groups) => ManifestAuth::Permissions(groups),
    }
}
