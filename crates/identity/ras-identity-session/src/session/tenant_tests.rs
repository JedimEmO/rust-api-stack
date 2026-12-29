use super::*;
use crate::{JwtAuthProvider, validator::JwksAuthProvider, validator::SessionValidator};
use ras_auth_core::{AuthError, AuthProvider};
use ras_identity_core::{IdentityResult, StaticPermissions, VerifiedIdentity};
use std::collections::HashSet;
use std::sync::Mutex;
use tokio::sync::Notify;

const SECRET: &str = "f27929932dc7269b950dc1e5c064111f105c67036a7386ca";

/// Accepts any payload as `{"user": <subject>}`.
struct AnyUser;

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
struct Members {
    rows: Mutex<HashMap<(String, String), Vec<String>>>,
    gate: Option<(Notify, Notify)>,
    lookups: AtomicU64,
}

impl Members {
    fn set(&self, user: &str, tenant: &str, permissions: &[&str]) {
        self.rows.lock().unwrap().insert(
            (user.to_string(), tenant.to_string()),
            permissions.iter().map(|p| p.to_string()).collect(),
        );
    }

    fn remove(&self, user: &str, tenant: &str) {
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

fn members() -> Members {
    let members = Members::default();
    members.set("any:alice", "acme", &["admin"]);
    members.set("any:alice", "globex", &["viewer"]);
    members.set("any:bob", "acme", &[]);
    members
}

async fn service_with(members: Arc<Members>, config: SessionConfig) -> Arc<SessionService> {
    let service = SessionService::new(config)
        .unwrap()
        .with_permissions(Arc::new(StaticPermissions::new(vec!["platform".into()])))
        .with_tenant_permissions(members);
    service.register_provider(Box::new(AnyUser)).await;
    Arc::new(service)
}

fn config() -> SessionConfig {
    SessionConfig::new(SECRET, "ras-test", "ras-test").unwrap()
}

async fn sign_in(service: &SessionService, user: &str) -> String {
    let payload = serde_json::json!({ "user": user });
    service.begin_session("any", payload).await.unwrap()
}

fn permissions(names: &[&str]) -> HashSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[tokio::test]
async fn switching_gives_the_permissions_of_the_tenant_and_nothing_else() {
    let service = service_with(Arc::new(members()), config()).await;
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
        assert_eq!(service.active_session_count().await, 1);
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
    let claims = service.verify_session(&token).await.unwrap();
    assert!(claims.permissions.is_empty());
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
    let service = service_with(Arc::new(members()), config()).await;
    let token = sign_in(&service, "alice").await;
    let jti = service.verify_session(&token).await.unwrap().jti;
    service.end_session(&jti).await;
    assert!(service.switch_tenant(&token, "acme").await.is_err());
    assert_eq!(service.active_session_count().await, 0);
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

    assert_eq!(service.end_tenant_sessions("any:alice", "acme").await, 2);
    let mut alive = Vec::new();
    for token in &tokens {
        alive.push(service.verify_session(token).await.is_ok());
    }
    assert_eq!(alive, [false, false, true, true, true]);
}

fn gated() -> Arc<Members> {
    let mut members = members();
    members.gate = Some((Notify::new(), Notify::new()));
    Arc::new(members)
}

/// The lookup reads "admin", then the member is removed and their sessions are ended, then the
/// switch goes on. It must not come back with the permissions it read.
#[tokio::test]
async fn a_member_removed_during_the_switch_does_not_get_a_session() {
    let members = gated();
    let service = service_with(members.clone(), config()).await;
    let token = sign_in(&service, "alice").await;

    let switch = tokio::spawn({
        let service = service.clone();
        async move { service.switch_tenant(&token, "acme").await }
    });
    let (entered, release) = members.gate.as_ref().unwrap();
    entered.notified().await;
    members.remove("any:alice", "acme");
    assert_eq!(service.end_tenant_sessions("any:alice", "acme").await, 0);
    release.notify_one();

    assert!(matches!(
        switch.await.unwrap(),
        Err(SessionError::NotATenantMember)
    ));
}

#[tokio::test]
async fn a_session_ended_during_the_switch_does_not_live_on() {
    let members = gated();
    let service = service_with(members.clone(), config()).await;
    let token = sign_in(&service, "alice").await;
    let jti = service.verify_session(&token).await.unwrap().jti;

    let switch = tokio::spawn({
        let service = service.clone();
        async move { service.switch_tenant(&token, "acme").await }
    });
    let (entered, release) = members.gate.as_ref().unwrap();
    entered.notified().await;
    service.end_session(&jti).await;
    release.notify_one();

    assert!(matches!(
        switch.await.unwrap(),
        Err(SessionError::SessionNotFound)
    ));
    assert_eq!(service.active_session_count().await, 0);
}

#[tokio::test]
async fn switching_works_without_a_session_registry() {
    let mut config = config();
    config.enforce_active_sessions = false;
    let service = service_with(Arc::new(members()), config).await;
    let token = sign_in(&service, "alice").await;
    let token = service.switch_tenant(&token, "acme").await.unwrap();
    let claims = service.verify_session(&token).await.unwrap();
    assert_eq!(claims.tenant.as_deref(), Some("acme"));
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
        claims.tenant = Some("acme".to_string());
        let user = provider.authenticate(service.sign(&claims).unwrap());
        assert_eq!(user.await.unwrap().tenant.unwrap().as_str(), "acme");

        claims.tenant = Some(String::new());
        let refused = provider.authenticate(service.sign(&claims).unwrap()).await;
        assert!(matches!(refused, Err(AuthError::InvalidToken)));
    }
}
