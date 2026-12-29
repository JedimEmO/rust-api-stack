//! The permission manifest of a channel service.
#![cfg(feature = "permissions")]

mod support;

use ras_permission_manifest::{
    AccessInfo, AuthRequirementInfo, OperationKind, OperationPermissions, TenantInfo,
    TransportKind, WireTarget,
};
use support::*;

fn operation(id: &str) -> OperationPermissions {
    let manifest = generate_live_permission_manifest();
    let mut operations = manifest.operations.into_iter();
    operations
        .find(|operation| operation.operation_id == id)
        .unwrap_or_else(|| panic!("no operation {id}"))
}

#[test]
fn a_channel_and_each_of_its_messages_has_an_entry() {
    let manifest = generate_live_permission_manifest();
    assert_eq!(manifest.service_name, "Live");
    assert_eq!(manifest.transport, TransportKind::Channel);
    // Five channels, and 6 + 1 + 2 + 0 + 1 messages.
    assert_eq!(manifest.operations.len(), 15);

    let checked = |action: &str| AccessInfo::Checked {
        resource: "board".to_string(),
        action: action.to_string(),
    };
    let path = "/api/boards/{board_id}/live/{view}".to_string();

    let board = operation("Live.board");
    assert_eq!(board.kind, OperationKind::Channel);
    assert_eq!(board.access, checked("read"));
    assert_eq!(board.tenant, TenantInfo::Required);
    let wire = WireTarget::Channel {
        path: path.clone(),
        message: None,
    };
    assert_eq!(board.wire, wire);

    let moved = operation("Live.board.Move");
    assert_eq!(moved.kind, OperationKind::ChannelMessage);
    assert_eq!(moved.access, checked("write"));
    let wire = WireTarget::Channel {
        path,
        message: Some("Move".to_string()),
    };
    assert_eq!(moved.wire, wire);
    assert!(matches!(moved.auth, AuthRequirementInfo::Permissions { any_of } if any_of.len() == 2));

    // A message that relies on its channel has the check of the channel.
    let cursor = operation("Live.board.Cursor");
    assert_eq!(cursor.access, checked("read"));
    assert_eq!(cursor.auth, AuthRequirementInfo::Authenticated);
    assert_eq!(
        operation("Live.board.Clear").access,
        AccessInfo::PermissionOnly
    );
    assert_eq!(operation("Live.profile.Audit").tenant, TenantInfo::Exempt);
    assert_eq!(operation("Live.lobby").auth, AuthRequirementInfo::Optional);
    assert_eq!(operation("Live.clock").auth, AuthRequirementInfo::Public);
}

#[test]
fn permissions_and_requirements_are_constants() {
    use live_permissions::{ADMIN, BOARD_READ, operations};
    assert_eq!(BOARD_READ.as_str(), "board:read");
    assert_eq!(ADMIN.as_str(), "admin");
    assert_eq!(
        operations::BOARD_MOVE.any_of,
        [&["board:write"][..], &["admin"][..]]
    );
}
