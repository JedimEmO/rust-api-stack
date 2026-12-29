//! The syntax of `channel_service!`, and its rules.

use crate::names::camel_case;
use proc_macro2::Span;
use ras_access_codegen::{
    AccessRules, CallerKind, Declarations, Guard, GuardOptions, Inputs, ManifestAuth, Operation,
};
use std::collections::HashSet;
use syn::{
    Attribute, Error, Ident, LitBool, LitStr, Result, Token, Type, braced, bracketed,
    ext::IdentExt,
    parenthesized,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
    token,
};

pub struct ServiceDefinition {
    pub service_name: Ident,
    pub base_path: String,
    pub feature_gated: bool,
    /// The codec, when it is not JSON.
    pub codec: Option<Type>,
    /// The declared resources and tenancy, checked against every channel and message.
    pub access: AccessRules,
    pub channels: Vec<Channel>,
}

pub struct Channel {
    pub docs: Vec<Attribute>,
    pub auth: Auth,
    pub name: Ident,
    /// The route below the base path, such as `/boards/{board_id}/live`.
    pub path: String,
    pub params: Vec<PathParam>,
    pub options: GuardOptions,
    /// `None` when the channel receives nothing.
    pub receive: Option<Vec<Message>>,
    pub send: Type,
}

pub struct PathParam {
    pub name: Ident,
    pub ty: Type,
}

pub struct Message {
    /// Doc comments, and `serde` attributes for the wire name.
    pub attrs: Vec<Attribute>,
    pub auth: Auth,
    pub name: Ident,
    pub payload: Option<Type>,
    pub access: MessageAccess,
}

pub enum MessageAccess {
    /// `access: channel`: the check of the channel covers the message.
    Channel(Span),
    Own(GuardOptions),
}

pub enum Auth {
    Unauthorized,
    Optional,
    /// OR between the groups, AND within a group.
    Permissions(Vec<Vec<String>>),
}

impl Auth {
    fn caller_kind(&self) -> CallerKind {
        match self {
            Self::Unauthorized => CallerKind::Unidentified,
            Self::Optional => CallerKind::Optional,
            Self::Permissions(groups) => CallerKind::with_permissions(groups),
        }
    }

    pub fn manifest(&self) -> ManifestAuth<'_> {
        match self {
            Self::Unauthorized => ManifestAuth::Public,
            Self::Optional => ManifestAuth::Optional,
            Self::Permissions(groups) => ManifestAuth::Permissions(groups),
        }
    }
}

impl Channel {
    pub fn guard(&self) -> Guard<'_> {
        Guard {
            caller: self.auth.caller_kind(),
            options: &self.options,
        }
    }

    /// How a message of this channel is guarded. One with `access: channel` has the options of
    /// the channel.
    pub fn message_guard<'a>(&'a self, message: &'a Message) -> Guard<'a> {
        Guard {
            caller: message.auth.caller_kind(),
            options: match &message.access {
                MessageAccess::Channel(_) => &self.options,
                MessageAccess::Own(options) => options,
            },
        }
    }

    pub fn messages(&self) -> &[Message] {
        self.receive.as_deref().unwrap_or_default()
    }

    /// The parts that `AccessRules` checks.
    fn operations(&self) -> impl Iterator<Item = Operation<'_>> {
        let parameters = || self.params.iter().map(|param| &param.name).collect();
        let messages = self.messages().iter().map(move |message| Operation {
            name: &message.name,
            inputs: Inputs::Message(parameters()),
            guard: self.message_guard(message),
        });
        std::iter::once(Operation {
            name: &self.name,
            inputs: Inputs::Parameters(parameters()),
            guard: self.guard(),
        })
        .chain(messages)
    }

    /// Settles what a message takes from its channel, and refuses what contradicts it.
    fn check_messages(&mut self) -> Result<()> {
        for message in self.receive.iter_mut().flatten() {
            let problem = match (&self.auth, &message.auth) {
                (Auth::Unauthorized, Auth::Unauthorized)
                | (Auth::Optional, Auth::Optional | Auth::Permissions(_))
                | (Auth::Permissions(_), Auth::Permissions(_)) => None,
                (Auth::Unauthorized, _) => Some(
                    "the channel is UNAUTHORIZED, so the server does not know who sends this; \
                     make the message UNAUTHORIZED, or the channel OPTIONAL_AUTH",
                ),
                (Auth::Optional, Auth::Unauthorized) => Some(
                    "the channel is OPTIONAL_AUTH; write OPTIONAL_AUTH to let anyone send this",
                ),
                (Auth::Permissions(_), _) => Some(
                    "every sender in this channel is signed in; write WITH_PERMISSIONS([]) to let \
                     all of them send this",
                ),
            };
            if let Some(problem) = problem {
                return Err(Error::new(message.name.span(), problem));
            }
            match &mut message.access {
                MessageAccess::Channel(span) if !self.options.has_access() => {
                    return Err(Error::new(
                        *span,
                        "`access: channel` needs an `access` option on the channel",
                    ));
                }
                MessageAccess::Own(options) if !matches!(message.auth, Auth::Unauthorized) => {
                    options.follow_tenant_of(&self.options);
                }
                MessageAccess::Channel(_) | MessageAccess::Own(_) => {}
            }
        }
        Ok(())
    }
}

impl Parse for ServiceDefinition {
    fn parse(input: ParseStream) -> Result<Self> {
        let content;
        braced!(content in input);

        let mut service_name = None;
        let mut base_path = None;
        let mut feature_gated = false;
        let mut codec = None;
        let mut declarations = Declarations::default();
        let mut channels: Option<Vec<Channel>> = None;

        while !content.is_empty() {
            let field: Ident = content.parse()?;
            content.parse::<Token![:]>()?;
            match field.to_string().as_str() {
                "service_name" => service_name = Some(content.parse()?),
                "base_path" => {
                    let path: LitStr = content.parse()?;
                    base_path = Some(base_path_of(&path)?);
                }
                "feature_gated" => feature_gated = content.parse::<LitBool>()?.value(),
                "codec" => codec = Some(content.parse()?),
                "channels" => {
                    let list;
                    bracketed!(list in content);
                    channels = Some(
                        Punctuated::<Channel, Token![,]>::parse_terminated(&list)?
                            .into_iter()
                            .collect(),
                    );
                }
                _ if declarations.parse_field(&field, &content)? => {}
                _ => {
                    return Err(Error::new(
                        field.span(),
                        "expected service_name, base_path, feature_gated, codec, tenancy, \
                         resources, or channels",
                    ));
                }
            }
            if !content.is_empty() {
                content.parse::<Token![,]>()?;
            }
        }

        let missing = |field: &str| Error::new(input.span(), format!("missing `{field}`"));
        let service_name: Ident = service_name.ok_or_else(|| missing("service_name"))?;
        let mut channels = channels.ok_or_else(|| missing("channels"))?;
        for channel in &mut channels {
            channel.check_messages()?;
        }
        check_names(&channels)?;
        let access = AccessRules::new(
            &service_name,
            declarations,
            channels.iter().flat_map(Channel::operations),
        )?;
        Ok(Self {
            service_name,
            base_path: base_path.ok_or_else(|| missing("base_path"))?,
            feature_gated,
            codec,
            access,
            channels,
        })
    }
}

/// Refuses names that would clash in the generated code, and routes that would clash in the
/// router, which panics only when the service starts.
fn check_names(channels: &[Channel]) -> Result<()> {
    let mut names = HashSet::new();
    let mut types = HashSet::new();
    let mut routes = HashSet::new();
    for channel in channels {
        let name = &channel.name;
        if !names.insert(name.unraw().to_string()) {
            return Err(twice(name));
        }
        if !types.insert(camel_case(name)) {
            return Err(Error::new(
                name.span(),
                format!("`{name}` and another channel give generated types the same names"),
            ));
        }
        let route: Vec<&str> = channel
            .path
            .split('/')
            .map(|segment| {
                if segment.starts_with('{') {
                    "{}"
                } else {
                    segment
                }
            })
            .collect();
        if !routes.insert(route) {
            return Err(Error::new(
                name.span(),
                format!("`{name}` has the same path as another channel"),
            ));
        }
        let mut params = HashSet::new();
        if let Some(param) = channel
            .params
            .iter()
            .find(|param| !params.insert(&param.name))
        {
            return Err(twice(&param.name));
        }
        let mut messages = HashSet::new();
        let mut received = channel.messages().iter();
        if let Some(message) = received.find(|message| !messages.insert(&message.name)) {
            return Err(twice(&message.name));
        }
    }
    Ok(())
}

fn twice(name: &Ident) -> Error {
    Error::new(name.span(), format!("`{name}` is declared more than once"))
}

/// `/api/` as `/api`, and `/` as nothing.
fn base_path_of(path: &LitStr) -> Result<String> {
    let value = path.value();
    if !value.starts_with('/') || value.contains(['{', '}', '?', '#']) {
        return Err(Error::new(
            path.span(),
            "base_path starts with `/` and has no parameters",
        ));
    }
    Ok(value.trim_end_matches('/').to_string())
}

impl Parse for Channel {
    fn parse(input: ParseStream) -> Result<Self> {
        let docs = attributes(input, &["doc"])?;
        let auth = input.parse()?;
        let name: Ident = input.parse()?;
        input.parse::<Token![:]>()?;
        let (path, params) = parse_path(input)?;

        let content;
        braced!(content in input);
        let mut options = GuardOptions::default();
        let mut receive = None;
        let mut send = None;
        while !content.is_empty() {
            let option: Ident = content.parse()?;
            content.parse::<Token![:]>()?;
            match option.to_string().as_str() {
                "receive" => {
                    let list;
                    let brackets = bracketed!(list in content);
                    let messages: Vec<Message> =
                        Punctuated::<Message, Token![,]>::parse_terminated(&list)?
                            .into_iter()
                            .collect();
                    if messages.is_empty() {
                        return Err(Error::new(
                            brackets.span.join(),
                            "leave out `receive` for a channel that only sends",
                        ));
                    }
                    receive = Some(messages);
                }
                "send" => send = Some(content.parse()?),
                _ if options.parse_option(&option, &content)? => {}
                _ => {
                    return Err(Error::new(
                        option.span(),
                        "expected access, tenant, receive, or send",
                    ));
                }
            }
            if !content.is_empty() {
                content.parse::<Token![,]>()?;
            }
        }
        let send = send.ok_or_else(|| {
            Error::new(
                name.span(),
                format!("channel `{name}` needs `send`, the type of the messages the server sends"),
            )
        })?;
        Ok(Self {
            docs,
            auth,
            name,
            path,
            params,
            options,
            receive,
            send,
        })
    }
}

impl Parse for Message {
    fn parse(input: ParseStream) -> Result<Self> {
        let attrs = attributes(input, &["doc", "serde"])?;
        let auth = input.parse()?;
        let name = input.parse()?;
        let payload = if input.peek(token::Paren) {
            let content;
            parenthesized!(content in input);
            let payload = content.parse()?;
            if !content.is_empty() {
                return Err(content.error("a message has one payload type"));
            }
            Some(payload)
        } else {
            None
        };

        let mut access = MessageAccess::Own(GuardOptions::default());
        if input.peek(token::Brace) {
            let content;
            braced!(content in input);
            access = parse_message_access(&content)?;
        }
        Ok(Self {
            attrs,
            auth,
            name,
            payload,
            access,
        })
    }
}

/// The options of a message: `access` only.
fn parse_message_access(input: ParseStream) -> Result<MessageAccess> {
    let option: Ident = input.parse()?;
    if option != "access" {
        return Err(Error::new(
            option.span(),
            "expected access; a message has the tenant of its channel",
        ));
    }
    input.parse::<Token![:]>()?;
    // `channel.read(..)` is a check of a resource with that name.
    let access = if input.peek(Ident) && !input.peek2(Token![.]) && {
        let word: Ident = input.fork().parse()?;
        word == "channel"
    } {
        MessageAccess::Channel(input.parse::<Ident>()?.span())
    } else {
        let mut options = GuardOptions::default();
        options.parse_option(&option, input)?;
        MessageAccess::Own(options)
    };
    if !input.is_empty() {
        input.parse::<Token![,]>()?;
    }
    if !input.is_empty() {
        return Err(input.error("a message has no other options"));
    }
    Ok(access)
}

fn attributes(input: ParseStream, allowed: &[&str]) -> Result<Vec<Attribute>> {
    let attributes = input.call(Attribute::parse_outer)?;
    match attributes
        .iter()
        .find(|attr| !allowed.iter().any(|name| attr.path().is_ident(name)))
    {
        Some(other) => Err(Error::new_spanned(
            other,
            format!(
                "only these attributes are supported here: {}",
                allowed.join(", ")
            ),
        )),
        None => Ok(attributes),
    }
}

/// `boards/{board_id: BoardId}/live`
fn parse_path(input: ParseStream) -> Result<(String, Vec<PathParam>)> {
    let mut path = String::new();
    let mut params: Vec<PathParam> = Vec::new();
    loop {
        path.push('/');
        if input.peek(token::Brace) {
            let content;
            braced!(content in input);
            let name: Ident = content.parse()?;
            content.parse::<Token![:]>()?;
            let ty = content.parse()?;
            if name == "message" {
                return Err(Error::new(
                    name.span(),
                    "`message` stands for the message in an `access` option; use another name",
                ));
            }
            path.push_str(&format!("{{{}}}", name.unraw()));
            params.push(PathParam { name, ty });
        } else {
            let segment = input.call(Ident::parse_any)?;
            path.push_str(&segment.to_string());
        }
        if !input.peek(Token![/]) {
            return Ok((path, params));
        }
        input.parse::<Token![/]>()?;
    }
}

impl Parse for Auth {
    fn parse(input: ParseStream) -> Result<Self> {
        let word: Ident = input.parse()?;
        match word.to_string().as_str() {
            "UNAUTHORIZED" => Ok(Self::Unauthorized),
            "OPTIONAL_AUTH" => Ok(Self::Optional),
            "WITH_PERMISSIONS" => {
                let content;
                parenthesized!(content in input);
                let groups: Vec<Vec<String>> =
                    Punctuated::<Group, Token![|]>::parse_separated_nonempty(&content)?
                        .into_iter()
                        .map(|group| group.0)
                        .collect();
                if !content.is_empty() {
                    return Err(content.error("expected `|` and another permission group"));
                }
                if groups.len() > 1 && groups.iter().any(Vec::is_empty) {
                    return Err(Error::new(
                        word.span(),
                        "an empty permission group next to others would let every signed-in user \
                         in; write WITH_PERMISSIONS([]) if that is what you want",
                    ));
                }
                Ok(Self::Permissions(groups))
            }
            _ => Err(Error::new(
                word.span(),
                "expected UNAUTHORIZED, OPTIONAL_AUTH, or WITH_PERMISSIONS",
            )),
        }
    }
}

/// `["a", "b"]`
struct Group(Vec<String>);

impl Parse for Group {
    fn parse(input: ParseStream) -> Result<Self> {
        let content;
        bracketed!(content in input);
        let permissions = Punctuated::<LitStr, Token![,]>::parse_terminated(&content)?;
        Ok(Self(permissions.iter().map(LitStr::value).collect()))
    }
}
