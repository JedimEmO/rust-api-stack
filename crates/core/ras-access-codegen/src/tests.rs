use crate::*;
use proc_macro2::Span;
use quote::quote;
use syn::Ident;

const TASK: &str = "{ task(user_id: String, task_id: String): [read, write] }";

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::call_site())
}

/// Builds rules for one operation named `op` with the parameters `user_id`, `task_id` and `id`.
fn rules(
    resources: Option<&str>,
    caller: CallerKind,
    access: Option<&str>,
) -> syn::Result<AccessRules> {
    rules_with(resources, caller, access, false)
}

fn rules_with(
    resources: Option<&str>,
    caller: CallerKind,
    access: Option<&str>,
    request: bool,
) -> syn::Result<AccessRules> {
    let resources = resources.map(syn::parse_str::<Resources>).transpose()?;
    let access = access.map(syn::parse_str::<Access>).transpose()?;
    let parameters = ["user_id", "task_id", "id"].map(ident);
    let inputs = if request {
        Inputs::Request
    } else {
        Inputs::Parameters(parameters.iter().collect())
    };
    let operation = Operation {
        name: &ident("op"),
        caller,
        inputs,
        access: access.as_ref(),
    };
    AccessRules::new(&ident("Svc"), resources, [operation])
}

fn refusal(resources: Option<&str>, caller: CallerKind, access: Option<&str>) -> String {
    rules(resources, caller, access)
        .expect_err("the definition should be refused")
        .to_string()
}

use CallerKind::{Authenticated, Optional, Unidentified};

#[test]
fn a_service_without_resources_has_no_rules() {
    for caller in [Unidentified, Optional, Authenticated] {
        let rules = rules(None, caller, None).expect("nothing is declared");
        assert!(rules.definitions().is_empty());
        let runtime = quote! { auth };
        assert!(
            rules
                .trait_items(&runtime, HookStyle::AsyncTrait)
                .is_empty()
        );
        assert!(rules.handler_parameter(None).is_empty());
    }
}

#[test]
fn every_operation_with_a_caller_must_say_how_access_is_decided() {
    for caller in [Optional, Authenticated] {
        let error = refusal(Some(TASK), caller, None);
        assert!(error.contains("`op` does not say how access"), "{error}");
    }
    rules(Some(TASK), Unidentified, None).expect("there is no caller to check");
}

#[test]
fn all_omissions_are_reported_at_once() {
    let names = ["first", "second", "third"].map(ident);
    let operations = names.iter().map(|name| Operation {
        name,
        caller: Authenticated,
        inputs: Inputs::Request,
        access: None,
    });
    let resources = syn::parse_str(TASK).unwrap();
    let error = AccessRules::new(&ident("Svc"), Some(resources), operations).unwrap_err();
    assert_eq!(error.into_iter().count(), 3);
}

#[test]
fn accepts_each_form_of_access() {
    for access in [
        "in_handler",
        "permission_only",
        "task.read(user_id, task_id)",
        "task.write(task_id, user_id)",
        "task.write(user_id, task_id: id)",
        "task.write(user_id, task_id,)",
    ] {
        rules(Some(TASK), Authenticated, Some(access)).expect(access);
    }
    for access in ["in_handler", "task.read(user_id, task_id)"] {
        rules(Some(TASK), Optional, Some(access)).expect(access);
    }
}

#[test]
fn refuses_access_that_would_not_be_enforced() {
    let cases = [
        // No caller, or no declaration to enforce.
        (Some(TASK), Unidentified, "in_handler", "has no caller"),
        (
            Some(TASK),
            Unidentified,
            "task.read(user_id, task_id)",
            "has no caller",
        ),
        (None, Authenticated, "in_handler", "needs a `resources"),
        (
            None,
            Authenticated,
            "task.read(user_id, task_id)",
            "needs a `resources",
        ),
        // Public, so there is no permission that could be enough.
        (
            Some(TASK),
            Optional,
            "permission_only",
            "requires no permission",
        ),
        // Names that do not resolve.
        (
            Some(TASK),
            Authenticated,
            "note.read(user_id, task_id)",
            "`note` is not declared",
        ),
        (
            Some(TASK),
            Authenticated,
            "task.delete(user_id, task_id)",
            "no action `delete`; it declares `read`, `write`",
        ),
        (
            Some(TASK),
            Authenticated,
            "in_handlr",
            "expected `resource.action(keys)`",
        ),
        // Keys that do not identify the resource.
        (
            Some(TASK),
            Authenticated,
            "task.read(user_id)",
            "does not give the key `task_id`",
        ),
        (
            Some(TASK),
            Authenticated,
            "task.read()",
            "does not give the key `user_id`, `task_id`",
        ),
        (
            Some(TASK),
            Authenticated,
            "task.read(user_id, task_id, id)",
            "has no key `id`",
        ),
        (
            Some(TASK),
            Authenticated,
            "task.read(user_id, task_id, task_id: id)",
            "key `task_id` is given more than once",
        ),
        // Values the endpoint does not have before the body is read.
        (
            Some(TASK),
            Authenticated,
            "task.read(user_id, task_id: other)",
            "must come from a parameter",
        ),
        (
            Some(TASK),
            Authenticated,
            "task.read(user_id, task_id: id.inner)",
            "must come from a parameter",
        ),
        (
            Some(TASK),
            Authenticated,
            "task.read(user_id, task_id: self)",
            "`self` refers to the request value",
        ),
    ];
    for (resources, caller, access, expected) in cases {
        let error = refusal(resources, caller, Some(access));
        assert!(error.contains(expected), "{access}: {error}");
    }
}

#[test]
fn a_request_value_can_supply_keys_from_its_fields() {
    for access in [
        "task.read(user_id, task_id)",
        "task.read(user_id: owner.id, task_id: self)",
    ] {
        rules_with(Some(TASK), Authenticated, Some(access), true).expect(access);
    }
}

#[test]
fn refuses_resources_that_identify_or_permit_nothing() {
    let cases = [
        ("{}", "declares no resource"),
        ("{ task(): [read] }", "at least one key"),
        ("{ task(id: String): [] }", "at least one action"),
        (
            "{ task(id: String): [read], task(id: u32): [read] }",
            "resource `task` is given more than once",
        ),
        (
            "{ task(id: String, id: u32): [read] }",
            "key `id` is given more than once",
        ),
        (
            "{ task(id: String): [read, read] }",
            "action `read` is given more than once",
        ),
        (
            "{ #[cfg(test)] task(id: String): [read] }",
            "only doc comments",
        ),
    ];
    for (resources, expected) in cases {
        let error = refusal(Some(resources), Authenticated, Some("in_handler"));
        assert!(error.contains(expected), "{resources}: {error}");
    }
}

/// The hook takes `&Caller` only when an anonymous caller can reach it, so a policy that never
/// considered one does not compile once an `OPTIONAL_AUTH` operation is added.
#[test]
fn the_hook_signature_says_whether_the_caller_may_be_anonymous() {
    let runtime = quote! { auth };
    let hook = |caller| {
        rules(Some(TASK), caller, Some("task.read(user_id, task_id)"))
            .unwrap()
            .trait_items(&runtime, HookStyle::AsyncTrait)
            .to_string()
    };
    assert!(hook(Authenticated).contains("user : & auth :: AuthenticatedUser"));
    assert!(hook(Optional).contains("caller : & auth :: Caller"));
}

/// Neither trait item may ever get a default: that would let a service compile without a policy.
#[test]
fn trait_items_have_no_defaults() {
    let runtime = quote! { auth };
    for style in [HookStyle::AsyncTrait, HookStyle::ReturnsFuture] {
        let items = rules(Some(TASK), Authenticated, Some("in_handler"))
            .unwrap()
            .trait_items(&runtime, style);
        let definition: syn::ItemTrait = syn::parse2(quote! { trait Svc { #items } }).unwrap();
        assert_eq!(definition.items.len(), 2);
        for item in definition.items {
            match item {
                syn::TraitItem::Type(item) => assert!(item.default.is_none()),
                syn::TraitItem::Fn(item) => assert!(item.default.is_none()),
                other => panic!("unexpected item {other:?}"),
            }
        }
    }
}

#[test]
fn raw_identifiers_name_the_items_without_their_prefix() {
    let resources = "{ r#type(user_id: String): [r#move] }";
    let access: Access = syn::parse_str("r#type.r#move(user_id)").unwrap();
    let rules = rules(
        Some(resources),
        Authenticated,
        Some("r#type.r#move(user_id)"),
    )
    .unwrap();

    let definitions = rules.definitions().to_string();
    assert!(
        definitions.contains("enum SvcTypeAction { Move }"),
        "{definitions}"
    );
    let runtime = quote! { auth };
    let items = rules
        .trait_items(&runtime, HookStyle::AsyncTrait)
        .to_string();
    assert!(items.contains("async fn authorize_type"), "{items}");
    assert_eq!(
        spec_access(Some(&access)).to_string(),
        quote! { ::std::option::Option::Some(("type", "move")) }.to_string()
    );
}
