//! Caching and fetch limits of `RemoteJwks`. Time is paused, so the tests step it.

mod common;

use common::*;
use ras_jwt_core::{
    HttpLimits, JwkSet, JwtError, JwtValidator, KeyRing, RemoteJwks, RemoteJwksConfig, Validation,
};
use std::sync::Arc;
use std::time::Duration;

const URL: &str = "https://auth.example.test/.well-known/jwks.json";
const MIN_REFRESH: Duration = Duration::from_secs(10);

fn remote(endpoint: &Arc<MockJwksEndpoint>) -> Arc<RemoteJwks> {
    Arc::new(RemoteJwks::new(URL, endpoint.clone()))
}

fn validator(jwks: &Arc<RemoteJwks>) -> JwtValidator {
    JwtValidator::new(jwks.clone(), Validation::new(ISSUER, AUDIENCE))
}

/// A token under a key ID nobody published. The signature is never looked at,
/// because the key lookup fails first.
fn made_up(kid: &str) -> String {
    forge(
        &serde_json::json!({"alg": "EdDSA", "typ": "JWT", "kid": kid}),
        &claims(),
        &[7; 64],
    )
}

async fn accepted(validator: &JwtValidator, token: &str) -> bool {
    validator.validate::<serde_json::Value>(token).await.is_ok()
}

#[tokio::test(start_paused = true)]
async fn known_keys_are_served_from_the_cache() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let validator = validator(&remote(&endpoint));
    let token = ring.sign(&claims()).unwrap();

    for _ in 0..100 {
        assert!(accepted(&validator, &token).await);
    }
    assert_eq!(endpoint.fetches(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_flood_of_unknown_key_ids_causes_a_bounded_number_of_fetches() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let validator = validator(&remote(&endpoint));
    let valid = ring.sign(&claims()).unwrap();
    assert!(accepted(&validator, &valid).await);
    assert_eq!(endpoint.fetches(), 1);

    let flood = |round: usize| {
        (0..2_000)
            .map(|i| made_up(&format!("made-up-{round}-{i}")))
            .collect::<Vec<_>>()
    };

    // Round one, right after the first fetch: the fetch interval has not passed.
    for token in flood(1) {
        let error = validator
            .validate::<serde_json::Value>(&token)
            .await
            .unwrap_err();
        assert!(matches!(error, JwtError::UnknownKey));
    }
    assert_eq!(endpoint.fetches(), 1, "no fetch within the interval");

    // Valid tokens are not held up by the flood, and cost no fetch.
    assert!(accepted(&validator, &valid).await);

    // Each later interval allows exactly one more fetch, however many key IDs arrive.
    for round in 2..=4 {
        tokio::time::advance(MIN_REFRESH).await;
        for (i, token) in flood(round).into_iter().enumerate() {
            assert!(!accepted(&validator, &token).await);
            if i % 1000 == 0 {
                assert!(accepted(&validator, &valid).await);
            }
        }
        assert_eq!(endpoint.fetches(), round);
    }
}

#[tokio::test(start_paused = true)]
async fn a_concurrent_flood_is_coalesced_into_one_fetch() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    endpoint.set_delay(Duration::from_millis(200));
    let validator = validator(&remote(&endpoint));
    let valid = ring.sign(&claims()).unwrap();
    assert!(accepted(&validator, &valid).await);
    tokio::time::advance(MIN_REFRESH).await;

    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..500 {
        let validator = validator.clone();
        let token = if i % 2 == 0 {
            valid.clone()
        } else {
            made_up(&format!("made-up-{i}"))
        };
        tasks.spawn(async move { (i, validator.validate::<serde_json::Value>(&token).await) });
    }
    while let Some(result) = tasks.join_next().await {
        let (i, outcome) = result.unwrap();
        assert_eq!(outcome.is_ok(), i % 2 == 0, "token {i}");
    }
    assert_eq!(
        endpoint.fetches(),
        2,
        "the first load, and one fetch for the whole flood"
    );
}

/// A client sends a made-up key ID and hangs up, again and again.
#[tokio::test(start_paused = true)]
async fn a_caller_that_leaves_in_the_middle_does_not_lift_the_limit() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let jwks = remote(&endpoint);
    let validator = validator(&jwks);
    assert!(accepted(&validator, &ring.sign(&claims()).unwrap()).await);
    ring.rotate(ed("b", ED_B));
    endpoint.publish(&ring.jwks());
    endpoint.set_delay(Duration::from_secs(1));
    tokio::time::advance(MIN_REFRESH).await;

    for i in 0..20 {
        let token = made_up(&format!("made-up-{i}"));
        let lookup = validator.validate::<serde_json::Value>(&token);
        let left = tokio::time::timeout(Duration::from_millis(100), lookup).await;
        assert!(left.is_err() || i >= 10);
    }
    assert_eq!(endpoint.fetches(), 2, "one more after the first load");
    // What was fetched for them is not lost.
    assert!(accepted(&validator, &ring.sign(&claims()).unwrap()).await);
    assert_eq!(endpoint.fetches(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_refresh_that_waited_for_another_one_tells_how_that_ended() {
    let endpoint = Arc::new(MockJwksEndpoint::new(&KeyRing::new(ed("a", ED_A)).jwks()));
    endpoint.set_delay(Duration::from_millis(100));
    let jwks = remote(&endpoint);
    for (status, works) in [(503, false), (200, true)] {
        endpoint.set_status(status);
        let (first, second) = tokio::join!(jwks.refresh(), jwks.refresh());
        assert_eq!([first.is_ok(), second.is_ok()], [works; 2], "{status}");
    }
    assert_eq!(endpoint.fetches(), 2);
}

#[tokio::test(start_paused = true)]
async fn an_unknown_key_id_is_remembered_per_key_id() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let validator = validator(&remote(&endpoint));
    assert!(accepted(&validator, &ring.sign(&claims()).unwrap()).await);
    let ghost = ed("ghost", ED_B).sign(&claims()).unwrap();

    tokio::time::advance(MIN_REFRESH).await;
    assert!(!accepted(&validator, &ghost).await);
    assert_eq!(
        endpoint.fetches(),
        2,
        "the first sighting of the key ID fetches"
    );

    // The fetch interval passes, but the key ID is still marked unknown.
    tokio::time::advance(MIN_REFRESH * 2).await;
    for _ in 0..50 {
        assert!(!accepted(&validator, &ghost).await);
    }
    assert_eq!(endpoint.fetches(), 2, "a marked key ID causes no fetch");

    // Once the mark expires, the key ID may cause one fetch again.
    tokio::time::advance(Duration::from_secs(60)).await;
    assert!(!accepted(&validator, &ghost).await);
    assert_eq!(endpoint.fetches(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_rotated_key_is_picked_up_and_a_flood_cannot_keep_it_out() {
    let ring = KeyRing::new(ed("old", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let validator = validator(&remote(&endpoint));
    let old_token = ring.sign(&claims()).unwrap();
    assert!(accepted(&validator, &old_token).await);

    // The issuer rotates without warning: the new key signs at once.
    ring.rotate(es256("new", P256_A));
    endpoint.publish(&ring.jwks());
    let new_token = ring.sign(&claims()).unwrap();

    // Within the fetch interval the new key is unknown here. An attacker floods at
    // the same time; the new key ID must not end up marked as unknown.
    assert!(!accepted(&validator, &new_token).await);
    for i in 0..500 {
        assert!(!accepted(&validator, &made_up(&format!("x{i}"))).await);
    }
    assert_eq!(endpoint.fetches(), 1);

    // After the interval, the attacker gets there first. That fetch brings the new
    // key with it, so the valid token is accepted straight after.
    tokio::time::advance(MIN_REFRESH).await;
    assert!(!accepted(&validator, &made_up("first")).await);
    assert_eq!(endpoint.fetches(), 2);
    assert!(accepted(&validator, &new_token).await);
    assert!(accepted(&validator, &old_token).await);
    assert_eq!(endpoint.fetches(), 2);

    // The issuer removes the old key. The validator drops it at the next refresh.
    ring.retire("old").unwrap();
    endpoint.publish(&ring.jwks());
    tokio::time::advance(Duration::from_secs(15 * 60)).await;
    assert!(accepted(&validator, &new_token).await);
    assert_eq!(endpoint.fetches(), 3, "a stale set is refreshed on use");
    assert!(!accepted(&validator, &old_token).await);
}

#[tokio::test(start_paused = true)]
async fn a_failed_fetch_keeps_the_previous_keys() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let jwks = remote(&endpoint);
    let validator = validator(&jwks);
    let token = ring.sign(&claims()).unwrap();
    assert!(accepted(&validator, &token).await);

    for (status, body) in [
        (503, b"down".to_vec()),
        (302, Vec::new()),
        (200, b"not json".to_vec()),
    ] {
        endpoint.set_status(status);
        endpoint.set_body(body);
        assert!(jwks.refresh().await.is_err(), "status {status}");
        assert!(accepted(&validator, &token).await, "status {status}");
    }
}

/// The issuer rotated, and cannot be reached. Whether the key exists is not known then, so a good
/// token must not be called a bad one.
#[tokio::test(start_paused = true)]
async fn a_key_that_could_not_be_looked_up_is_unavailable_and_not_unknown() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let validator = validator(&remote(&endpoint));
    assert!(accepted(&validator, &ring.sign(&claims()).unwrap()).await);
    let error = async |token: String| {
        let result = validator.validate::<serde_json::Value>(&token).await;
        result.unwrap_err()
    };
    tokio::time::advance(MIN_REFRESH).await;
    assert!(matches!(error(made_up("x")).await, JwtError::UnknownKey));

    ring.rotate(ed("b", ED_B));
    let token = ring.sign(&claims()).unwrap();
    endpoint.set_status(503);
    endpoint.set_body(serde_json::to_vec(&ring.jwks()).unwrap());
    tokio::time::advance(MIN_REFRESH).await;
    for _ in 0..50 {
        assert!(matches!(
            error(token.clone()).await,
            JwtError::KeysUnavailable(_)
        ));
    }
    assert_eq!(endpoint.fetches(), 3, "an outage does not lift the limit");
    assert!(
        matches!(error(made_up("x")).await, JwtError::UnknownKey),
        "a fetch before the outage did not contain it"
    );

    endpoint.set_status(200);
    tokio::time::advance(MIN_REFRESH).await;
    assert!(accepted(&validator, &token).await);
    assert!(matches!(error(made_up("y")).await, JwtError::UnknownKey));
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_endpoint_is_not_hammered_before_the_first_load() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    endpoint.set_status(500);
    let validator = validator(&remote(&endpoint));
    let token = ring.sign(&claims()).unwrap();

    for _ in 0..200 {
        let error = validator
            .validate::<serde_json::Value>(&token)
            .await
            .unwrap_err();
        assert!(matches!(error, JwtError::KeysUnavailable(_)));
    }
    assert_eq!(endpoint.fetches(), 1);

    endpoint.set_status(200);
    tokio::time::advance(MIN_REFRESH).await;
    assert!(accepted(&validator, &token).await);
    assert_eq!(endpoint.fetches(), 2);
}

#[tokio::test(start_paused = true)]
async fn slow_and_oversized_responses_are_refused() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let limits = HttpLimits {
        timeout: Duration::from_secs(2),
        max_response_bytes: 4096,
    };
    let config = RemoteJwksConfig::default().with_limits(limits);
    let jwks = RemoteJwks::with_config(URL, endpoint.clone(), config);

    endpoint.set_delay(Duration::from_secs(5));
    assert!(matches!(
        jwks.refresh().await,
        Err(JwtError::KeysUnavailable(_))
    ));

    endpoint.set_delay(Duration::ZERO);
    let mut padded = serde_json::to_value(ring.jwks()).unwrap();
    padded["padding"] = serde_json::json!("x".repeat(8192));
    endpoint.set_body(padded.to_string().into_bytes());
    assert!(matches!(
        jwks.refresh().await,
        Err(JwtError::KeysUnavailable(_))
    ));
    assert!(jwks.cached().is_none());

    endpoint.publish(&ring.jwks());
    jwks.refresh().await.unwrap();
    assert_eq!(jwks.cached().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_background_task_refreshes_and_stops_with_its_owner() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let config = RemoteJwksConfig::default().with_refresh_interval(Duration::from_secs(60));
    let jwks = Arc::new(RemoteJwks::with_config(URL, endpoint.clone(), config));
    let task = jwks.spawn_refresh();

    tokio::time::sleep(Duration::from_secs(95)).await;
    assert_eq!(endpoint.fetches(), 4, "at 0, 30, 60 and 90 seconds");

    ring.rotate(es256("b", P256_A));
    endpoint.publish(&ring.jwks());
    tokio::time::sleep(Duration::from_secs(30)).await;
    let before = endpoint.fetches();
    assert!(accepted(&validator(&jwks), &ring.sign(&claims()).unwrap()).await);
    assert_eq!(
        endpoint.fetches(),
        before,
        "the new key was already fetched"
    );

    drop(jwks);
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert!(task.is_finished());
}

#[tokio::test(start_paused = true)]
async fn the_background_task_retries_a_failed_first_fetch_soon() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    endpoint.set_status(503);
    // The regular period is 7.5 minutes.
    let jwks = remote(&endpoint);
    let task = jwks.spawn_refresh();

    tokio::time::sleep(Duration::from_secs(35)).await;
    assert_eq!(endpoint.fetches(), 3, "at 0, 10 and 30 seconds");
    assert!(jwks.cached().is_none());

    // The issuer comes up. The next attempt is at 70 seconds.
    endpoint.set_status(200);
    tokio::time::sleep(Duration::from_secs(40)).await;
    assert_eq!(endpoint.fetches(), 4);
    assert_eq!(jwks.cached().unwrap().len(), 1);

    // After a success the task is back on its regular period.
    tokio::time::sleep(Duration::from_secs(400)).await;
    assert_eq!(endpoint.fetches(), 4);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(endpoint.fetches(), 5);
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn the_retries_of_the_background_task_never_wait_longer_than_its_period() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    endpoint.set_status(503);
    let config = RemoteJwksConfig::default().with_refresh_interval(Duration::from_secs(60));
    let jwks = Arc::new(RemoteJwks::with_config(URL, endpoint.clone(), config));
    let task = jwks.spawn_refresh();

    tokio::time::sleep(Duration::from_secs(125)).await;
    assert_eq!(
        endpoint.fetches(),
        6,
        "at 0, 10, 30, 60, 90 and 120 seconds"
    );
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn a_key_set_older_than_max_stale_is_not_used() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let config = RemoteJwksConfig::default().with_max_stale(Duration::from_secs(3600));
    let jwks = Arc::new(RemoteJwks::with_config(URL, endpoint.clone(), config));
    let validator = validator(&jwks);
    let token = ring
        .sign(&serde_json::json!({
            "iss": ISSUER,
            "aud": AUDIENCE,
            "sub": "alice",
            "exp": now() + 86_400,
        }))
        .unwrap();
    assert!(accepted(&validator, &token).await);

    // The issuer goes away. The keys stay in use up to the limit.
    endpoint.set_status(503);
    tokio::time::advance(Duration::from_secs(3600)).await;
    assert!(accepted(&validator, &token).await);

    tokio::time::advance(Duration::from_secs(1)).await;
    let error = validator
        .validate::<serde_json::Value>(&token)
        .await
        .unwrap_err();
    assert!(matches!(error, JwtError::KeysUnavailable(_)));
    assert!(jwks.cached().is_some(), "the set is held, and not used");

    // The issuer is back, and the next fetch the interval allows brings the keys.
    endpoint.set_status(200);
    tokio::time::advance(MIN_REFRESH).await;
    assert!(accepted(&validator, &token).await);
}

#[tokio::test(start_paused = true)]
async fn without_max_stale_the_previous_keys_stay_in_use() {
    let ring = KeyRing::new(ed("a", ED_A));
    let endpoint = Arc::new(MockJwksEndpoint::new(&ring.jwks()));
    let validator = validator(&remote(&endpoint));
    let token = ring
        .sign(&serde_json::json!({
            "iss": ISSUER,
            "aud": AUDIENCE,
            "sub": "alice",
            "exp": now() + 30 * 86_400,
        }))
        .unwrap();
    assert!(accepted(&validator, &token).await);

    endpoint.set_status(503);
    tokio::time::advance(Duration::from_secs(7 * 86_400)).await;
    assert!(accepted(&validator, &token).await);
}

#[test]
fn an_empty_jwks_is_a_valid_document() {
    let keys = ras_jwt_core::KeySet::from_jwk_set(
        &JwkSet::default(),
        ras_jwt_core::SignatureAlgorithm::Rs256,
    );
    assert!(keys.is_empty());
}
