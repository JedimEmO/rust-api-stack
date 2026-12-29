//! The names of the generated items.

use crate::parser::{Channel, ServiceDefinition};
use quote::format_ident;
use syn::{Ident, ext::IdentExt};

/// `LiveBoardIncoming` for the channel `board` of the service `Live`.
pub fn channel_type(service: &ServiceDefinition, channel: &Channel, suffix: &str) -> Ident {
    format_ident!(
        "{}{}{suffix}",
        service.service_name,
        camel_case(&channel.name),
        span = channel.name.span()
    )
}

/// `task_list` as `TaskList`.
pub fn camel_case(name: &Ident) -> String {
    let name = name.unraw().to_string();
    let words = name.split('_').map(|word| {
        let mut chars = word.chars();
        let first = chars.next().into_iter().flat_map(char::to_uppercase);
        first.chain(chars).collect::<String>()
    });
    words.collect()
}
