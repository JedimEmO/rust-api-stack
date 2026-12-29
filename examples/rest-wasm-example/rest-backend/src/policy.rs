//! Who may use which task list.
//!
//! The rules take plain values and do no I/O, so they are tested without a server. The generated
//! `authorize_task_list` method in `main.rs` calls them.

use ras_auth_core::{AccessError, AccessResult, AuthenticatedUser};
use rest_api::UserServiceTaskListAction as Action;

/// A user may read and write their own list. An admin may also read every other list.
///
/// Anybody else gets `NotFound`, so the answer does not say whether the user exists.
pub fn task_list(user: &AuthenticatedUser, action: Action, owner: &str) -> AccessResult<()> {
    if user.user_id == owner {
        return Ok(());
    }
    let is_admin = user.permissions.contains("admin");
    match action {
        Action::Read if is_admin => Ok(()),
        Action::Write if is_admin => Err(AccessError::Forbidden),
        Action::Read | Action::Write => Err(AccessError::NotFound),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(user_id: &str, permission: &str) -> AuthenticatedUser {
        AuthenticatedUser {
            user_id: user_id.to_string(),
            permissions: [permission.to_string()].into(),
            tenant: None,
            metadata: None,
        }
    }

    #[test]
    fn owners_use_their_own_list_only() {
        let john = user("1", "user");
        for action in [Action::Read, Action::Write] {
            assert!(task_list(&john, action, "1").is_ok());
            assert!(matches!(
                task_list(&john, action, "2"),
                Err(AccessError::NotFound)
            ));
        }
    }

    #[test]
    fn admins_read_every_list_and_write_their_own() {
        let admin = user("2", "admin");
        assert!(task_list(&admin, Action::Read, "1").is_ok());
        assert!(matches!(
            task_list(&admin, Action::Write, "1"),
            Err(AccessError::Forbidden)
        ));
        assert!(task_list(&admin, Action::Write, "2").is_ok());
    }
}
