//! The permission manifest: an entry for each endpoint, and for each older version of it.

use crate::{AuthRequirement, HttpMethod, ServiceDefinition};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use ras_access_codegen::{ManifestAuth, ManifestEntry, permission_manifest};

pub fn generate_permissions_code(service_def: &ServiceDefinition) -> TokenStream {
    let service = &service_def.service_name;
    let mut entries = Vec::new();
    for endpoint in &service_def.endpoints {
        let method = endpoint.method.as_str();
        let entry = |id, name, constant, path: &str| {
            let path = join_paths(&service_def.base_path, path);
            ManifestEntry {
                id,
                name,
                constant,
                kind: quote! { RestEndpoint },
                wire: quote! { Rest { method: #method.to_string(), path: #path.to_string() } },
                auth: auth(&endpoint.auth),
                guard: service_def.access.manifest_fields(endpoint.guard()),
                version: endpoint.version.clone(),
                canonical: None,
            }
        };
        let name = endpoint.handler_name.to_string();
        let canonical = format!("{service}.{name}");
        entries.push(entry(canonical.clone(), name.clone(), name, &endpoint.path));
        for old in &endpoint.versions {
            let version = &old.version;
            let name = handler_name_for_path(&endpoint.method, &old.path);
            entries.push(ManifestEntry {
                version: Some(version.clone()),
                canonical: Some(canonical.clone()),
                ..entry(
                    format!("{service}.{name}@{version}"),
                    name.clone(),
                    format!("{name}_{version}"),
                    &old.path,
                )
            });
        }
    }
    permission_manifest(service, &format_ident!("Rest"), &entries)
}

fn handler_name_for_path(method: &HttpMethod, path: &str) -> String {
    let method_str = method.as_str().to_ascii_lowercase();
    let mut parts = Vec::new();
    for segment in path.trim_start_matches('/').split('/') {
        if segment.starts_with('{') && segment.ends_with('}') {
            let inner = &segment[1..segment.len() - 1];
            let name = inner.split(':').next().unwrap_or(inner).trim();
            parts.push(format!("by_{name}"));
        } else if !segment.is_empty() {
            parts.push(segment.to_string());
        }
    }
    format!("{}_{}", method_str, parts.join("_"))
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
