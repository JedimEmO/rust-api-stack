//! `renew_session`, with the providers and sources of the tenant tests.

use super::tenant_tests::{
    config, gated, members, permissions, recorded, service_with, sign_in, user_of,
};
use super::*;
use ras_identity_core::{IdentityResult, VerifiedIdentity};
use std::sync::Mutex;
use std::time::Duration;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// A permission source with an answer that changes. `None` is a disabled account.
struct Source(Mutex<Option<Vec<String>>>, Mutex<Vec<VerifiedIdentity>>);

#[async_trait::async_trait]
impl UserPermissions for Source {
    async fn get_permissions(&self, identity: &VerifiedIdentity) -> IdentityResult<Vec<String>> {
        self.1.lock().unwrap().push(identity.clone());
        let answer = self.0.lock().unwrap().clone();
        answer.ok_or(IdentityError::InvalidCredentials)
    }
}

/// A token as if the user of `token` had signed in `age` seconds ago, and it expired in `left`.
fn aged(service: &SessionService, claims: &JwtClaims, age: i64, left: i64) -> String {
    let now = unix_now();
    let claims = JwtClaims {
        iat: now - age,
        auth_time: Some(now - age),
        exp: now + left,
        ..claims.clone()
    };
    service.sign(&claims).unwrap()
}

fn assert_near(actual: i64, expected: i64) {
    assert!((actual - expected).abs() <= 5, "{actual} is not {expected}");
}

#[tokio::test]
async fn a_renewed_token_lives_longer_and_belongs_to_the_same_session() {
    let (service, store) = recorded(members().into(), config()).await;
    let first = sign_in(&service, "alice").await;
    let claims = service.verify_session(&first).await.unwrap();
    let old = aged(&service, &claims, DAY / 2, HOUR);

    let new = service.renew_session(&old).await.unwrap();
    let renewed = service.verify_session(&new).await.unwrap();
    assert_near(renewed.exp, unix_now() + DAY);
    assert_near(renewed.iat, unix_now());
    assert_near(renewed.auth_time.unwrap(), unix_now() - DAY / 2);
    assert_eq!((&renewed.sub, &renewed.jti), (&claims.sub, &claims.jti));
    assert_eq!(renewed.metadata, claims.metadata);
    assert_eq!(renewed.permissions, permissions(&["platform"]));

    // The answer got lost, or another tab was faster.
    service.renew_session(&old).await.unwrap();
    assert_eq!(store.len(), 1);

    let user = user_of(&service, &new).await;
    service.end_session(&user).await.unwrap();
    for token in [&old, &new] {
        let renewed = service.renew_session(token).await;
        assert!(matches!(renewed, Err(SessionError::SessionNotFound)));
    }
    assert!(store.is_empty(), "an ended session is not recorded again");
}

#[tokio::test]
async fn renewals_end_with_the_lifetime_of_the_session() {
    let limited = config()
        .with_jwt_ttl(Duration::from_secs(HOUR as u64))
        .with_max_session_lifetime(Duration::from_secs(DAY as u64));
    let service = service_with(members().into(), limited).await;
    let token = sign_in(&service, "alice").await;
    let claims = service.verify_session(&token).await.unwrap();

    for (age, left, expected) in [
        (0, HOUR, HOUR),
        (DAY - 2 * HOUR, 60, HOUR),
        (DAY - HOUR / 2, 60, HOUR / 2),
        // A renewal never makes a token shorter, nor does it bring the time back.
        (DAY - 60, 120, 120),
        (2 * DAY, 120, 120),
    ] {
        let old = aged(&service, &claims, age, left);
        let new = service.renew_session(&old).await.unwrap();
        let new = service.verify_session(&new).await.unwrap();
        assert_near(new.exp, unix_now() + expected);
    }

    let expired = aged(&service, &claims, HOUR, -1);
    let renewed = service.renew_session(&expired).await;
    assert!(matches!(renewed, Err(SessionError::TokenExpired)));

    // Nor does a switch of the tenant start the time again.
    let old = aged(&service, &claims, DAY - HOUR / 2, 60);
    let switched = service.switch_tenant(&old, "acme").await.unwrap();
    let renewed = service.renew_session(&switched).await.unwrap();
    let renewed = service.verify_session(&renewed).await.unwrap();
    assert_near(renewed.exp, unix_now() + HOUR / 2);
}

/// Tokens of earlier versions do not say when the user signed in, but were never renewed either.
#[tokio::test]
async fn a_token_without_a_sign_in_time_counts_from_its_own() {
    let limited = config().with_max_session_lifetime(Duration::from_secs(DAY as u64));
    let service = service_with(members().into(), limited).await;
    let token = sign_in(&service, "alice").await;
    let mut claims = service.verify_session(&token).await.unwrap();
    claims.auth_time = None;
    claims.iat -= DAY - HOUR;
    claims.exp = unix_now() + 60;

    let old = service.sign(&claims).unwrap();
    let new = service.renew_session(&old).await.unwrap();
    let new = service.verify_session(&new).await.unwrap();
    assert_near(new.exp, unix_now() + HOUR);
    assert_eq!(new.auth_time, Some(claims.iat));
}

#[tokio::test]
async fn a_renewal_looks_the_permissions_up_again() {
    let source = Source(Mutex::new(Some(vec!["old".into()])), Mutex::default());
    let source = Arc::new(source);
    let members = Arc::new(members());
    let mut service = SessionService::new(config())
        .unwrap()
        .with_tenant_permissions(members.clone());
    service.set_permissions_provider(source.clone());
    service
        .register_provider(Box::new(super::tenant_tests::AnyUser))
        .await;

    let token = sign_in(&service, "alice").await;
    let tenant = sign_in(&service, "alice").await;
    let tenant = service.switch_tenant(&tenant, "acme").await.unwrap();

    *source.0.lock().unwrap() = Some(vec!["new".into()]);
    members.set("any:alice", "acme", &["reader"]);
    for (token, expected) in [(&token, "new"), (&tenant, "reader")] {
        let renewed = service.renew_session(token).await.unwrap();
        let user = user_of(&service, &renewed).await;
        assert_eq!(user.permissions, permissions(&[expected]));
    }
    let asked = source.1.lock().unwrap().clone();
    for identity in &asked {
        assert_eq!(identity.subject, "alice");
        assert_eq!(identity.metadata, asked[0].metadata);
    }

    members.remove("any:alice", "acme");
    let renewed = service.renew_session(&tenant).await;
    assert!(matches!(renewed, Err(SessionError::NotATenantMember)));
    members.set("any:alice", "acme", &["reader"]);

    // The account was disabled, and nobody ended its sessions.
    *source.0.lock().unwrap() = None;
    for token in [&token, &tenant] {
        assert!(service.renew_session(token).await.is_err());
        let before = service.verify_session(token).await;
        assert!(before.is_ok(), "a refused renewal changes nothing");
    }
}

/// The lookup reads the old permissions, then they are taken away and the sessions ended, then the
/// renewal goes on.
#[tokio::test]
async fn a_session_that_ends_during_its_renewal_stays_ended() {
    let members = gated();
    let (service, store) = recorded(members.clone(), config()).await;
    let token = sign_in(&service, "alice").await;
    let mut claims = service.verify_session(&token).await.unwrap();
    claims.tenant = Some(TenantClaim {
        id: "acme".to_string(),
        permissions: HashSet::new(),
    });
    let token = service.sign(&claims).unwrap();

    let renewal = tokio::spawn({
        let service = service.clone();
        async move { service.renew_session(&token).await }
    });
    let (entered, release) = members.gate.as_ref().unwrap();
    entered.notified().await;
    service.end_user_sessions("any:alice").await.unwrap();
    release.notify_one();

    let renewed = renewal.await.unwrap();
    assert!(matches!(renewed, Err(SessionError::SessionNotFound)));
    assert!(store.is_empty());
}

#[tokio::test]
async fn a_service_that_cannot_end_a_session_does_not_renew_one() {
    let unrecorded = SessionConfig {
        enforce_active_sessions: false,
        ..config()
    };
    let service = service_with(members().into(), unrecorded).await;
    let token = sign_in(&service, "alice").await;
    let renewed = service.renew_session(&token).await;
    assert!(matches!(renewed, Err(SessionError::InvalidConfig(_))));
}
