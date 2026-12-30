//! The generated client.

use crate::{names::channel_type, parser::ServiceDefinition, protocol::codec};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

pub fn generate(service: &ServiceDefinition) -> TokenStream {
    let client = format_ident!("{}Client", service.service_name);
    let codec = codec(service);

    let connections = service.channels.iter().map(|channel| {
        let connection = channel_type(service, channel, "Connection");
        let incoming = channel_type(service, channel, "Incoming");
        let send = &channel.send;
        let doc = format!("The client's end of the channel `{}`.", channel.name);
        quote! {
            #[doc = #doc]
            pub type #connection = ::ras_channel_core::Connection<#incoming, #send, #codec>;
        }
    });

    let methods = service.channels.iter().map(|channel| {
        let docs = &channel.docs;
        let method = &channel.name;
        let connection = channel_type(service, channel, "Connection");
        let names: Vec<_> = channel.params.iter().map(|param| &param.name).collect();
        let types = channel.params.iter().map(|param| &param.ty);
        // Each parameter in its place, encoded so that it cannot name another route.
        let mut format = service.base_path.clone();
        for segment in channel.path.split('/').skip(1) {
            format.push('/');
            format.push_str(if segment.starts_with('{') {
                "{}"
            } else {
                segment
            });
        }
        let summary = format!("Opens the channel `{}`.", channel.name);
        quote! {
            #(#docs)*
            #[doc = ""]
            #[doc = #summary]
            pub async fn #method(
                &self,
                #(#names: #types),*
            ) -> ::std::result::Result<#connection, ::ras_channel_core::ClientError> {
                let path = ::std::format!(
                    #format
                    #(, ::ras_channel_core::client::encode_path_segment(&#names.to_string())?)*
                );
                self.channels.open(&path).await
            }
        }
    });

    let doc = format!("A client for the channels of `{}`.", service.service_name);
    quote! {
        #(#connections)*

        #[doc = #doc]
        #[derive(Debug, Clone)]
        pub struct #client {
            channels: ::ras_channel_core::ChannelClient,
        }

        impl #client {
            /// A client for the server at this URL, such as `https://api.example.com`.
            pub fn new(server_url: impl ::std::convert::Into<::std::string::String>) -> Self {
                Self { channels: ::ras_channel_core::ChannelClient::new(server_url) }
            }

            /// Sets or removes the bearer token of the channels opened from here on.
            pub fn set_bearer_token(
                &mut self,
                token: ::std::option::Option<impl ::std::convert::Into<::std::string::String>>,
            ) {
                self.channels.set_bearer_token(token.map(::std::convert::Into::into));
            }

            #(#methods)*
        }
    }
}
