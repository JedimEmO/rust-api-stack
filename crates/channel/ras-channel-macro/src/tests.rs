//! The syntax, and the definitions it refuses.

use crate::{expand, parser::ServiceDefinition};

/// A service with this list of channels and these other fields.
fn service(fields: &str, channels: &str) -> syn::Result<String> {
    let source =
        format!("{{ service_name: Live, base_path: \"/api\", {fields} channels: [{channels}] }}");
    syn::parse_str::<ServiceDefinition>(&source).map(|service| expand(&service).to_string())
}

const BOARD: &str = "resources: { board(id: String): [read, write] },";

#[track_caller]
fn refuses(fields: &str, channels: &str, message: &str) {
    match service(fields, channels) {
        Ok(_) => panic!("accepted: {channels}"),
        Err(error) => {
            let error = error.to_string();
            assert!(error.contains(message), "{channels}\n  gave: {error}");
        }
    }
}

#[track_caller]
fn accepts(fields: &str, channels: &str) -> String {
    let code = service(fields, channels).unwrap_or_else(|error| panic!("{channels}\n  {error}"));
    syn::parse_file(&code).unwrap_or_else(|error| panic!("{channels}\n  {error}"));
    code
}

#[test]
fn a_message_fits_the_auth_of_its_channel() {
    let channel = |outer: &str, inner: &str| {
        format!("{outer} chat: chat {{ receive: [{inner} Say(String)], send: Event }}")
    };
    let (none, optional, signed_in) = ("UNAUTHORIZED", "OPTIONAL_AUTH", "WITH_PERMISSIONS([])");
    for (outer, inner) in [
        (none, none),
        (optional, optional),
        (optional, signed_in),
        (signed_in, signed_in),
    ] {
        accepts("", &channel(outer, inner));
    }
    refuses("", &channel(none, optional), "does not know who sends this");
    refuses(
        "",
        &channel(none, signed_in),
        "does not know who sends this",
    );
    refuses("", &channel(optional, none), "write OPTIONAL_AUTH");
    refuses("", &channel(signed_in, none), "write WITH_PERMISSIONS([])");
    refuses(
        "",
        &channel(signed_in, optional),
        "write WITH_PERMISSIONS([])",
    );
}

#[test]
fn a_service_with_resources_states_the_access_of_every_channel_and_message() {
    let channel = |access: &str, message_access: &str| {
        format!(
            "WITH_PERMISSIONS([\"read\"]) board: boards/{{id: String}} {{ {access} \
             receive: [WITH_PERMISSIONS([\"write\"]) Move(Card) {message_access}], send: Event }}"
        )
    };
    let read = "access: board.read(id),";
    for message in [
        "{ access: board.write(id) }",
        "{ access: board.write(id: message.board) }",
        "{ access: board.write(id: message) }",
        "{ access: channel }",
        "{ access: channel, }",
        "{ access: in_handler }",
        "{ access: permission_only }",
    ] {
        accepts(BOARD, &channel(read, message));
    }
    refuses(BOARD, &channel(read, ""), "`access: channel`");
    refuses(
        BOARD,
        &channel("", "{ access: channel }"),
        "`access` option on the channel",
    );
    refuses(BOARD, &channel("", "{ access: in_handler }"), "`board`");
    refuses(
        BOARD,
        &channel(read, "{ access: board.write(id: card) }"),
        "a parameter of the channel, or from the message",
    );
    refuses(
        BOARD,
        &channel(read, "{ access: board.write(id: self) }"),
        "write `message` for the message itself",
    );
    refuses(
        BOARD,
        &channel(read, "{ access: board.erase(id) }"),
        "erase",
    );
    refuses(
        BOARD,
        &channel(read, "{ tenant: none }"),
        "the tenant of its channel",
    );
    refuses(
        BOARD,
        &channel(read, "{ access: channel, tenant: none }"),
        "no other options",
    );
    // The message is not there yet when the channel opens.
    refuses(
        BOARD,
        &channel(
            "access: board.read(id: message.board),",
            "{ access: channel }",
        ),
        "a parameter of this endpoint",
    );
}

#[test]
fn a_resource_may_be_called_channel() {
    accepts(
        "resources: { channel(id: String): [read] },",
        "WITH_PERMISSIONS([]) room: rooms/{id: String} { access: channel.read(id), \
         receive: [WITH_PERMISSIONS([]) Say { access: channel.read(id) }], send: Event }",
    );
}

#[test]
fn a_malformed_definition_says_what_is_wrong() {
    for (channel, message) in [
        ("UNAUTHORIZED chat: chat { }", "needs `send`"),
        (
            "UNAUTHORIZED chat: chat { receive: [], send: Event }",
            "leave out `receive`",
        ),
        (
            "UNAUTHORIZED chat: chat { send: Event, versions: [] }",
            "expected access, tenant",
        ),
        ("ANYONE chat: chat { send: Event }", "expected UNAUTHORIZED"),
        (
            "WITH_PERMISSIONS([\"a\"] | []) chat: chat { send: Event }",
            "every signed-in user",
        ),
        ("WITH_PERMISSIONS() chat: chat { send: Event }", ""),
        (
            "UNAUTHORIZED chat: chat/{message: String} { send: Event }",
            "use another name",
        ),
        (
            "UNAUTHORIZED chat: chat { receive: [UNAUTHORIZED Say(String, String)], send: Event }",
            "one payload type",
        ),
        (
            "#[inline] UNAUTHORIZED chat: chat { send: Event }",
            "only these attributes",
        ),
    ] {
        refuses("", channel, message);
    }
    refuses("color: red,", "", "expected service_name");
    let base = |path: &str| {
        syn::parse_str::<ServiceDefinition>(&format!(
            "{{ service_name: Live, base_path: \"{path}\", channels: [] }}"
        ))
        .map(|service| service.base_path)
    };
    assert_eq!(base("/api/").unwrap(), "/api");
    assert_eq!(base("/").unwrap(), "");
    for path in ["api", "", "/{tenant}", "/a?b"] {
        assert!(base(path).is_err(), "{path}");
    }
}

#[test]
fn two_channels_or_messages_cannot_share_a_name_or_a_path() {
    let two = |first: &str, second: &str| {
        format!("UNAUTHORIZED {first} {{ send: Event }}, UNAUTHORIZED {second} {{ send: Event }}")
    };
    accepts("", &two("a: x/{id: String}", "b: x/{id: String}/y"));
    refuses("", &two("a: x", "a: y"), "`a`");
    refuses(
        "",
        &two("a: x/{id: String}", "b: x/{other: String}"),
        "same path",
    );
    refuses("", &two("a_b: x", "a__b: y"), "same names");
    refuses(
        "",
        "UNAUTHORIZED a: x { receive: [UNAUTHORIZED Say, UNAUTHORIZED Say], send: Event }",
        "`Say`",
    );
    refuses(
        "",
        "UNAUTHORIZED a: x/{id: String}/{id: String} { send: Event }",
        "`id`",
    );
}

#[test]
fn feature_gates_move_to_the_invoking_crate() {
    let channel = "UNAUTHORIZED chat: chat { send: Event }";
    let gated = accepts("feature_gated: true,", channel);
    assert!(gated.contains("feature = \"server\""));
    assert!(gated.contains("feature = \"client\""));
    assert!(!accepts("", channel).contains("feature ="));
}
