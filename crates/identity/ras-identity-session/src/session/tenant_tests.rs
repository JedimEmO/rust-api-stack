use super::*;
use crate::{JwksAuthProvider, JwtAuthProvider, SessionValidator};
use ras_auth_core::{AuthError, AuthProvider};
use ras_identity_core::{IdentityResult, StaticPermissions, VerifiedIdentity};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

const SECRET: &str = "f27929932dc7269b950dc1e5c064111f105c67036a7386ca";

/// Accepts any payload as `{"user": <subject>}`.
pub(super) struct AnyUser;

#[async_trait::async_trait]
impl IdentityProvider for AnyUser {
    fn provider_id(&self) -> &str {
        "any"
    }

    async fn verify(&self, payload: serde_json::Value) -> IdentityResult<VerifiedIdentity> {
        Ok(VerifiedIdentity {
            provider_id: "any".to_string(),
            subject: payload["user"].as_str().unwrap().to_string(),
            email: None,
            display_name: None,
            metadata: Some(serde_json::json!({ "tenant": "forged" })),
        })
    }
}

/// Memberships as `(user, tenant) -> permissions`. With `gate`, every lookup reads its answer,
/// announces itself and then waits.
#[derive(Default)]
pub(super) struct Members {
    rows: Mutex<HashMap<(String, String), Vec<String>>>,
    pub(super) gate: Option<(Notify, Notify)>,
    lookups: AtomicUsize,
}

impl Members {
    pub(super) fn set(&self, user: &str, tenant: &str, permissions: &[&str]) {
        self.rows.lock().unwrap().insert(
            (user.to_string(), tenant.to_string()),
            permissions.iter().map(|p| p.to_string()).collect(),
        );
    }

    pub(super) fn remove(&self, user: &str, tenant: &str) {
        let key = (user.to_string(), tenant.to_string());
        self.rows.lock().unwrap().remove(&key);
    }
}

#[async_trait::async_trait]
impl TenantPermissions for Members {
    async fn tenant_permissions(
        &self,
        user_id: &str,
        tenant: &str,
    ) -> IdentityResult<Option<Vec<String>>> {
        let key = (user_id.to_string(), tenant.to_string());
        let answer = self.rows.lock().unwrap().get(&key).cloned();
        let first = self.lookups.fetch_add(1, Ordering::SeqCst) == 0;
        if let Some((entered, release)) = self.gate.as_ref().filter(|_| first) {
            entered.notify_one();
            release.notified().await;
        }
        Ok(answer)
    }
}

pub(super) fn members() -> Members {
    let members = Members::default();
    members.set("any:alice", "acme", &["admin"]);
    members.set("any:alice", "globex", &["viewer"]);
    members.set("any:bob", "acme", &[]);
    members
}

pub(super) async fn service_with(
    members: Arc<Members>,
    config: SessionConfig,
) -> Arc<SessionService> {
    recorded(members, config).await.0
}

/// A service, and the store it records sessions in.
pub(super) async fn recorded(
    members: Arc<Members>,
    config: SessionConfig,
) -> (Arc<SessionService>, Arc<InMemorySessionStore>) {
    let store = Arc::new(InMemorySessionStore::new());
    let mut service = SessionService::new(config)
        .unwrap()
        .with_permissions(Arc::new(StaticPermissions::new(vec!["platform".into()])))
        .with_tenant_permissions(members);
    if service.store.is_some() {
        service = service.with_session_store(store.clone());
    }
    service.register_provider(Box::new(AnyUser)).await;
    (Arc::new(service), store)
}

pub(super) async fn user_of(service: &SessionService, token: &str) -> AuthenticatedUser {
    let claims = service.verify_session(token).await.unwrap();
    claims.try_into().unwrap()
}

pub(super) fn config() -> SessionConfig {
    SessionConfig::new(SECRET, "ras-test", "ras-test").unwrap()
}

pub(super) async fn sign_in(service: &SessionService, user: &str) -> String {
    let payload = serde_json::json!({ "user": user });
    service.begin_session("any", payload).await.unwrap()
}

pub(super) fn permissions(names: &[&str]) -> HashSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[tokio::test]
async fn switching_gives_the_permissions_of_the_tenant_and_nothing_else() {
    let (service, store) = recorded(Arc::new(members()), config()).await;
    let provider = JwtAuthProvider::new(service.clone());

    let token = sign_in(&service, "alice").await;
    let user = provider.authenticate(token.clone()).await.unwrap();
    assert!(user.tenant.is_none(), "metadata cannot choose a tenant");
    assert_eq!(user.permissions, permissions(&["platform"]));
    let expires = service.verify_session(&token).await.unwrap().exp;

    let mut token = token;
    for (tenant, expected) in [("acme", "admin"), ("globex", "viewer"), ("acme", "admin")] {
        let next = service.switch_tenant(&token, tenant).await.unwrap();
        let user = provider.authenticate(next.clone()).await.unwrap();
        assert_eq!(user.user_id, "any:alice");
        assert_eq!(user.tenant.unwrap().as_str(), tenant);
        assert_eq!(user.permissions, permissions(&[expected]));

        // One session per sign-in, which ends when the first one would have.
        assert!(matches!(
            service.verify_session(&token).await,
            Err(SessionError::SessionNotFound)
        ));
        assert_eq!(store.len(), 1);
        assert_eq!(service.verify_session(&next).await.unwrap().exp, expires);
        token = next;
    }
}

#[tokio::test]
async fn only_members_can_switch_and_a_refusal_keeps_the_session() {
    let service = service_with(Arc::new(members()), config()).await;
    let token = sign_in(&service, "bob").await;
    for tenant in ["globex", "nowhere", "", "ACME", "acme "] {
        assert!(
            matches!(
                service.switch_tenant(&token, tenant).await,
                Err(SessionError::NotATenantMember)
            ),
            "{tenant:?}"
        );
    }
    let claims = service.verify_session(&token).await.unwrap();
    assert!(claims.tenant.is_none());

    // A member without permissions is still a member.
    let token = service.switch_tenant(&token, "acme").await.unwrap();
    let user = user_of(&service, &token).await;
    assert!(user.tenant.is_some() && user.permissions.is_empty());
}

/// An instance of the previous release, or a service that verifies tokens by itself, does not know
/// the tenant claim. It must not read "administrator of acme" as "administrator".
#[tokio::test]
async fn a_verifier_that_does_not_know_tenants_sees_no_permissions() {
    let service = service_with(Arc::new(members()), config()).await;
    let token = sign_in(&service, "alice").await;
    let token = service.switch_tenant(&token, "acme").await.unwrap();

    #[derive(serde::Deserialize)]
    struct OlderClaims {
        sub: String,
        permissions: HashSet<String>,
    }
    let claims: OlderClaims = decode_jwt(&token, SECRET, crate::JwtAlgorithm::HS256).unwrap();
    assert_eq!(claims.sub, "any:alice");
    assert_eq!(claims.permissions, permissions(&[]));
}

#[tokio::test]
async fn without_a_membership_source_every_tenant_is_refused() {
    let service = SessionService::new(config()).unwrap();
    service.register_provider(Box::new(AnyUser)).await;
    let token = sign_in(&service, "alice").await;
    assert!(matches!(
        service.switch_tenant(&token, "acme").await,
        Err(SessionError::NotATenantMember)
    ));
}

#[tokio::test]
async fn an_ended_session_cannot_be_switched() {
    let (service, store) = recorded(Arc::new(members()), config()).await;
    let token = sign_in(&service, "alice").await;
    let user = user_of(&service, &token).await;
    service.end_session(&user).await.unwrap();
    assert!(service.switch_tenant(&token, "acme").await.is_err());
    assert!(store.is_empty());
}

#[tokio::test]
async fn ending_the_sessions_of_a_member_touches_no_other_session() {
    let service = service_with(Arc::new(members()), config()).await;
    let mut tokens = Vec::new();
    for (user, tenant) in [
        ("alice", "acme"),
        ("alice", "acme"),
        ("alice", "globex"),
        ("bob", "acme"),
    ] {
        let token = sign_in(&service, user).await;
        tokens.push(service.switch_tenant(&token, tenant).await.unwrap());
    }
    tokens.push(sign_in(&service, "alice").await);

    let alive = async || {
        let mut alive = Vec::new();
        for token in &tokens {
            alive.push(service.verify_session(token).await.is_ok());
        }
        alive
    };
    let ended = service.end_tenant_sessions("any:alice", "acme").await;
    assert_eq!(ended.unwrap(), 2);
    assert_eq!(alive().await, [false, false, true, true, true]);
    assert_eq!(service.end_user_sessions("any:alice").await.unwrap(), 2);
    assert_eq!(alive().await, [false, false, false, true, false]);
}

pub(super) fn gated() -> Arc<Members> {
    let mut members = members();
    members.gate = Some((Notify::new(), Notify::new()));
    Arc::new(members)
}

/// The lookup reads "admin", then the member is removed and their sessions are ended, then the
/// switch goes on. It must not come back with the permissions it read.
#[tokio::test]
async fn a_member_removed_during_the_switch_does_not_get_a_session() {
    let members = gated();
    let (service, store) = recorded(members.clone(), config()).await;
    let token = sign_in(&service, "alice").await;

    let switch = tokio::spawn({
        let service = service.clone();
        async move { service.switch_tenant(&token, "acme").await }
    });
    let (entered, release) = members.gate.as_ref().unwrap();
    entered.notified().await;
    members.remove("any:alice", "acme");
    let ended = service.end_tenant_sessions("any:alice", "acme").await;
    assert_eq!(
        ended.unwrap(),
        1,
        "the new session is recorded before the lookup"
    );
    release.notify_one();

    let token = switch.await.unwrap().unwrap();
    assert!(matches!(
        service.verify_session(&token).await,
        Err(SessionError::SessionNotFound)
    ));
    assert!(store.is_empty());
}

#[tokio::test]
async fn a_session_ended_during_the_switch_does_not_live_on() {
    let members = gated();
    let (service, store) = recorded(members.clone(), config()).await;
    let token = sign_in(&service, "alice").await;
    let user = user_of(&service, &token).await;

    let switch = tokio::spawn({
        let service = service.clone();
        async move { service.switch_tenant(&token, "acme").await }
    });
    let (entered, release) = members.gate.as_ref().unwrap();
    entered.notified().await;
    service.end_session(&user).await.unwrap();
    release.notify_one();

    assert!(matches!(
        switch.await.unwrap(),
        Err(SessionError::SessionNotFound)
    ));
    assert!(store.is_empty());
}

/// Two clicks on "open acme". One of them wins, and neither signs the user out, also when the
/// user may have a single session.
#[tokio::test]
async fn of_two_switches_of_one_session_exactly_one_succeeds() {
    for limit in [1, 32] {
        let members = gated();
        let config = config().with_max_sessions_per_user(limit);
        let (service, store) = recorded(members.clone(), config).await;
        let token = sign_in(&service, "alice").await;
        let switch = |tenant: &'static str| {
            let (service, token) = (service.clone(), token.clone());
            tokio::spawn(async move { service.switch_tenant(&token, tenant).await })
        };

        let first = switch("acme");
        let (entered, release) = members.gate.as_ref().unwrap();
        entered.notified().await;
        let second = switch("globex").await.unwrap().unwrap();
        release.notify_one();

        assert!(matches!(
            first.await.unwrap(),
            Err(SessionError::SessionNotFound)
        ));
        assert!(service.verify_session(&second).await.is_ok());
        assert_eq!(store.len(), 1, "with a limit of {limit}");
    }
}

#[tokio::test]
async fn a_refused_switch_leaves_nothing_behind() {
    let (service, store) = recorded(Arc::new(members()), config()).await;
    let token = sign_in(&service, "bob").await;
    assert!(service.switch_tenant(&token, "globex").await.is_err());
    assert_eq!(store.len(), 1);
    assert!(service.verify_session(&token).await.is_ok());
}

#[tokio::test]
async fn switching_works_without_a_session_registry() {
    let mut config = config();
    config.enforce_active_sessions = false;
    let service = service_with(Arc::new(members()), config).await;
    let token = sign_in(&service, "alice").await;
    let token = service.switch_tenant(&token, "acme").await.unwrap();
    let user = user_of(&service, &token).await;
    assert_eq!(user.tenant.unwrap().as_str(), "acme");
}

#[tokio::test]
async fn both_auth_providers_read_the_tenant_and_refuse_an_empty_one() {
    let pem = include_bytes!("../../tests/keys/ed25519-a.pem");
    let key = crate::SigningKey::from_pem("k1", SignatureAlgorithm::EdDsa, pem).unwrap();
    let ring = Arc::new(KeyRing::new(key));
    let mut session_config = config();
    session_config.enforce_active_sessions = false;
    let service = Arc::new(SessionService::with_key_ring(session_config, ring.clone()).unwrap());
    service.register_provider(Box::new(AnyUser)).await;
    let token = sign_in(&service, "alice").await;
    let mut claims = service.verify_session(&token).await.unwrap();

    let validator = SessionValidator::new(ring, "ras-test", "ras-test");
    let providers: [Box<dyn AuthProvider>; 2] = [
        Box::new(JwtAuthProvider::new(service.clone())),
        Box::new(JwksAuthProvider::new(validator)),
    ];
    for provider in &providers {
        let mut tenant = TenantClaim {
            id: "acme".to_string(),
            permissions: permissions(&["admin"]),
        };
        claims.tenant = Some(tenant.clone());
        let user = provider.authenticate(service.sign(&claims).unwrap());
        let user = user.await.unwrap();
        assert_eq!(user.tenant.unwrap().as_str(), "acme");
        assert_eq!(user.permissions, permissions(&["admin"]));

        tenant.id.clear();
        claims.tenant = Some(tenant);
        let refused = provider.authenticate(service.sign(&claims).unwrap()).await;
        assert!(matches!(refused, Err(AuthError::InvalidToken)));
    }
}
