//! Grammar of the `resources` block and the `access` option.

use proc_macro2::Span;
use syn::{
    Attribute, Error, Ident, Result, Token, Type, braced, bracketed,
    ext::IdentExt,
    parenthesized,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
};

/// The value of a service's `resources: { ... }` field.
#[derive(Debug)]
pub struct Resources {
    pub(crate) list: Vec<Resource>,
}

/// One entry: `task(user_id: String, task_id: String): [read, write]`.
#[derive(Debug)]
pub(crate) struct Resource {
    pub(crate) docs: Vec<Attribute>,
    pub(crate) name: Ident,
    pub(crate) keys: Vec<Key>,
    pub(crate) actions: Vec<Ident>,
}

#[derive(Debug)]
pub(crate) struct Key {
    pub(crate) name: Ident,
    pub(crate) ty: Type,
}

/// The value of an operation's `access: ...` option.
#[derive(Debug)]
pub enum Access {
    /// `in_handler`: the handler decides, such as by filtering a list.
    InHandler(Ident),
    /// `permission_only`: holding the permission is enough for every resource.
    PermissionOnly(Ident),
    /// `resource.action(keys)`: the generated server asks the service before the handler runs.
    Check(Check),
}

/// A `resource.action(key, key: source)` clause.
#[derive(Debug)]
pub struct Check {
    pub(crate) resource: Ident,
    pub(crate) action: Ident,
    pub(crate) bindings: Vec<Binding>,
}

/// Where one key of the resource comes from. `task_id` is short for `task_id: task_id`.
#[derive(Debug)]
pub(crate) struct Binding {
    pub(crate) key: Ident,
    pub(crate) source: Source,
}

#[derive(Debug)]
pub(crate) enum Source {
    /// `self`: the whole request value.
    Request(Span),
    /// A parameter name, or a field path into the request value.
    Path(Vec<Ident>),
}

impl Check {
    /// The resource and the action as written, without `r#`.
    pub(crate) fn names(&self) -> (String, String) {
        let name = |ident: &Ident| ident.unraw().to_string();
        (name(&self.resource), name(&self.action))
    }
}

impl Access {
    pub(crate) fn span(&self) -> Span {
        match self {
            Self::InHandler(word) | Self::PermissionOnly(word) => word.span(),
            Self::Check(check) => check.resource.span(),
        }
    }
}

impl Parse for Resources {
    fn parse(input: ParseStream) -> Result<Self> {
        let content;
        let braces = braced!(content in input);
        let list: Vec<Resource> = Punctuated::<Resource, Token![,]>::parse_terminated(&content)?
            .into_iter()
            .collect();
        if list.is_empty() {
            return Err(Error::new(
                braces.span.join(),
                "`resources` declares no resource; remove it or add one, such as \
                 `task(task_id: String): [read, write]`",
            ));
        }
        reject_duplicates(list.iter().map(|resource| &resource.name), "resource")?;
        Ok(Self { list })
    }
}

impl Parse for Resource {
    fn parse(input: ParseStream) -> Result<Self> {
        let docs = input.call(Attribute::parse_outer)?;
        if let Some(other) = docs.iter().find(|attr| !attr.path().is_ident("doc")) {
            return Err(Error::new_spanned(
                other,
                "only doc comments are supported before a resource",
            ));
        }
        let name: Ident = input.parse()?;

        let content;
        parenthesized!(content in input);
        let keys: Vec<Key> = Punctuated::<Key, Token![,]>::parse_terminated(&content)?
            .into_iter()
            .collect();
        if keys.is_empty() {
            return Err(Error::new(
                name.span(),
                format!("resource `{name}` needs at least one key that identifies it"),
            ));
        }
        reject_duplicates(keys.iter().map(|key| &key.name), "key")?;

        input.parse::<Token![:]>()?;
        let content;
        bracketed!(content in input);
        let actions: Vec<Ident> = Punctuated::<Ident, Token![,]>::parse_terminated(&content)?
            .into_iter()
            .collect();
        if actions.is_empty() {
            return Err(Error::new(
                name.span(),
                format!("resource `{name}` needs at least one action"),
            ));
        }
        reject_duplicates(&actions, "action")?;

        Ok(Self {
            docs,
            name,
            keys,
            actions,
        })
    }
}

impl Parse for Key {
    fn parse(input: ParseStream) -> Result<Self> {
        let name = input.parse()?;
        input.parse::<Token![:]>()?;
        Ok(Self {
            name,
            ty: input.parse()?,
        })
    }
}

impl Parse for Access {
    fn parse(input: ParseStream) -> Result<Self> {
        let word: Ident = input.parse()?;
        if !input.peek(Token![.]) {
            return match word.to_string().as_str() {
                "in_handler" => Ok(Self::InHandler(word)),
                "permission_only" => Ok(Self::PermissionOnly(word)),
                _ => Err(Error::new(
                    word.span(),
                    "expected `resource.action(keys)`, `in_handler` or `permission_only`",
                )),
            };
        }

        input.parse::<Token![.]>()?;
        let action = input.parse()?;
        let content;
        parenthesized!(content in input);
        let bindings: Vec<Binding> = Punctuated::<Binding, Token![,]>::parse_terminated(&content)?
            .into_iter()
            .collect();
        reject_duplicates(bindings.iter().map(|binding| &binding.key), "key")?;

        Ok(Self::Check(Check {
            resource: word,
            action,
            bindings,
        }))
    }
}

impl Parse for Binding {
    fn parse(input: ParseStream) -> Result<Self> {
        let key: Ident = input.parse()?;
        let source = if !input.peek(Token![:]) {
            Source::Path(vec![key.clone()])
        } else {
            input.parse::<Token![:]>()?;
            if input.peek(Token![self]) {
                Source::Request(input.parse::<Token![self]>()?.span)
            } else {
                Source::Path(
                    Punctuated::<Ident, Token![.]>::parse_separated_nonempty(input)?
                        .into_iter()
                        .collect(),
                )
            }
        };
        Ok(Self { key, source })
    }
}

fn reject_duplicates<'a>(names: impl IntoIterator<Item = &'a Ident>, what: &str) -> Result<()> {
    let mut seen: Vec<&Ident> = Vec::new();
    for name in names {
        if seen.contains(&name) {
            return Err(Error::new(
                name.span(),
                format!("{what} `{name}` is given more than once"),
            ));
        }
        seen.push(name);
    }
    Ok(())
}
