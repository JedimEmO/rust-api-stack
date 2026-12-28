//! Tests for the bidirectional macro generation

use crate::{AuthRequirement, BidirectionalServiceDefinition, generate_service_code};

#[test]
fn test_macro_compiles() {
    // This is a basic compilation test to ensure the macro expands without syntax errors
    let input = r#"{
            service_name: TestService,
            client_to_server: [
                UNAUTHORIZED test_method(String) -> String,
                WITH_PERMISSIONS(["admin"]) admin_method(u32) -> bool,
            ],
            server_to_client: [
                user_notification(String),
                status_update(u32),
            ],
            server_to_client_calls: [
            ]
        }"#;

    // Parse the macro input
    let parsed: BidirectionalServiceDefinition = syn::parse_str(input).unwrap();

    // Verify parsing worked correctly
    assert_eq!(parsed.service_name.to_string(), "TestService");
    assert_eq!(parsed.client_to_server.len(), 2);
    assert_eq!(parsed.server_to_client.len(), 2);

    // Generate code
    let generated = generate_service_code(parsed);
    assert!(generated.is_ok());
}

#[test]
fn test_simple_parsing() {
    let input = r#"{
            service_name: SimpleService,
            client_to_server: [
                UNAUTHORIZED hello(String) -> String,
            ],
            server_to_client: [
                notification(u32),
            ],
            server_to_client_calls: [
            ]
        }"#;

    let parsed: BidirectionalServiceDefinition = syn::parse_str(input).unwrap();
    assert_eq!(parsed.service_name.to_string(), "SimpleService");
    assert_eq!(parsed.client_to_server.len(), 1);
    assert_eq!(parsed.server_to_client.len(), 1);
}

#[test]
fn test_permission_parsing() {
    let input = r#"{
            service_name: PermissionService,
            client_to_server: [
                WITH_PERMISSIONS(["admin", "write"] | ["super_admin"]) complex_method(String) -> String,
            ],
            server_to_client: [],
            server_to_client_calls: [
            ]
        }"#;

    let parsed: BidirectionalServiceDefinition = syn::parse_str(input).unwrap();

    if let AuthRequirement::WithPermissions(groups) = &parsed.client_to_server[0].auth {
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0], vec!["admin", "write"]);
        assert_eq!(groups[1], vec!["super_admin"]);
    } else {
        panic!("Expected WithPermissions auth requirement");
    }
}

#[test]
fn test_server_to_client_calls_parse_without_auth_prefix() {
    let input = r#"{
            service_name: CallbackService,
            client_to_server: [],
            server_to_client: [],
            server_to_client_calls: [
                get_status(String) -> bool,
            ]
        }"#;

    let parsed: BidirectionalServiceDefinition = syn::parse_str(input).unwrap();

    assert_eq!(parsed.server_to_client_calls.len(), 1);
    assert_eq!(
        parsed.server_to_client_calls[0].name.to_string(),
        "get_status"
    );
    assert!(matches!(
        parsed.server_to_client_calls[0].auth,
        AuthRequirement::Unauthorized
    ));
}

#[test]
fn test_optional_auth_parses_on_client_to_server() {
    let input = r#"{
            service_name: Demo,
            client_to_server: [
                OPTIONAL_AUTH whoami(String) -> String,
            ],
            server_to_client: [],
            server_to_client_calls: []
        }"#;

    let parsed: BidirectionalServiceDefinition = syn::parse_str(input).unwrap();
    assert!(matches!(
        parsed.client_to_server[0].auth,
        AuthRequirement::OptionalAuth
    ));
}

#[test]
fn test_optional_auth_rejected_on_server_to_client_calls() {
    // OPTIONAL_AUTH has no inbound caller on an outbound call, so it must be a
    // hard parse error rather than silently behaving like UNAUTHORIZED.
    let input = r#"{
            service_name: Demo,
            client_to_server: [],
            server_to_client: [],
            server_to_client_calls: [
                OPTIONAL_AUTH get_status(String) -> bool,
            ]
        }"#;

    let err = syn::parse_str::<BidirectionalServiceDefinition>(input)
        .expect_err("OPTIONAL_AUTH must be rejected on server_to_client calls");
    assert!(
        err.to_string().contains("OPTIONAL_AUTH is not supported"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_with_permissions_rejected_on_server_to_client_calls() {
    // The server makes the call, so no inbound caller exists to check. Accepting
    // the keyword would promise a check that never runs.
    let input = r#"{
            service_name: Demo,
            client_to_server: [],
            server_to_client: [],
            server_to_client_calls: [
                WITH_PERMISSIONS(["admin"]) get_status(String) -> bool,
            ]
        }"#;

    let err = syn::parse_str::<BidirectionalServiceDefinition>(input)
        .expect_err("WITH_PERMISSIONS must be rejected on server_to_client calls");
    assert!(
        err.to_string()
            .contains("WITH_PERMISSIONS is not supported"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_unauthorized_and_bare_server_to_client_calls_parse() {
    let input = r#"{
            service_name: Demo,
            client_to_server: [],
            server_to_client: [],
            server_to_client_calls: [
                get_status(String) -> bool,
                UNAUTHORIZED get_version(()) -> String,
            ]
        }"#;

    let parsed: BidirectionalServiceDefinition = syn::parse_str(input).unwrap();
    assert_eq!(parsed.server_to_client_calls.len(), 2);
}

fn parse_with(service_fields: &str, method: &str, server_call: &str) -> syn::Result<()> {
    syn::parse_str::<BidirectionalServiceDefinition>(&format!(
        r#"{{
            service_name: Board,
            {service_fields}
            client_to_server: [{method}],
            server_to_client: [],
            server_to_client_calls: [{server_call}]
        }}"#
    ))
    .map(|_| ())
}

#[test]
fn access_is_refused_where_it_would_not_be_enforced() {
    const RESOURCES: &str = "resources: { task(id: u32): [read] },";
    const GET: &str = r#"WITH_PERMISSIONS(["user"]) get(u32) -> u32"#;
    let checked = format!("{GET} {{ access: task.read(id: self) }}");

    parse_with(RESOURCES, &checked, "ask(u32) -> u32").expect("checked");
    parse_with(&format!("feature_gated: true, {RESOURCES}"), &checked, "").expect("either order");
    parse_with(&format!("{RESOURCES} feature_gated: true,"), &checked, "").expect("either order");
    parse_with("", GET, "").expect("a service without resources is unchanged");

    let twice = format!("{RESOURCES} {RESOURCES}");
    let access_twice = format!("{GET} {{ access: in_handler, access: permission_only }}");
    let cases = [
        (RESOURCES, GET, "", "does not say how access"),
        ("", &*checked, "", "needs a `resources"),
        (
            &*twice,
            &*checked,
            "",
            "`resources` is given more than once",
        ),
        (
            RESOURCES,
            &*access_twice,
            "",
            "`access` is given more than once",
        ),
        (
            RESOURCES,
            "",
            "ask(u32) -> u32 { access: task.read(id: self) }",
            "has no caller",
        ),
        (
            RESOURCES,
            "OPTIONAL_AUTH get(u32) -> u32 { acess: in_handler }",
            "",
            "Expected access",
        ),
    ];
    for (fields, method, call, expected) in cases {
        let error = parse_with(fields, method, call).unwrap_err().to_string();
        assert!(
            error.contains(expected),
            "{fields} {method} {call}: {error}"
        );
    }
}
