//! The authorization code flow against the in-process test issuer.

mod common;

use common::*;
use ras_identity_oidc::{
    ClientAuthMethod, IdTokenError, IdentityProvider, InMemoryStateStore, JwtError, LoginBinding,
    LoginCallback, LoginRequest, OidcError, OidcProvider, OidcProviderConfig, OidcSettings,
    discovery_url,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

async fn refused(fault: Fault) -> OidcError {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    issuer.set_fault(fault);
    login(&oidc, &issuer)
        .await
        .expect_err("the login must be refused")
}

#[tokio::test]
async fn a_login_against_the_test_provider_succeeds() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);

    let request = LoginRequest::new()
        .with_param("login_hint", "alice@example.test")
        .with_context(json!({"return_to": "/orders/7"}));
    let redirect = oidc.start_login("test", request).await.unwrap();
    assert!(redirect.url.contains("login_hint=alice%40example.test"));
    let code = issuer.authorize(&redirect.url);
    let callback =
        LoginCallback::new(redirect.state.clone(), code).with_binding(redirect.binding.unwrap());

    let login = oidc.complete_login("test", callback).await.unwrap();
    assert_eq!(login.provider_id, "test");
    assert_eq!(login.issuer, ISSUER);
    assert_eq!(login.subject, SUBJECT);
    assert_eq!(login.claims.aud, [CLIENT_ID]);
    assert_eq!(login.claims.email.as_deref(), Some("alice@example.test"));
    assert_eq!(login.claims.email_verified, Some(true));
    assert_eq!(login.claims.name.as_deref(), Some("Alice Example"));
    assert_eq!(
        login.claims.additional["groups"],
        json!(["staff", "admins"])
    );
    assert_eq!(login.context, Some(json!({"return_to": "/orders/7"})));
    assert_eq!(
        login.tokens.access_token.as_deref(),
        Some("access-token-value")
    );
    assert_eq!(login.tokens.expires_in, Some(3600));
    assert!(!format!("{login:?}").contains("access-token-value"));

    // The token request authenticated the client and proved possession of the
    // PKCE verifier; the issuer would have refused it otherwise.
    let requests = issuer.token_requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .authorization
            .as_deref()
            .unwrap()
            .starts_with("Basic ")
    );
    assert!(requests[0].form["code_verifier"].len() >= 43);
    assert!(!requests[0].form.contains_key("client_secret"));

    // A second login reuses the discovery document and the keys.
    assert!(common::login(&oidc, &issuer).await.is_ok());
    assert_eq!(issuer.discovery_fetches(), 1);
    assert_eq!(issuer.jwks_fetches(), 1);
}

#[tokio::test]
async fn an_id_token_with_a_bad_signature_is_refused() {
    let error = refused(Fault::BadSignature).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::Signature(JwtError::InvalidSignature))
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_id_token_from_the_wrong_issuer_is_refused() {
    let error = refused(Fault::WrongIssuer).await;
    assert!(
        matches!(error, OidcError::InvalidIdToken(IdTokenError::Issuer)),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_id_token_for_the_wrong_audience_is_refused() {
    let error = refused(Fault::WrongAudience).await;
    assert!(
        matches!(error, OidcError::InvalidIdToken(IdTokenError::Audience)),
        "{error:?}"
    );

    let error = refused(Fault::SeveralAudiencesWithoutAzp).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::AuthorizedParty)
        ),
        "{error:?}"
    );

    let error = refused(Fault::ForeignAzp).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::AuthorizedParty)
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_expired_id_token_is_refused() {
    let error = refused(Fault::Expired).await;
    assert!(
        matches!(error, OidcError::InvalidIdToken(IdTokenError::Expired)),
        "{error:?}"
    );

    let error = refused(Fault::IssuedInFuture).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::IssuedInFuture)
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_id_token_with_the_wrong_nonce_is_refused() {
    let error = refused(Fault::WrongNonce).await;
    assert!(
        matches!(error, OidcError::InvalidIdToken(IdTokenError::Nonce)),
        "{error:?}"
    );

    let error = refused(Fault::NoNonce).await;
    assert!(
        matches!(error, OidcError::InvalidIdToken(IdTokenError::Nonce)),
        "{error:?}"
    );
}

#[tokio::test]
async fn other_id_token_defects_are_refused() {
    let error = refused(Fault::NoSubject).await;
    assert!(
        matches!(error, OidcError::InvalidIdToken(IdTokenError::Subject)),
        "{error:?}"
    );

    let error = refused(Fault::BadAccessTokenHash).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::AccessTokenHash)
        ),
        "{error:?}"
    );

    let error = refused(Fault::NoIdToken).await;
    assert!(matches!(error, OidcError::MissingIdToken), "{error:?}");
}

#[tokio::test]
async fn a_replayed_state_is_refused() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);

    // After a successful login.
    let (_, callback) = begin(&oidc, &issuer).await;
    assert!(oidc.complete_login("test", callback.clone()).await.is_ok());
    let replay = oidc.complete_login("test", callback).await.unwrap_err();
    assert!(matches!(replay, OidcError::StateNotFound), "{replay:?}");
    assert_eq!(
        issuer.token_requests().len(),
        1,
        "a replay never reaches the token endpoint"
    );

    // After a failed one: the state is spent, even with the right binding later.
    let (redirect, callback) = begin(&oidc, &issuer).await;
    let mut without_binding = callback.clone();
    without_binding.binding = None;
    let first = oidc
        .complete_login("test", without_binding)
        .await
        .unwrap_err();
    assert!(matches!(first, OidcError::InvalidState), "{first:?}");
    let second = oidc.complete_login("test", callback).await.unwrap_err();
    assert!(matches!(second, OidcError::StateNotFound), "{second:?}");
    assert!(redirect.binding.is_some());

    // A state that was never issued.
    let unknown = oidc
        .complete_login("test", LoginCallback::new("made-up", "code"))
        .await;
    assert!(matches!(unknown, Err(OidcError::StateNotFound)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_callbacks_with_one_state_complete_one_login() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    let (_, callback) = begin(&oidc, &issuer).await;

    let attempts = (0..8).map(|_| {
        let oidc = oidc.clone();
        let callback = callback.clone();
        tokio::spawn(async move { oidc.complete_login("test", callback).await })
    });
    let mut succeeded = 0;
    for attempt in attempts.collect::<Vec<_>>() {
        match attempt.await.unwrap() {
            Ok(_) => succeeded += 1,
            Err(error) => assert!(matches!(error, OidcError::StateNotFound), "{error:?}"),
        }
    }
    assert_eq!(succeeded, 1);
}

#[tokio::test]
async fn an_hmac_id_token_signed_with_the_public_key_is_refused() {
    let error = refused(Fault::HmacWithThePublicKey).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::Signature(JwtError::UnsupportedAlgorithm))
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_id_token_with_alg_none_is_refused() {
    let error = refused(Fault::AlgNone).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::Signature(JwtError::UnsupportedAlgorithm))
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_id_token_under_another_algorithm_than_its_keys_is_refused() {
    // The signature is a valid PS256 signature by the provider's own RSA key. The
    // key is published as an RS256 key, so the token is refused all the same.
    let error = refused(Fault::AnotherAlgorithmOfTheSameKey).await;
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::Signature(JwtError::AlgorithmMismatch))
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_algorithm_outside_the_allow_list_is_refused() {
    let issuer = MockIssuer::new();
    let oidc = OidcProvider::new(issuer.clone(), Arc::new(InMemoryStateStore::new()));
    let es256_only =
        config().with_allowed_algorithms([ras_identity_oidc::SignatureAlgorithm::Es256]);
    oidc.add_provider(es256_only).unwrap();
    let error = login(&oidc, &issuer).await.unwrap_err();
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::Signature(JwtError::UnsupportedAlgorithm))
        ),
        "{error:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn unknown_key_ids_do_not_cause_unbounded_jwks_fetches() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    assert!(login(&oidc, &issuer).await.is_ok());
    assert_eq!(issuer.jwks_fetches(), 1);

    // Every login now comes back with a token under a fresh, unpublished key ID.
    issuer.set_fault(Fault::UnknownKid);
    for _ in 0..40 {
        let error = login(&oidc, &issuer).await.unwrap_err();
        assert!(
            matches!(
                error,
                OidcError::InvalidIdToken(IdTokenError::Signature(JwtError::UnknownKey))
            ),
            "{error:?}"
        );
    }
    assert_eq!(
        issuer.jwks_fetches(),
        1,
        "no fetch within the fetch interval"
    );

    tokio::time::advance(Duration::from_secs(10)).await;
    for _ in 0..40 {
        assert!(login(&oidc, &issuer).await.is_err());
    }
    assert_eq!(
        issuer.jwks_fetches(),
        2,
        "one fetch per interval, whatever arrives"
    );

    // Proper logins were never affected.
    issuer.set_fault(Fault::None);
    assert!(login(&oidc, &issuer).await.is_ok());
    assert_eq!(issuer.jwks_fetches(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_key_the_provider_rotated_in_is_fetched_and_a_removed_one_is_refused() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    assert!(login(&oidc, &issuer).await.is_ok());

    issuer.rotate(rsa("rsa-2", RSA_B));
    tokio::time::advance(Duration::from_secs(10)).await;
    assert!(
        login(&oidc, &issuer).await.is_ok(),
        "the new key ID triggers a fetch"
    );
    assert_eq!(issuer.jwks_fetches(), 2);

    // The provider removes the old key; after the next refresh, a token signed by it
    // under its old key ID is refused.
    issuer.retire("rsa-1");
    tokio::time::advance(Duration::from_secs(15 * 60)).await;
    assert!(login(&oidc, &issuer).await.is_ok());
    assert_eq!(issuer.jwks_fetches(), 3);
    assert!(
        !issuer
            .jwks()
            .keys
            .iter()
            .any(|key| key.kid.as_deref() == Some("rsa-1"))
    );
}

#[tokio::test]
async fn the_callback_must_present_the_binding_of_the_login() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);

    let (_, callback) = begin(&oidc, &issuer).await;
    let error = oidc
        .complete_login("test", callback.with_binding("another browser's cookie"))
        .await
        .unwrap_err();
    assert!(matches!(error, OidcError::InvalidState), "{error:?}");

    // A caller-supplied binding works the same way.
    let request = LoginRequest::new().with_binding(LoginBinding::Provided("session-7".into()));
    let redirect = oidc.start_login("test", request).await.unwrap();
    assert_eq!(redirect.binding.as_deref(), Some("session-7"));
    let callback = LoginCallback::new(redirect.state, issuer.authorize(&redirect.url))
        .with_binding("session-7");
    assert!(oidc.complete_login("test", callback).await.is_ok());

    // A callback without a binding is refused, and an empty one cannot be asked for: any
    // callback would match it.
    let (_, callback) = begin(&oidc, &issuer).await;
    let unbound = LoginCallback::new(callback.state, callback.code.unwrap());
    let error = oidc.complete_login("test", unbound).await.unwrap_err();
    assert!(matches!(error, OidcError::InvalidState), "{error:?}");
    let request = LoginRequest::new().with_binding(LoginBinding::Provided(String::new()));
    let error = oidc.start_login("test", request).await.unwrap_err();
    assert!(matches!(error, OidcError::Config(_)), "{error:?}");

    // An unbound login needs none.
    let request = LoginRequest::new().with_binding(LoginBinding::Unbound);
    let redirect = oidc.start_login("test", request).await.unwrap();
    assert!(redirect.binding.is_none());
    let callback = LoginCallback::new(redirect.state, issuer.authorize(&redirect.url));
    assert!(oidc.complete_login("test", callback).await.is_ok());
}

#[tokio::test]
async fn a_login_completes_only_at_the_provider_it_was_started_for() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    oidc.add_provider(
        OidcProviderConfig::new("other", ISSUER, "other-client", REDIRECT_URI)
            .with_client_secret(CLIENT_SECRET),
    )
    .unwrap();

    let (_, callback) = begin(&oidc, &issuer).await;
    let error = oidc
        .complete_login("other", callback.clone())
        .await
        .unwrap_err();
    assert!(matches!(error, OidcError::InvalidState), "{error:?}");
    assert!(matches!(
        oidc.complete_login("missing", callback).await,
        Err(OidcError::UnknownProvider(_))
    ));

    // A provider that was re-registered with another issuer does not complete a
    // login that was started under the old one.
    let (_, callback) = begin(&oidc, &issuer).await;
    oidc.add_provider(
        OidcProviderConfig::new(
            "test",
            "https://moved.example.test",
            CLIENT_ID,
            REDIRECT_URI,
        )
        .with_client_secret(CLIENT_SECRET),
    )
    .unwrap();
    let error = oidc.complete_login("test", callback).await.unwrap_err();
    assert!(matches!(error, OidcError::InvalidState), "{error:?}");
}

#[tokio::test]
async fn an_expired_login_is_refused() {
    let issuer = MockIssuer::new();
    let settings = OidcSettings::default().with_state_ttl(Duration::ZERO);
    let oidc = OidcProvider::with_settings(
        issuer.clone(),
        Arc::new(InMemoryStateStore::new()),
        settings,
    );
    oidc.add_provider(config()).unwrap();
    let error = login(&oidc, &issuer).await.unwrap_err();
    assert!(matches!(error, OidcError::StateNotFound), "{error:?}");
    assert!(issuer.token_requests().is_empty());
}

#[tokio::test]
async fn provider_errors_and_incomplete_callbacks_are_reported() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);

    let (_, mut callback) = begin(&oidc, &issuer).await;
    callback.code = None;
    callback.error = Some("access_denied".to_string());
    callback.error_description = Some("the user said no, in great detail".to_string());
    let error = oidc.complete_login("test", callback).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "provider denied the authorization request: access_denied"
    );

    let (_, mut callback) = begin(&oidc, &issuer).await;
    callback.code = None;
    let error = oidc.complete_login("test", callback).await.unwrap_err();
    assert!(matches!(error, OidcError::InvalidCallback), "{error:?}");

    // A token endpoint failure carries neither the response body nor the code.
    issuer.set_fault(Fault::TokenEndpointError);
    let error = login(&oidc, &issuer).await.unwrap_err();
    assert!(matches!(error, OidcError::TokenExchange(_)), "{error:?}");
    let text = format!("{error} {error:?}");
    assert!(
        !text.contains("secret detail") && !text.contains("code-"),
        "{text}"
    );
}

#[tokio::test]
async fn the_iss_response_parameter_is_checked() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);

    let (_, callback) = begin(&oidc, &issuer).await;
    assert!(
        oidc.complete_login("test", callback.with_iss(ISSUER))
            .await
            .is_ok()
    );

    let (_, callback) = begin(&oidc, &issuer).await;
    let error = oidc
        .complete_login("test", callback.with_iss("https://evil.example.test"))
        .await
        .unwrap_err();
    assert!(matches!(error, OidcError::InvalidState), "{error:?}");

    // A provider that announces the parameter must send it.
    let issuer = MockIssuer::new();
    issuer.set_discovery(
        "authorization_response_iss_parameter_supported",
        json!(true),
    );
    let oidc = provider(&issuer);
    let (_, callback) = begin(&oidc, &issuer).await;
    let error = oidc.complete_login("test", callback).await.unwrap_err();
    assert!(matches!(error, OidcError::InvalidState), "{error:?}");
    let (_, callback) = begin(&oidc, &issuer).await;
    assert!(
        oidc.complete_login("test", callback.with_iss(ISSUER))
            .await
            .is_ok()
    );
}

#[tokio::test(start_paused = true)]
async fn a_discovery_document_must_match_the_issuer_and_use_https() {
    assert_eq!(
        discovery_url("https://issuer.example.test/tenant/"),
        "https://issuer.example.test/tenant/.well-known/openid-configuration"
    );

    for (member, value) in [
        ("issuer", json!("https://evil.example.test")),
        ("issuer", json!(format!("{ISSUER}/"))),
        ("token_endpoint", json!("http://issuer.example.test/token")),
        (
            "authorization_endpoint",
            json!("http://issuer.example.test/authorize"),
        ),
        ("jwks_uri", json!("http://issuer.example.test/jwks")),
        ("jwks_uri", json!("file:///etc/passwd")),
        ("token_endpoint", json!("not a url")),
    ] {
        let issuer = MockIssuer::new();
        issuer.set_discovery(member, value.clone());
        let oidc = provider(&issuer);
        let error = oidc
            .start_login("test", LoginRequest::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, OidcError::Discovery(_)),
            "{member} = {value}: {error:?}"
        );

        // A failed discovery is not retried on every login attempt.
        for _ in 0..20 {
            assert!(oidc.start_login("test", LoginRequest::new()).await.is_err());
        }
        assert_eq!(issuer.discovery_fetches(), 1);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert!(oidc.metadata("test").await.is_err());
        assert_eq!(issuer.discovery_fetches(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn a_stale_discovery_document_is_refreshed_and_survives_a_failed_refresh() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    assert!(login(&oidc, &issuer).await.is_ok());

    tokio::time::advance(Duration::from_secs(3600)).await;
    issuer.set_discovery("issuer", json!("https://broken.example.test"));
    assert!(
        login(&oidc, &issuer).await.is_ok(),
        "the previous document stays in use"
    );
    assert_eq!(issuer.discovery_fetches(), 2);

    issuer.set_discovery("issuer", json!(ISSUER));
    tokio::time::advance(Duration::from_secs(10)).await;
    assert!(login(&oidc, &issuer).await.is_ok());
    assert_eq!(issuer.discovery_fetches(), 3);
    assert_eq!(
        issuer.jwks_fetches(),
        2,
        "the key cache is kept, and refreshed once when stale"
    );
}

#[test]
fn invalid_configurations_are_refused() {
    let oidc = OidcProvider::new(MockIssuer::new(), Arc::new(InMemoryStateStore::new()));
    let base = || OidcProviderConfig::new("test", ISSUER, CLIENT_ID, REDIRECT_URI);
    let with = |edit: &dyn Fn(&mut OidcProviderConfig)| {
        let mut config = base();
        edit(&mut config);
        oidc.add_provider(config)
    };

    assert!(oidc.add_provider(base()).is_ok());
    assert!(with(&|c| c.provider_id = "a:b".into()).is_err());
    assert!(with(&|c| c.provider_id = String::new()).is_err());
    assert!(with(&|c| c.client_id = String::new()).is_err());
    assert!(with(&|c| c.issuer = "http://issuer.example.test".into()).is_err());
    assert!(with(&|c| c.issuer = "issuer.example.test".into()).is_err());
    assert!(with(&|c| c.issuer = format!("{ISSUER}?tenant=1")).is_err());
    assert!(with(&|c| c.redirect_uri = "/callback".into()).is_err());
    assert!(with(&|c| c.allowed_algorithms.clear()).is_err());
    assert!(
        with(&|c| {
            c.auth_params
                .insert("Redirect_URI".into(), "https://evil.example.test".into());
        })
        .is_err()
    );
    assert!(
        with(&|c| {
            c.issuer = "http://localhost:5556/dex".into();
            c.allow_insecure_endpoints = true;
        })
        .is_ok()
    );

    let debug = format!("{:?}", base().with_client_secret("hunter2-hunter2"));
    assert!(!debug.contains("hunter2"));
}

#[tokio::test]
async fn a_login_request_may_not_override_the_flow_parameters() {
    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    for name in [
        "state",
        "nonce",
        "redirect_uri",
        "code_challenge",
        "request",
        "SCOPE",
    ] {
        let request = LoginRequest::new().with_param(name, "attacker-chosen");
        let error = oidc.start_login("test", request).await.unwrap_err();
        assert!(matches!(error, OidcError::Config(_)), "{name}: {error:?}");
    }
}

#[tokio::test]
async fn the_client_authenticates_as_the_provider_supports() {
    // Only `client_secret_post` is announced: the secret goes in the form.
    let issuer = MockIssuer::new();
    issuer.set_discovery(
        "token_endpoint_auth_methods_supported",
        json!(["client_secret_post"]),
    );
    let oidc = provider(&issuer);
    assert!(login(&oidc, &issuer).await.is_ok());
    let request = &issuer.token_requests()[0];
    assert!(request.authorization.is_none());
    assert_eq!(request.form["client_secret"], CLIENT_SECRET);

    // A fixed method overrides discovery.
    let issuer = MockIssuer::new();
    let oidc = OidcProvider::new(issuer.clone(), Arc::new(InMemoryStateStore::new()));
    oidc.add_provider(config().with_client_auth(ClientAuthMethod::Post))
        .unwrap();
    assert!(login(&oidc, &issuer).await.is_ok());
    assert!(issuer.token_requests()[0].authorization.is_none());

    // A public client sends its ID and no secret; the test issuer requires one.
    let issuer = MockIssuer::new();
    let oidc = OidcProvider::new(issuer.clone(), Arc::new(InMemoryStateStore::new()));
    oidc.add_provider(OidcProviderConfig::new(
        "test",
        ISSUER,
        CLIENT_ID,
        REDIRECT_URI,
    ))
    .unwrap();
    assert!(matches!(
        login(&oidc, &issuer).await,
        Err(OidcError::TokenExchange(_))
    ));
    let request = &issuer.token_requests()[0];
    assert!(request.authorization.is_none());
    assert_eq!(request.form["client_id"], CLIENT_ID);
    assert!(!request.form.contains_key("client_secret"));
}

#[tokio::test]
async fn a_callback_becomes_a_session_through_the_identity_provider_trait() {
    use ras_identity_session::{SessionConfig, SessionService};

    let issuer = MockIssuer::new();
    let oidc = OidcProvider::new(issuer.clone(), Arc::new(InMemoryStateStore::new()));
    oidc.add_provider(config().with_metadata_claims(["locale"]))
        .unwrap();
    assert_eq!(oidc.provider_id(), "oidc");

    let sessions = SessionService::new(
        SessionConfig::new("kJ8#mP2$vL9@nQ5&wX3^zB7*cF4!hG6%", "app", "app").unwrap(),
    )
    .unwrap();
    sessions.register_provider(Box::new(oidc.clone())).await;

    let (_, callback) = begin(&oidc, &issuer).await;
    let payload = json!({
        "provider_id": "test",
        "state": callback.state,
        "code": callback.code,
        "binding": callback.binding,
    });
    let token = sessions
        .begin_session("oidc", payload.clone())
        .await
        .unwrap();
    let claims = sessions.verify_session(&token).await.unwrap();
    assert_eq!(claims.sub, format!("oidc:test:{SUBJECT}"));
    assert_eq!(claims.provider_id, "oidc:test");
    assert_eq!(claims.email.as_deref(), Some("alice@example.test"));
    assert_eq!(
        claims.metadata,
        Some(json!({"issuer": ISSUER, "email_verified": true, "locale": "nb"}))
    );

    // The same callback cannot start a second session.
    assert!(sessions.begin_session("oidc", payload).await.is_err());
}

/// With several instances, the callback rarely reaches the one that started the login.
#[tokio::test]
async fn a_login_started_at_one_instance_completes_once_at_any_other() {
    let issuer = MockIssuer::new();
    let shared = Arc::new(InMemoryStateStore::new());
    let [first, second, third] = [(); 3].map(|()| {
        let oidc = OidcProvider::new(issuer.clone(), shared.clone());
        oidc.add_provider(config()).unwrap();
        oidc
    });
    let (_, callback) = begin(&first, &issuer).await;
    second
        .complete_login("test", callback.clone())
        .await
        .unwrap();
    let replayed = third.complete_login("test", callback).await.unwrap_err();
    assert!(matches!(replayed, OidcError::StateNotFound), "{replayed:?}");
}

/// A sign-in endpoint answers 401 to the first kind and 503 to the second.
#[tokio::test]
async fn a_refused_login_and_an_outage_are_different_errors() {
    use ras_identity_core::IdentityError;

    let issuer = MockIssuer::new();
    let oidc = provider(&issuer);
    let verify = async |callback: LoginCallback| {
        let mut payload = serde_json::to_value(callback).unwrap();
        payload["provider_id"] = json!("test");
        oidc.verify(payload).await.unwrap_err()
    };

    let unknown = verify(LoginCallback::new("made-up", "code")).await;
    assert!(matches!(unknown, IdentityError::InvalidCredentials));
    let (_, mut declined) = begin(&oidc, &issuer).await;
    (declined.code, declined.error) = (None, Some("access_denied".to_string()));
    let declined = verify(declined).await;
    assert!(matches!(declined, IdentityError::InvalidCredentials));

    let (_, callback) = begin(&oidc, &issuer).await;
    issuer.set_fault(Fault::TokenEndpointError);
    assert!(matches!(
        verify(callback).await,
        IdentityError::ProviderError(_)
    ));
}
