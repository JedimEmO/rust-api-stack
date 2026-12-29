//! The permission manifest: an entry for each request, in both directions.

use crate::{AuthRequirement, BidirectionalServiceDefinition};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use ras_access_codegen::{ManifestAuth, ManifestEntry, permission_manifest};

pub fn generate_permissions_code(service_def: &BidirectionalServiceDefinition) -> TokenStream {
    let service = &service_def.service_name;
    let directions = [
        (
            "client_to_server",
            quote! { BidirectionalClientToServer },
            &service_def.client_to_server,
        ),
        (
            "server_to_client_call",
            quote! { BidirectionalServerToClientCall },
            &service_def.server_to_client_calls,
        ),
    ];
    let mut entries = Vec::new();
    for (direction, kind, methods) in &directions {
        for method in methods.iter() {
            let name = method.name.to_string();
            entries.push(ManifestEntry {
                id: format!("{service}.{direction}.{name}"),
                constant: format!("{direction}_{name}"),
                kind: kind.clone(),
                wire: quote! {
                    BidirectionalJsonRpc {
                        direction: #direction.to_string(),
                        method: #name.to_string(),
                    }
                },
                auth: auth(&method.auth),
                guard: service_def.access.manifest_fields(method.guard()),
                version: None,
                canonical: None,
                name,
            });
        }
    }
    permission_manifest(service, &format_ident!("JsonRpcBidirectional"), &entries)
}

fn auth(auth: &AuthRequirement) -> ManifestAuth<'_> {
    match auth {
        AuthRequirement::Unauthorized => ManifestAuth::Public,
        AuthRequirement::OptionalAuth => ManifestAuth::Optional,
        AuthRequirement::WithPermissions(groups) => ManifestAuth::Permissions(groups),
    }
}
