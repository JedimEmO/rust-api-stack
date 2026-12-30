//! Sessions signed with a key ring, and their validation through a JWKS.

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use ras_auth_core::{AuthError, AuthProvider};
use ras_identity_core::{IdentityProvider, IdentityResult, VerifiedIdentity};
use ras_identity_session::{
    HttpClient, HttpClientError, JwksAuthProvider, JwtClaims, KeyRing, RemoteJwks, SessionConfig,
    SessionError, SessionService, SessionValidator, SignatureAlgorithm, SigningKey,
};
use serde_json::json;
use sha2::Sha256;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const ED_A: &[u8] = include_bytes!("keys/ed25519-a.pem");
const ED_A_PUBLIC: &[u8] = include_bytes!("keys/ed25519-a.pub.pem");
const P256_A: &[u8] = include_bytes!("keys/p256-a.pem");
const P256_A_PUBLIC: &[u8] = include_bytes!("keys/p256-a.pub.pem");
const P256_B: &[u8] = include_bytes!("keys/p256-b.pem");
const RSA_A: &[u8] = include_bytes!("keys/rsa-a.pem");
const HMAC_SECRET: &str = "kJ8#mP2$vL9@nQ5&wX3^zB7*cF4!hG6%";

const ISSUER: &str = "https://auth.example.test";
const AUDIENCE: &str = "orders";

/// Accepts any login and returns its `subject`.
struct AnyoneProvider;

#[async_trait]
impl IdentityProvider for AnyoneProvider {
    fn provider_id(&self) -> &str {
        "test"
    }

    async fn verify(&self, payload: serde_json::Value) -> IdentityResult<VerifiedIdentity> {
        Ok(VerifiedIdentity {
            provider_id: "test".to_string(),
            subject: payload["subject"].as_str().unwrap_or("alice").to_string(),
            email: None,
            display_name: None,
            metadata: Some(json!({"tier": "gold"})),
        })
    }
}

fn ed(kid: &str, pem: &[u8]) -> SigningKey {
    SigningKey::from_pem(kid, SignatureAlgorithm::EdDsa, pem).unwrap()
}

fn es256(kid: &str, pem: &[u8]) -> SigningKey {
    SigningKey::from_pem(kid, SignatureAlgorithm::Es256, pem).unwrap()
}

async fn service(ring: &Arc<KeyRing>) -> SessionService {
    let config = SessionConfig::new_asymmetric(ISSUER, AUDIENCE).unwrap();
    let service = SessionService::with_key_ring(config, ring.clone()).unwrap();
    service.register_provider(Box::new(AnyoneProvider)).await;
    service
}

async fn login(service: &SessionService) -> String {
    service
        .begin_session("test", json!({"subject": "alice"}))
        .await
        .unwrap()
}

fn header(token: &str) -> serde_json::Value {
    let encoded = token.split('.').next().unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap()
}

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The same claims under another header, signed by `sign`.
fn resign(token: &str, header: serde_json::Value, sign: impl Fn(&[u8]) -> Vec<u8>) -> String {
    let payload = token.split('.').nth(1).unwrap();
    let signing_input = format!("{}.{payload}", b64(header.to_string()));
    let signature = sign(signing_input.as_bytes());
    format!("{signing_input}.{}", b64(signature))
}

fn hs256(secret: &[u8]) -> impl Fn(&[u8]) -> Vec<u8> + '_ {
    move |message| {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(message);
        mac.finalize().into_bytes().to_vec()
    }
}

#[tokio::test]
async fn sessions_are_signed_and_verified_with_eddsa_and_es256() {
    for (key, alg) in [(ed("k1", ED_A), "EdDSA"), (es256("k1", P256_A), "ES256")] {
        let ring = Arc::new(KeyRing::new(key));
        let service = service(&ring).await;
        let token = login(&service).await;

        assert_eq!(
            header(&token),
            json!({"alg": alg, "typ": "JWT", "kid": "k1"})
        );
        let claims = service.verify_session(&token).await.unwrap();
        assert_eq!(claims.sub, "test:alice");
        assert_eq!(claims.iss.as_deref(), Some(ISSUER));
        assert_eq!(claims.aud.as_deref(), Some(AUDIENCE));

        // Revocation works as it does for HMAC sessions.
        service
            .end_session(&claims.clone().try_into().unwrap())
            .await
            .unwrap();
        assert!(matches!(
            service.verify_session(&token).await,
            Err(SessionError::SessionNotFound)
        ));
    }
}

#[tokio::test]
async fn a_service_verifies_what_it_signs_with_every_algorithm_a_key_can_have() {
    let keys = [
        (SignatureAlgorithm::EdDsa, ED_A),
        (SignatureAlgorithm::Es256, P256_A),
        (SignatureAlgorithm::Rs256, RSA_A),
        (SignatureAlgorithm::Rs384, RSA_A),
        (SignatureAlgorithm::Rs512, RSA_A),
        (SignatureAlgorithm::Ps256, RSA_A),
        (SignatureAlgorithm::Ps384, RSA_A),
        (SignatureAlgorithm::Ps512, RSA_A),
    ];
    for (algorithm, pem) in keys {
        let key = SigningKey::from_pem("k1", algorithm, pem).unwrap();
        let service = service(&Arc::new(KeyRing::new(key))).await;
        let token = login(&service).await;

        assert_eq!(header(&token)["alg"], algorithm.as_str());
        let claims = service.verify_session(&token).await;
        assert!(claims.is_ok(), "{algorithm}: {claims:?}");
    }
}

#[tokio::test]
async fn an_hmac_token_signed_with_the_public_key_as_the_secret_is_refused() {
    for (key, public_pem) in [
        (ed("k1", ED_A), ED_A_PUBLIC),
        (es256("k1", P256_A), P256_A_PUBLIC),
    ] {
        let jwk = key.verification_key().jwk().clone();
        let ring = Arc::new(KeyRing::new(key));
        let service = service(&ring).await;
        let token = login(&service).await;
        assert!(service.verify_session(&token).await.is_ok());

        let raw_public = URL_SAFE_NO_PAD.decode(jwk.x.as_deref().unwrap()).unwrap();
        let jwk_json = serde_json::to_vec(&jwk).unwrap();
        for secret in [public_pem, raw_public.as_slice(), jwk_json.as_slice()] {
            // The claims are those of a live session, so nothing but the signature
            // check stands between this token and acceptance.
            let forged = resign(
                &token,
                json!({"alg": "HS256", "typ": "JWT", "kid": "k1"}),
                hs256(secret),
            );
            let error = service.verify_session(&forged).await.unwrap_err();
            assert!(matches!(error, SessionError::JwtError(_)), "{error}");
        }
    }
}

#[tokio::test]
async fn a_token_naming_another_algorithm_or_none_is_refused() {
    let ring = Arc::new(KeyRing::new(ed("k1", ED_A)));
    let service = service(&ring).await;
    let token = login(&service).await;
    let signature = URL_SAFE_NO_PAD
        .decode(token.rsplit('.').next().unwrap())
        .unwrap();

    // The real signature under a header that names ES256.
    let renamed = resign(
        &token,
        json!({"alg": "ES256", "typ": "JWT", "kid": "k1"}),
        |_| signature.clone(),
    );
    let error = service.verify_session(&renamed).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not match the key's algorithm"),
        "{error}"
    );

    // A P-256 key that claims the Ed25519 key's ID.
    let impostor = Arc::new(KeyRing::new(es256("k1", P256_A)));
    let impostor_token = login(&self::service(&impostor).await).await;
    let error = service.verify_session(&impostor_token).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not match the key's algorithm"),
        "{error}"
    );

    for alg in ["none", "None", "NONE"] {
        let unsigned = resign(
            &token,
            json!({"alg": alg, "typ": "JWT", "kid": "k1"}),
            |_| vec![],
        );
        assert!(
            service.verify_session(&unsigned).await.is_err(),
            "alg {alg}"
        );
        let borrowed = resign(
            &token,
            json!({"alg": alg, "typ": "JWT", "kid": "k1"}),
            |_| signature.clone(),
        );
        assert!(
            service.verify_session(&borrowed).await.is_err(),
            "alg {alg}"
        );
    }
}

#[tokio::test]
async fn hmac_and_asymmetric_services_refuse_each_others_tokens() {
    let ring = Arc::new(KeyRing::new(ed("k1", ED_A)));
    let asymmetric = service(&ring).await;
    let hmac =
        SessionService::new(SessionConfig::new(HMAC_SECRET, ISSUER, AUDIENCE).unwrap()).unwrap();
    hmac.register_provider(Box::new(AnyoneProvider)).await;

    let hmac_token = login(&hmac).await;
    assert_eq!(header(&hmac_token), json!({"typ": "JWT", "alg": "HS256"}));
    assert!(hmac.verify_session(&hmac_token).await.is_ok());
    assert!(asymmetric.verify_session(&hmac_token).await.is_err());
    assert!(
        hmac.verify_session(&login(&asymmetric).await)
            .await
            .is_err()
    );

    // A config without a secret cannot become an HMAC service.
    let config = SessionConfig::new_asymmetric(ISSUER, AUDIENCE).unwrap();
    assert!(matches!(
        SessionService::new(config),
        Err(SessionError::InvalidConfig(_))
    ));
}

#[tokio::test]
async fn rotation_keeps_sessions_alive_until_the_old_key_is_retired() {
    let ring = Arc::new(KeyRing::new(ed("2026-11", ED_A)));
    let service = service(&ring).await;
    let old_session = login(&service).await;

    let next = es256("2026-12", P256_A);
    ring.publish(next.verification_key()).unwrap();
    assert_eq!(header(&login(&service).await)["kid"], "2026-11");

    ring.rotate(next);
    let new_session = login(&service).await;
    assert_eq!(header(&new_session)["kid"], "2026-12");
    assert_eq!(header(&new_session)["alg"], "ES256");
    assert!(service.verify_session(&old_session).await.is_ok());
    assert!(service.verify_session(&new_session).await.is_ok());

    ring.retire("2026-11").unwrap();
    assert!(matches!(
        service.verify_session(&old_session).await,
        Err(SessionError::JwtError(_))
    ));
    assert!(service.verify_session(&new_session).await.is_ok());
}

/// Serves a key ring's JWKS document, as the issuer's HTTP endpoint would.
struct IssuerEndpoint {
    ring: Arc<KeyRing>,
    fetches: AtomicUsize,
}

#[async_trait]
impl HttpClient for IssuerEndpoint {
    async fn execute(
        &self,
        request: http::Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, HttpClientError> {
        assert_eq!(
            request.uri(),
            "https://auth.example.test/.well-known/jwks.json"
        );
        self.fetches.fetch_add(1, Ordering::SeqCst);
        Ok(http::Response::new(
            serde_json::to_vec(&self.ring.jwks()).unwrap(),
        ))
    }
}

fn remote_validator(
    ring: &Arc<KeyRing>,
    audience: &str,
) -> (SessionValidator, Arc<IssuerEndpoint>) {
    let endpoint = Arc::new(IssuerEndpoint {
        ring: ring.clone(),
        fetches: AtomicUsize::new(0),
    });
    let jwks = Arc::new(RemoteJwks::new(
        "https://auth.example.test/.well-known/jwks.json",
        endpoint.clone(),
    ));
    (SessionValidator::new(jwks, ISSUER, audience), endpoint)
}

#[tokio::test(start_paused = true)]
async fn another_service_validates_sessions_through_the_jwks() {
    let ring = Arc::new(KeyRing::new(ed("k1", ED_A)));
    let issuer = service(&ring).await;
    let token = login(&issuer).await;

    let (validator, endpoint) = remote_validator(&ring, AUDIENCE);
    let claims = validator.verify(&token).await.unwrap();
    assert_eq!(claims.sub, "test:alice");

    let provider = JwksAuthProvider::new(validator.clone());
    let user = provider.authenticate(token.clone()).await.unwrap();
    assert_eq!(user.user_id, "test:alice");
    assert_eq!(user.metadata, Some(json!({"tier": "gold"})));
    assert!(matches!(
        provider.authenticate("not.a.token".to_string()).await,
        Err(AuthError::InvalidToken)
    ));
    assert_eq!(endpoint.fetches.load(Ordering::SeqCst), 1);

    // A service with another audience refuses the same token.
    let (billing, _) = remote_validator(&ring, "billing");
    assert!(matches!(
        billing.verify(&token).await,
        Err(SessionError::JwtError(_))
    ));

    // The forged HMAC token is refused here too.
    let forged = resign(
        &token,
        json!({"alg": "HS256", "typ": "JWT", "kid": "k1"}),
        hs256(ED_A_PUBLIC),
    );
    assert!(validator.verify(&forged).await.is_err());

    // An expired token maps to `TokenExpired`.
    let expired: JwtClaims = serde_json::from_value(json!({
        "sub": "test:alice", "exp": 1_000_000, "iat": 999_000, "jti": "j",
        "provider_id": "test", "email": null, "display_name": null,
        "permissions": [], "metadata": null, "iss": ISSUER, "aud": AUDIENCE,
    }))
    .unwrap();
    let expired = ring.sign(&expired).unwrap();
    assert!(matches!(
        validator.verify(&expired).await,
        Err(SessionError::TokenExpired)
    ));
    assert!(matches!(
        provider.authenticate(expired).await,
        Err(AuthError::TokenExpired)
    ));
}

#[tokio::test(start_paused = true)]
async fn unknown_key_ids_do_not_cause_unbounded_jwks_fetches() {
    let ring = Arc::new(KeyRing::new(ed("k1", ED_A)));
    let issuer = service(&ring).await;
    let token = login(&issuer).await;
    let (validator, endpoint) = remote_validator(&ring, AUDIENCE);
    assert!(validator.verify(&token).await.is_ok());

    // Tokens under key IDs the issuer never published. The signature is never looked
    // at, because the key lookup fails first.
    let borrowed = vec![7_u8; 64];
    for round in 0..3 {
        for i in 0..1_000 {
            let kid = format!("unknown-{round}-{i}");
            let forged = resign(
                &token,
                json!({"alg": "EdDSA", "typ": "JWT", "kid": kid}),
                |_| borrowed.clone(),
            );
            assert!(validator.verify(&forged).await.is_err());
        }
        assert!(
            validator.verify(&token).await.is_ok(),
            "valid tokens keep working"
        );
        tokio::time::advance(std::time::Duration::from_secs(10)).await;
    }
    // One initial load, then at most one fetch per ten-second interval.
    let fetches = endpoint.fetches.load(Ordering::SeqCst);
    assert!(
        (1..=3).contains(&fetches),
        "{fetches} fetches for 3000 unknown key IDs"
    );
}

#[tokio::test(start_paused = true)]
async fn a_remote_validator_follows_the_issuers_rotation() {
    let ring = Arc::new(KeyRing::new(ed("old", ED_A)));
    let issuer = service(&ring).await;
    let (validator, _) = remote_validator(&ring, AUDIENCE);
    let old_session = login(&issuer).await;
    assert!(validator.verify(&old_session).await.is_ok());

    ring.publish(es256("new", P256_B).verification_key())
        .unwrap();
    tokio::time::advance(std::time::Duration::from_secs(15 * 60)).await;
    assert!(validator.verify(&old_session).await.is_ok());

    ring.rotate(es256("new", P256_B));
    let new_session = login(&issuer).await;
    assert!(validator.verify(&new_session).await.is_ok());
    assert!(validator.verify(&old_session).await.is_ok());

    ring.retire("old").unwrap();
    tokio::time::advance(std::time::Duration::from_secs(15 * 60)).await;
    assert!(validator.verify(&new_session).await.is_ok());
    assert!(validator.verify(&old_session).await.is_err());
}
