use crate::*;
use proc_macro2::Span;
use quote::quote;
use syn::{
    Ident, Token,
    parse::{ParseStream, Parser},
};

const TASK: &str = "{ task(user_id: String, task_id: String): [read, write] }";

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::call_site())
}

/// Reads `name: value, ...` the way the macros do.
fn parse_fields<T: Default>(
    text: &str,
    parse: fn(&mut T, &Ident, ParseStream) -> syn::Result<bool>,
) -> syn::Result<T> {
    let parser = |input: ParseStream| {
        let mut target = T::default();
        while !input.is_empty() {
            let name: Ident = input.parse()?;
            input.parse::<Token![:]>()?;
            assert!(parse(&mut target, &name, input)?, "unknown field `{name}`");
            input.parse::<Option<Token![,]>>()?;
        }
        Ok(target)
    };
    parser.parse_str(text)
}

fn declarations(text: &str) -> syn::Result<Declarations> {
    parse_fields(text, Declarations::parse_field)
}

fn options(text: &str) -> syn::Result<GuardOptions> {
    parse_fields(text, GuardOptions::parse_option)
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
    let field = |name: &str, value: Option<&str>| {
        value.map_or(String::new(), |value| format!("{name}: {value}"))
    };
    rules_from(
        &field("resources", resources),
        caller,
        &field("access", access),
        request,
    )
}

fn rules_from(
    fields: &str,
    caller: CallerKind,
    operation_options: &str,
    request: bool,
) -> syn::Result<AccessRules> {
    let declarations = declarations(fields)?;
    let options = options(operation_options)?;
    let parameters = ["user_id", "task_id", "id"].map(ident);
    let inputs = if request {
        Inputs::Request
    } else {
        Inputs::Parameters(parameters.iter().collect())
    };
    let operation = Operation {
        name: &ident("op"),
        inputs,
        guard: Guard {
            caller,
            options: &options,
        },
    };
    AccessRules::new(&ident("Svc"), declarations, [operation])
}

fn refusal(resources: Option<&str>, caller: CallerKind, access: Option<&str>) -> String {
    rules(resources, caller, access)
        .expect_err("the definition should be refused")
        .to_string()
}

use CallerKind::{Optional, Unidentified};

const AUTHENTICATED: CallerKind = CallerKind::Authenticated { permission: true };
const SIGNED_IN: CallerKind = CallerKind::Authenticated { permission: false };

#[test]
fn a_service_without_resources_has_no_rules() {
    for caller in [Unidentified, Optional, AUTHENTICATED] {
        let rules = rules(None, caller, None).expect("nothing is declared");
        assert!(rules.definitions().is_empty());
        let runtime = quote! { auth };
        assert!(
            rules
                .trait_items(&runtime, HookStyle::AsyncTrait)
                .is_empty()
        );
        let options = GuardOptions::default();
        let guard = Guard {
            caller,
            options: &options,
        };
        assert!(rules.handler_parameters(&runtime, guard).is_empty());
    }
}

#[test]
fn every_operation_with_a_caller_must_say_how_access_is_decided() {
    for caller in [Optional, AUTHENTICATED] {
        let error = refusal(Some(TASK), caller, None);
        assert!(error.contains("`op` does not say how access"), "{error}");
    }
    rules(Some(TASK), Unidentified, None).expect("there is no caller to check");
}

#[test]
fn all_omissions_are_reported_at_once() {
    let names = ["first", "second", "third"].map(ident);
    let options = GuardOptions::default();
    let operations = names.iter().map(|name| Operation {
        name,
        inputs: Inputs::Request,
        guard: Guard {
            caller: AUTHENTICATED,
            options: &options,
        },
    });
    let declarations = declarations(&format!("resources: {TASK}")).unwrap();
    let error = AccessRules::new(&ident("Svc"), declarations, operations).unwrap_err();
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
        rules(Some(TASK), AUTHENTICATED, Some(access)).expect(access);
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
        (None, AUTHENTICATED, "in_handler", "needs a `resources"),
        (
            None,
            AUTHENTICATED,
            "task.read(user_id, task_id)",
            "needs a `resources",
        ),
        // There is no permission that could be enough.
        (
            Some(TASK),
            CallerKind::Authenticated { permission: false },
            "permission_only",
            "requires no permission",
        ),
        (
            Some(TASK),
            Optional,
            "permission_only",
            "requires no permission",
        ),
        // Names that do not resolve.
        (
            Some(TASK),
            AUTHENTICATED,
            "note.read(user_id, task_id)",
            "`note` is not declared",
        ),
        (
            Some(TASK),
            AUTHENTICATED,
            "task.delete(user_id, task_id)",
            "no action `delete`; it declares `read`, `write`",
        ),
        (
            Some(TASK),
            AUTHENTICATED,
            "in_handlr",
            "expected `resource.action(keys)`",
        ),
        // Keys that do not identify the resource.
        (
            Some(TASK),
            AUTHENTICATED,
            "task.read(user_id)",
            "does not give the key `task_id`",
        ),
        (
            Some(TASK),
            AUTHENTICATED,
            "task.read()",
            "does not give the key `user_id`, `task_id`",
        ),
        (
            Some(TASK),
            AUTHENTICATED,
            "task.read(user_id, task_id, id)",
            "has no key `id`",
        ),
        (
            Some(TASK),
            AUTHENTICATED,
            "task.read(user_id, task_id, task_id: id)",
            "key `task_id` is given more than once",
        ),
        // Values the endpoint does not have before the body is read.
        (
            Some(TASK),
            AUTHENTICATED,
            "task.read(user_id, task_id: other)",
            "must come from a parameter",
        ),
        (
            Some(TASK),
            AUTHENTICATED,
            "task.read(user_id, task_id: id.inner)",
            "must come from a parameter",
        ),
        (
            Some(TASK),
            AUTHENTICATED,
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
        rules_with(Some(TASK), AUTHENTICATED, Some(access), true).expect(access);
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
        let error = refusal(Some(resources), AUTHENTICATED, Some("in_handler"));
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
    assert!(hook(AUTHENTICATED).contains("user : & auth :: AuthenticatedUser"));
    assert!(hook(Optional).contains("caller : & auth :: Caller"));
}

/// Neither trait item may ever get a default: that would let a service compile without a policy.
#[test]
fn trait_items_have_no_defaults() {
    let runtime = quote! { auth };
    for style in [HookStyle::AsyncTrait, HookStyle::ReturnsFuture] {
        let items = rules(Some(TASK), AUTHENTICATED, Some("in_handler"))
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
    let options = options("access: r#type.r#move(user_id)").unwrap();
    let rules = rules(
        Some(resources),
        AUTHENTICATED,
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
        rules
            .spec_access(Guard {
                caller: AUTHENTICATED,
                options: &options,
            })
            .to_string(),
        quote! { ::std::option::Option::Some(("type", "move")) }.to_string()
    );
}

const TENANCY: &str =
    "tenancy: required, resources: { task(user_id: String, task_id: String): [read, write] }";
const CHECK: &str = "access: task.read(user_id, task_id)";

#[test]
fn accepts_each_form_of_tenancy() {
    for (caller, options) in [
        (AUTHENTICATED, CHECK),
        (AUTHENTICATED, "access: in_handler"),
        (AUTHENTICATED, "access: in_handler, tenant: none"),
        (SIGNED_IN, "tenant: none, access: in_handler"),
        (Optional, "tenant: none, access: in_handler"),
        (Unidentified, ""),
    ] {
        rules_from(TENANCY, caller, options, false).expect(options);
    }
    // Tenancy does not need resources.
    rules_from("tenancy: required", AUTHENTICATED, "", false).expect("no resources");
}

#[test]
fn refuses_tenancy_that_would_not_be_enforced() {
    let cases = [
        (TENANCY, Optional, "access: in_handler", "has no tenant"),
        (TENANCY, Optional, CHECK, "has no tenant"),
        (TENANCY, Unidentified, "tenant: none", "never has a tenant"),
        (
            "",
            AUTHENTICATED,
            "tenant: none",
            "needs `tenancy: required`",
        ),
        (
            "tenancy: optional",
            AUTHENTICATED,
            "",
            "expected `required`",
        ),
        ("tenancy: true", AUTHENTICATED, "", "expected identifier"),
        (
            "tenancy: required",
            AUTHENTICATED,
            "tenant: required",
            "expected `none`",
        ),
        (
            "tenancy: required, tenancy: required",
            AUTHENTICATED,
            "",
            "`tenancy` is given more than once",
        ),
        (
            "tenancy: required",
            AUTHENTICATED,
            "tenant: none, tenant: none",
            "`tenant` is given more than once",
        ),
    ];
    for (fields, caller, options, expected) in cases {
        let error = rules_from(fields, caller, options, false)
            .expect_err(expected)
            .to_string();
        assert!(error.contains(expected), "{fields} / {options}: {error}");
    }

    let options = format!("tenant: none, {CHECK}");
    for caller in [AUTHENTICATED, SIGNED_IN, Optional] {
        let error = rules_from(TENANCY, caller, &options, false).unwrap_err();
        assert!(error.to_string().contains("cannot check one"), "{error}");
    }
}

/// The statements and arguments generated for one operation.
fn checks(fields: &str, caller: CallerKind, text: &str) -> [String; 3] {
    let rules = rules_from(fields, caller, text, false).unwrap();
    let options = options(text).unwrap();
    let guard = Guard {
        caller,
        options: &options,
    };
    let checks = rules.enforce(
        guard,
        Enforcement {
            runtime: &quote! { auth },
            service: quote! { service },
            operation: "op",
            caller: quote! { caller },
            parameter: &|name| quote! { #name },
            request: None,
            deny: &|error| quote! { return deny(#error); },
        },
    );
    [checks.tenant, checks.access, checks.arguments].map(|tokens| tokens.to_string())
}

/// Permissions granted in a tenant count only where the tenant is required.
#[test]
fn every_operation_that_requires_a_permission_settles_the_tenant() {
    let cases = [
        ("tenancy: required", AUTHENTICATED, "", "require_tenant"),
        ("tenancy: required", SIGNED_IN, "", "require_tenant"),
        (
            "tenancy: required",
            AUTHENTICATED,
            "tenant: none",
            "refuse_tenant",
        ),
        ("", AUTHENTICATED, "", "refuse_tenant"),
        // No permission is required, or no session is read.
        ("tenancy: required", SIGNED_IN, "tenant: none", ""),
        ("tenancy: required", Optional, "tenant: none", ""),
        ("tenancy: required", Unidentified, "", ""),
        ("", SIGNED_IN, "", ""),
        ("", Optional, "", ""),
        ("", Unidentified, "", ""),
    ];
    for (fields, caller, options, expected) in cases {
        let [tenant, _, arguments] = checks(fields, caller, options);
        let case = format!("{fields} / {caller:?} / {options}");
        if expected.is_empty() {
            assert!(tenant.is_empty(), "{case}: {tenant}");
        } else {
            assert!(tenant.contains(expected), "{case}: {tenant}");
            assert!(tenant.contains("return deny"), "{case}: {tenant}");
        }
        assert_eq!(
            arguments.contains("__ras_tenant"),
            expected == "require_tenant",
            "{case}: {arguments}"
        );
    }
}

#[test]
fn a_resource_is_confirmed_only_in_a_service_with_tenancy() {
    let [_, access, arguments] = checks(TENANCY, AUTHENTICATED, CHECK);
    assert!(
        access.contains("confirm_tenant (resource , __ras_tenant)"),
        "{access}"
    );
    assert_eq!(arguments, "__ras_tenant , __ras_resource ,");

    let without = TENANCY.trim_start_matches("tenancy: required, ");
    let [_, access, arguments] = checks(without, AUTHENTICATED, CHECK);
    assert!(!access.contains("tenant"), "{access}");
    assert_eq!(arguments, "__ras_resource ,");
}

#[test]
fn the_trait_of_a_service_with_tenancy_asks_for_the_owner_of_a_resource() {
    let runtime = quote! { auth };
    let items = |fields| {
        rules_from(fields, AUTHENTICATED, CHECK, false)
            .unwrap()
            .trait_items(&runtime, HookStyle::AsyncTrait)
            .to_string()
    };
    let with = items(TENANCY);
    assert!(
        with.contains("type Task : Send + auth :: TenantOwned ;"),
        "{with}"
    );
    assert!(
        with.contains("tenant : & auth :: TenantId , action"),
        "{with}"
    );
    let without = items(TENANCY.trim_start_matches("tenancy: required, "));
    assert!(!without.contains("tenant"), "{without}");
}
