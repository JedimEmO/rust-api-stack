//! The message types that the server and the client share.

use crate::{
    names::channel_type,
    parser::{Channel, ServiceDefinition},
};
use proc_macro2::TokenStream;
use quote::quote;

/// The enum of incoming messages for each channel.
pub fn generate(service: &ServiceDefinition) -> TokenStream {
    let enums = service
        .channels
        .iter()
        .map(|channel| incoming(service, channel));
    quote! { #(#enums)* }
}

fn incoming(service: &ServiceDefinition, channel: &Channel) -> TokenStream {
    let name = channel_type(service, channel, "Incoming");
    if channel.receive.is_none() {
        let doc = format!("The channel `{}` receives nothing.", channel.name);
        return quote! {
            #[doc = #doc]
            #[derive(Debug, serde::Serialize, serde::Deserialize)]
            pub enum #name {}
        };
    }
    let doc = format!(
        "A message a client sends in the channel `{}`. The server checks the requirement of each \
         message before the handler receives it.",
        channel.name
    );
    let variants = channel.messages().iter().map(|message| {
        let attrs = &message.attrs;
        let variant = &message.name;
        let payload = message
            .payload
            .as_ref()
            .map(|payload| quote! { (#payload) });
        quote! { #(#attrs)* #variant #payload }
    });
    quote! {
        #[doc = #doc]
        #[derive(Debug, serde::Serialize, serde::Deserialize)]
        #[serde(tag = "type", content = "data", rename_all = "snake_case")]
        pub enum #name { #(#variants),* }
    }
}

/// The codec type of the service.
pub fn codec(service: &ServiceDefinition) -> TokenStream {
    match &service.codec {
        Some(codec) => quote! { #codec },
        None => quote! { ::ras_channel_core::Json },
    }
}
