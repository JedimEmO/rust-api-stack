//! The `channel_service!` procedural macro: typed WebSocket channels with the permission, access
//! and tenant checks of the other service macros.
//!
//! One definition generates the message types a client sends, a service trait with one method for
//! each channel, a builder that gives an axum router, and a client.
//!
//! The generated code uses `ras-channel-core`, which the crate that invokes the macro depends on.
//!
//! # Cargo features
//!
//! - `server` (default): the trait and the router builder.
//! - `client` (default): the client.
//! - `permissions`: a permission manifest, built on `ras-permission-manifest`.
//!
//! See the [`channel_service!` guide](https://github.com/JedimEmO/rust-api-stack/blob/master/documentation/src/macros/channel-service.md)
//! for a walkthrough.

#![warn(missing_docs)]

use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::parse_macro_input;

mod client;
mod names;
mod parser;
mod permissions;
mod protocol;
mod server;

use parser::ServiceDefinition;

/// Generates a service of typed WebSocket channels.
///
/// ```text
/// channel_service!({
///     service_name: Live,
///     base_path: "/api",
///     feature_gated: false,               // optional
///     codec: my_crate::MessagePack,       // optional, JSON by default
///     tenancy: required,                  // optional
///     resources: {                        // optional
///         board(board_id: BoardId): [read, write],
///     },
///     channels: [
///         WITH_PERMISSIONS(["board:read"]) board: boards/{board_id: BoardId}/live {
///             access: board.read(board_id),
///             receive: [
///                 WITH_PERMISSIONS(["board:write"]) Move(MoveCard) {
///                     access: board.write(board_id),
///                 },
///                 WITH_PERMISSIONS([]) Cursor(Position) { access: channel },
///             ],
///             send: BoardEvent,
///         },
///     ],
/// });
/// ```
///
/// A channel has an auth requirement, a name, a path, and these options:
///
/// - `receive`: the messages a client sends. Each has its own auth requirement, a name, an
///   optional payload type, and an `access` option in a service with `resources`. Leave
///   `receive` out for a channel that only sends.
/// - `send`: the type of the messages the server sends. It needs `From<ras_channel_core::Refusal>`
///   when the channel has `receive`.
/// - `access` and `tenant`, as in the other service macros.
///
/// The `access` of a message is `resource.action(keys)`, `channel` when the check of the channel
/// is enough, `in_handler` or `permission_only`. A key comes from a path parameter, or from the
/// message as `message.field`.
///
/// For `service_name: Live` the macro emits `LiveTrait`, `LiveBuilder` and `LiveClient`. For the
/// channel `board` it emits the enum `LiveBoardIncoming`, and the aliases `LiveBoardChannel` for
/// the handler and `LiveBoardConnection` for the client.
#[proc_macro]
pub fn channel_service(input: TokenStream) -> TokenStream {
    let service = parse_macro_input!(input as ServiceDefinition);
    expand(&service).into()
}

fn expand(service: &ServiceDefinition) -> proc_macro2::TokenStream {
    let lower = service.service_name.to_string().to_lowercase();
    let protocol = protocol::generate(service);
    let permissions = cfg!(feature = "permissions").then(|| permissions::generate(service));

    // `cfg!` sees the features of this macro crate, which Cargo unifies over a whole workspace.
    // With `feature_gated: true` the features of the invoking crate decide instead.
    let side = |feature: &str, enabled: bool, code: proc_macro2::TokenStream| {
        let module = format_ident!("__ras_channel_{lower}_{feature}");
        let gate = service
            .feature_gated
            .then(|| quote! { #[cfg(feature = #feature)] });
        (service.feature_gated || enabled).then(|| {
            quote! {
                #gate
                mod #module { use super::*; #code }
                #gate
                pub use #module::*;
            }
        })
    };
    let server = side(
        "server",
        cfg!(feature = "server"),
        server::generate(service),
    );
    let client = side(
        "client",
        cfg!(feature = "client"),
        client::generate(service),
    );

    quote! { #protocol #permissions #server #client }
}

#[cfg(test)]
mod tests;
