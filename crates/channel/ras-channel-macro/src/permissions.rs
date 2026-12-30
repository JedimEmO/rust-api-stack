//! The permission manifest: an entry for each channel, and one for each message in it.

use crate::parser::{MessageAccess, ServiceDefinition};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use ras_access_codegen::{ManifestEntry, permission_manifest};

pub fn generate(service: &ServiceDefinition) -> TokenStream {
    let mut entries = Vec::new();
    for channel in &service.channels {
        let path = format!("{}{}", service.base_path, channel.path);
        let name = channel.name.to_string();
        entries.push(ManifestEntry {
            id: format!("{}.{name}", service.service_name),
            constant: name.clone(),
            kind: quote! { Channel },
            wire: quote! {
                Channel { path: #path.to_string(), message: ::std::option::Option::None }
            },
            auth: channel.auth.manifest(),
            guard: service.access.manifest_fields(channel.guard()),
            name: name.clone(),
            version: None,
            canonical: None,
        });
        for message in channel.messages() {
            let message_name = message.name.to_string();
            let guard = channel.message_guard(message);
            entries.push(ManifestEntry {
                id: format!("{}.{name}.{message_name}", service.service_name),
                constant: format!("{name}_{message_name}"),
                kind: quote! { ChannelMessage },
                wire: quote! {
                    Channel {
                        path: #path.to_string(),
                        message: ::std::option::Option::Some(#message_name.to_string()),
                    }
                },
                auth: message.auth.manifest(),
                guard: match message.access {
                    MessageAccess::Channel(_) => service.access.channel_manifest_fields(guard),
                    MessageAccess::Own(_) => service.access.manifest_fields(guard),
                },
                name: message_name,
                version: None,
                canonical: None,
            });
        }
    }
    permission_manifest(&service.service_name, &format_ident!("Channel"), &entries)
}
