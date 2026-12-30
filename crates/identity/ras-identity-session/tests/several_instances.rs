//! Several instances of a service, behind one address, with one session store.

use async_trait::async_trait;
use ras_auth_core::{AuthError, AuthProvider, AuthenticatedUser};
use ras_identity_core::{
    IdentityError, IdentityProvider, IdentityResult, TenantPermissions, UserPermissions,
    VerifiedIdentity,
};
use ras_identity_session::*;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const SECRET: &str = "f27929932dc7269b950dc1e5c064111f105c67036a7386ca";
const ED_A: &[u8] = include_bytes!("keys/ed25519-a.pem");
const P256_A: &[u8] = include_bytes!("keys/p256-a.pem");

/// A shared store that can be unreachable.
#[derive(Default)]
struct SharedStore {
    sessions: InMemorySessionStore,
    down: AtomicBool,
}

impl SharedStore {
    fn reach(&self) -> Result<&InMemorySessionStore, SessionError> {
        match self.down.load(Ordering::SeqCst) {
            true => Err(SessionError::unavailable("connection refused")),
            false => Ok(&self.sessions),
        }
    }
}

#[async_trait]
impl SessionStore for SharedStore {
    async fn insert(
        &self,
        session: ActiveSession,
        limit: Option<usize>,
    ) -> Result<(), SessionError> {
        self.reach()?.insert(session, limit).await
    }
    async fn is_active(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError> {
        self.reach()?.is_active(user_id, session_id).await
    }
    async fn extend(&self, user_id: &str, id: &str, expires: i64) -> Result<bool, SessionError> {
        self.reach()?.extend(user_id, id, expires).await
    }
    async fn remove(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError> {
        self.reach()?.remove(user_id, session_id).await
    }
    async fn remove_user(&self, user_id: &str) -> Result<usize, SessionError> {
        self.reach()?.remove_user(user_id).await
    }
    async fn remove_tenant(&self, user_id: &str, tenant: &str) -> Result<usize, SessionError> {
        self.reach()?.remove_tenant(user_id, tenant).await
    }
}

/// Signs in anybody as `{"user": <subject>}`. The user `slow` waits to be let in.
#[derive(Clone, Default)]
struct AnyUser(Arc<(Notify, Notify)>);

#[async_trait]
impl IdentityProvider for AnyUser {
    fn provider_id(&self) -> &str {
        "any"
    }
    async fn verify(&self, payload: serde_json::Value) -> IdentityResult<VerifiedIdentity> {
        let subject = payload["user"].as_str().unwrap().to_string();
        if subject == "slow" {
            self.0.0.notify_one();
            self.0.1.notified().await;
        }
        Ok(VerifiedIdentity {
            provider_id: "any".to_string(),
            subject,
            email: None,
            display_name: None,
            metadata: None,
        })
    }
}

/// The permissions everybody has, in and outside of tenants, as a database would hold them. A
/// lookup reads them, announces itself and waits, when `gate` is set.
#[derive(Default)]
struct Directory {
    permissions: Mutex<Vec<String>>,
    gate: Option<(Notify, Notify)>,
    lookups: AtomicUsize,
    down: AtomicBool,
}

impl Directory {
    fn granting(permissions: &[&str]) -> Self {
        let directory = Self::default();
        directory.set(permissions);
        directory
    }
    fn set(&self, permissions: &[&str]) {
        *self.permissions.lock().unwrap() = permissions.iter().map(|p| p.to_string()).collect();
    }
    async fn read(&self) -> IdentityResult<Vec<String>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err(IdentityError::ProviderError("no database".to_string()));
        }
        let permissions = self.permissions.lock().unwrap().clone();
        if let Some((entered, release)) = &self.gate {
            entered.notify_one();
            release.notified().await;
        }
        Ok(permissions)
    }
}

#[async_trait]
impl UserPermissions for Directory {
    async fn get_permissions(&self, _: &VerifiedIdentity) -> IdentityResult<Vec<String>> {
        self.read().await
    }
}

#[async_trait]
impl TenantPermissions for Directory {
    async fn tenant_permissions(&self, _: &str, _: &str) -> IdentityResult<Option<Vec<String>>> {
        self.read().await.map(Some)
    }
}

struct Cluster {
    store: Arc<SharedStore>,
    directory: Arc<Directory>,
}

impl Cluster {
    fn new(directory: Directory) -> Self {
        Self {
            store: Arc::default(),
            directory: Arc::new(directory),
        }
    }

    /// Starts another instance.
    async fn instance(&self) -> Arc<SessionService> {
        let config = SessionConfig::new(SECRET, "issuer", "audience").unwrap();
        self.start(SessionService::new(config).unwrap()).await
    }

    async fn start(&self, service: SessionService) -> Arc<SessionService> {
        let service = service
            .with_session_store(self.store.clone())
            .with_permissions(self.directory.clone())
            .with_tenant_permissions(self.directory.clone());
        service
            .register_provider(Box::new(AnyUser::default()))
            .await;
        Arc::new(service)
    }
}

async fn sign_in(service: &SessionService, user: &str) -> Result<String, SessionError> {
    service.begin_session("any", json!({ "user": user })).await
}

async fn authenticate(
    service: &Arc<SessionService>,
    token: &str,
) -> Result<AuthenticatedUser, AuthError> {
    let provider = JwtAuthProvider::new(service.clone());
    provider.authenticate(token.to_string()).await
}

#[tokio::test]
async fn a_session_works_and_ends_on_every_instance() {
    let cluster = Cluster::new(Directory::granting(&["read"]));
    let [a, b, c] = [
        cluster.instance().await,
        cluster.instance().await,
        cluster.instance().await,
    ];

    let token = sign_in(&a, "alice").await.unwrap();
    let token = b.switch_tenant(&token, "acme").await.unwrap();
    let user = authenticate(&c, &token).await.unwrap();
    assert_eq!(user.user_id, "any:alice");
    assert_eq!(user.tenant.as_ref().unwrap().as_str(), "acme");

    c.end_session(&user).await.unwrap();
    for instance in [&a, &b, &c] {
        assert!(matches!(
            authenticate(instance, &token).await,
            Err(AuthError::InvalidToken)
        ));
    }

    // An instance that starts later knows the sessions too.
    let token = sign_in(&a, "alice").await.unwrap();
    drop((a, b, c));
    let late = cluster.instance().await;
    assert!(authenticate(&late, &token).await.is_ok());
}

/// Alice's permission is taken away on one instance while she signs in on another. Whichever of
/// the two is first, she does not keep it.
#[tokio::test]
async fn a_sign_in_under_way_does_not_keep_a_permission_that_was_taken_away() {
    let mut directory = Directory::granting(&["admin"]);
    directory.gate = Some((Notify::new(), Notify::new()));
    let cluster = Cluster::new(directory);
    let [a, b] = [cluster.instance().await, cluster.instance().await];

    let sign_in = tokio::spawn(async move { sign_in(&a, "alice").await });
    let (entered, release) = cluster.directory.gate.as_ref().unwrap();
    entered.notified().await;
    cluster.directory.set(&[]);
    assert_eq!(b.end_user_sessions("any:alice").await.unwrap(), 1);
    release.notify_one();

    let token = sign_in.await.unwrap().unwrap();
    assert!(matches!(
        authenticate(&b, &token).await,
        Err(AuthError::InvalidToken)
    ));
}

/// Signs in with a password that a user directory holds. A look at the password announces itself
/// and waits, after it was found right.
struct Passwords {
    current: Mutex<&'static str>,
    verified: Notify,
    go_on: Notify,
}

#[async_trait]
impl IdentityProvider for &'static Passwords {
    fn provider_id(&self) -> &str {
        "any"
    }
    async fn verify(&self, payload: serde_json::Value) -> IdentityResult<VerifiedIdentity> {
        if payload["password"] != *self.current.lock().unwrap() {
            return Err(IdentityError::InvalidCredentials);
        }
        self.verified.notify_one();
        self.go_on.notified().await;
        AnyUser::default().verify(json!({ "user": "alice" })).await
    }
    async fn credential_version(&self, _: &serde_json::Value) -> IdentityResult<Option<String>> {
        Ok(Some(self.current.lock().unwrap().to_string()))
    }
}

/// Whoever knows the old password signs in while it is being changed. The session is recorded after
/// all others ended, so it would stay.
#[tokio::test]
async fn a_sign_in_under_way_does_not_outlive_a_password_change() {
    let passwords: &Passwords = Box::leak(Box::new(Passwords {
        current: Mutex::new("old"),
        verified: Notify::new(),
        go_on: Notify::new(),
    }));
    let cluster = Cluster::new(Directory::granting(&["read"]));
    let service = cluster.instance().await;
    service.register_provider(Box::new(passwords)).await;
    let sign_in = |password: &'static str| {
        let service = service.clone();
        tokio::spawn(async move {
            let payload = json!({ "password": password });
            service.begin_session("any", payload).await
        })
    };

    let attempt = sign_in("old");
    passwords.verified.notified().await;
    *passwords.current.lock().unwrap() = "new";
    assert_eq!(service.end_user_sessions("any:alice").await.unwrap(), 0);
    passwords.go_on.notify_one();
    let refused = attempt.await.unwrap().unwrap_err();
    assert!(!refused.is_outage());
    assert!(cluster.store.sessions.is_empty());

    passwords.go_on.notify_one();
    assert!(sign_in("new").await.unwrap().is_ok());
}

#[tokio::test]
async fn switching_does_not_wait_for_the_revocations_of_others() {
    let mut directory = Directory::granting(&["admin"]);
    directory.gate = Some((Notify::new(), Notify::new()));
    let cluster = Cluster::new(directory);
    let service = cluster.instance().await;
    let (entered, release) = cluster.directory.gate.as_ref().unwrap();
    release.notify_one();
    let token = sign_in(&service, "alice").await.unwrap();
    entered.notified().await;

    let switch = tokio::spawn({
        let service = service.clone();
        async move { service.switch_tenant(&token, "acme").await }
    });
    entered.notified().await;
    let ended = service.end_tenant_sessions("any:bob", "acme").await;
    assert_eq!(ended.unwrap(), 0);
    release.notify_one();
    let token = switch.await.unwrap().unwrap();
    assert!(authenticate(&service, &token).await.is_ok());
    assert_eq!(cluster.directory.lookups.load(Ordering::SeqCst), 2);
}

/// Nobody is let in and nobody is told that their token is bad. `Internal` becomes 503.
#[tokio::test]
async fn an_unreachable_store_is_an_outage_and_not_a_bad_token() {
    let cluster = Cluster::new(Directory::granting(&["read"]));
    let service = cluster.instance().await;
    let token = sign_in(&service, "alice").await.unwrap();
    let user = authenticate(&service, &token).await.unwrap();

    cluster.store.down.store(true, Ordering::SeqCst);
    assert!(matches!(
        authenticate(&service, &token).await,
        Err(AuthError::Internal(_))
    ));
    for failed in [
        sign_in(&service, "alice").await.map(drop),
        service.switch_tenant(&token, "acme").await.map(drop),
        service.renew_session(&token).await.map(drop),
        service.end_session(&user).await,
        service.end_user_sessions("any:alice").await.map(drop),
        service
            .end_tenant_sessions("any:alice", "acme")
            .await
            .map(drop),
    ] {
        assert!(matches!(failed, Err(SessionError::Unavailable(_))));
    }

    cluster.store.down.store(false, Ordering::SeqCst);
    assert!(authenticate(&service, &token).await.is_ok());
}

#[tokio::test]
async fn a_failed_permission_lookup_leaves_no_session_behind() {
    let cluster = Cluster::new(Directory::granting(&["read"]));
    let service = cluster.instance().await;
    let token = sign_in(&service, "alice").await.unwrap();

    cluster.directory.down.store(true, Ordering::SeqCst);
    assert!(sign_in(&service, "alice").await.is_err());
    assert!(service.switch_tenant(&token, "acme").await.is_err());
    assert_eq!(cluster.store.sessions.len(), 1);
    assert!(authenticate(&service, &token).await.is_ok());
}

/// A service that did not issue the token reads the public key and shares the store.
#[tokio::test]
async fn another_service_sees_that_a_session_ended() {
    let cluster = Cluster::new(Directory::granting(&["read"]));
    let key = signing_key("k1", SignatureAlgorithm::EdDsa, ED_A);
    let keys = Arc::new(KeySet::new([key.verification_key()]));
    let issuer = cluster.issuer(&Arc::new(KeyRing::new(key))).await;
    let validator = SessionValidator::new(keys, "issuer", "audience");
    let alone = JwksAuthProvider::new(validator.clone());
    let sharing = JwksAuthProvider::new(validator.with_session_store(cluster.store.clone()));

    let token = sign_in(&issuer, "alice").await.unwrap();
    let user = sharing.authenticate(token.clone()).await.unwrap();
    cluster.store.down.store(true, Ordering::SeqCst);
    assert!(matches!(
        sharing.authenticate(token.clone()).await,
        Err(AuthError::Internal(_))
    ));
    cluster.store.down.store(false, Ordering::SeqCst);

    issuer.end_session(&user).await.unwrap();
    assert!(matches!(
        sharing.authenticate(token.clone()).await,
        Err(AuthError::InvalidToken)
    ));
    assert!(alone.authenticate(token).await.is_ok());
}

/// Rotates the signing key with rolling restarts. Every instance accepts the tokens of every
/// other one, at every step, as long as the new key is published everywhere before one signs
/// with it.
#[tokio::test]
async fn a_key_is_rotated_without_a_refused_token() {
    let cluster = Cluster::new(Directory::granting(&["read"]));
    let old = || signing_key("k1", SignatureAlgorithm::EdDsa, ED_A);
    let new = || signing_key("k2", SignatureAlgorithm::Es256, P256_A);
    let before = Arc::new(KeyRing::new(old()));
    let published = Arc::new(KeyRing::new(old()));
    published.publish(new().verification_key()).unwrap();
    let rotated = Arc::new(KeyRing::new(new()));
    rotated.publish(old().verification_key()).unwrap();

    for step in [[&before, &published], [&published, &rotated]] {
        let [a, b] = [cluster.issuer(step[0]).await, cluster.issuer(step[1]).await];
        for (issuer, other) in [(&a, &b), (&b, &a)] {
            let token = sign_in(issuer, "alice").await.unwrap();
            assert!(authenticate(other, &token).await.is_ok());
        }
    }

    // What happens without the step in the middle.
    let [a, b] = [
        cluster.issuer(&before).await,
        cluster.issuer(&rotated).await,
    ];
    let token = sign_in(&b, "alice").await.unwrap();
    assert!(authenticate(&a, &token).await.is_err());
}

impl Cluster {
    /// Starts an instance that signs with a key ring.
    async fn issuer(&self, ring: &Arc<KeyRing>) -> Arc<SessionService> {
        let config = SessionConfig::new_asymmetric("issuer", "audience").unwrap();
        let service = SessionService::with_key_ring(config, ring.clone()).unwrap();
        self.start(service).await
    }
}

fn signing_key(kid: &str, algorithm: SignatureAlgorithm, pem: &[u8]) -> SigningKey {
    SigningKey::from_pem(kid, algorithm, pem).unwrap()
}

/// An identity provider that hangs holds up its own sign-in and no other.
#[tokio::test]
async fn a_slow_sign_in_does_not_hold_up_others() {
    let cluster = Cluster::new(Directory::granting(&["read"]));
    let service = cluster.instance().await;
    let provider = AnyUser::default();
    service.register_provider(Box::new(provider.clone())).await;
    let slow = tokio::spawn({
        let service = service.clone();
        async move { sign_in(&service, "slow").await }
    });
    provider.0.0.notified().await;

    tokio::time::timeout(Duration::from_secs(5), async {
        service
            .register_provider(Box::new(AnyUser::default()))
            .await;
        sign_in(&service, "alice").await.unwrap();
    })
    .await
    .expect("others wait for the slow provider");
    provider.0.1.notify_one();
    slow.await.unwrap().unwrap();
}
