//! A login against Dex, a real OpenID Connect provider. Ignored by default, because
//! it needs Dex on the loopback interface:
//!
//! ```bash
//! docker run --rm -d --name ras-dex -p 127.0.0.1:5556:5556 \
//!   -v "$PWD/crates/identity/ras-identity-oidc/tests/dex/config.yaml:/etc/dex/config.yaml:ro" \
//!   ghcr.io/dexidp/dex:v2.41.1 dex serve /etc/dex/config.yaml
//! cargo test -p ras-identity-oidc --features reqwest --test dex_login -- --ignored
//! docker stop ras-dex
//! ```
//!
//! `RAS_DEX_ISSUER` overrides the issuer URL, which must match `issuer` in the
//! Dex configuration.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ras_identity_oidc::{
    HttpClient, IdTokenError, InMemoryStateStore, JwtError, LoginCallback, LoginRequest, OidcError,
    OidcProvider, OidcProviderConfig, ReqwestHttpClient,
};
use std::collections::HashMap;
use std::sync::Arc;

const REDIRECT_URI: &str = "http://127.0.0.1:5555/callback";

/// Plays the browser: follows Dex's redirects until it sends us back to the
/// redirect URI, and returns the query parameters of that last redirect.
async fn sign_in(http: &dyn HttpClient, authorization_url: &str) -> HashMap<String, String> {
    let mut url = url::Url::parse(authorization_url).unwrap();
    for _ in 0..10 {
        let request = http::Request::get(url.as_str()).body(Vec::new()).unwrap();
        let response = http.execute(request).await.unwrap();
        assert!(
            response.status().is_redirection(),
            "{} answered {}",
            url,
            response.status()
        );
        let location = response.headers()[http::header::LOCATION].to_str().unwrap();
        url = url.join(location).unwrap();
        if url.as_str().starts_with(REDIRECT_URI) {
            return url.query_pairs().into_owned().collect();
        }
    }
    panic!("Dex did not redirect back to the client");
}

/// Wraps a client and corrupts the `id_token` signature in token responses.
struct CorruptSignature(Arc<dyn HttpClient>);

#[async_trait::async_trait]
impl HttpClient for CorruptSignature {
    async fn execute(
        &self,
        request: http::Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, ras_identity_oidc::HttpClientError> {
        let is_token_request = request.uri().path().ends_with("/token");
        let response = self.0.execute(request).await?;
        if !is_token_request {
            return Ok(response);
        }
        let (parts, body) = response.into_parts();
        let mut tokens: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id_token = tokens["id_token"].as_str().unwrap().to_string();
        let (rest, signature) = id_token.rsplit_once('.').unwrap();
        let mut signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        signature[10] ^= 0x01;
        tokens["id_token"] =
            serde_json::json!(format!("{rest}.{}", URL_SAFE_NO_PAD.encode(signature)));
        Ok(http::Response::from_parts(
            parts,
            tokens.to_string().into_bytes(),
        ))
    }
}

fn provider(http: Arc<dyn HttpClient>, issuer: &str) -> OidcProvider {
    let oidc = OidcProvider::new(http, Arc::new(InMemoryStateStore::new()));
    oidc.add_provider(
        OidcProviderConfig::new("dex", issuer, "ras-test-client", REDIRECT_URI)
            .with_client_secret("ras-test-secret")
            .allow_insecure_endpoints(),
    )
    .unwrap();
    oidc
}

async fn callback(oidc: &OidcProvider, http: &dyn HttpClient) -> LoginCallback {
    let redirect = oidc.start_login("dex", LoginRequest::new()).await.unwrap();
    let params = sign_in(http, &redirect.url).await;
    assert_eq!(params["state"], redirect.state);
    LoginCallback::new(redirect.state, params["code"].clone())
        .with_binding(redirect.binding.unwrap())
}

#[tokio::test]
#[ignore = "needs Dex running; see the module documentation"]
async fn a_login_against_dex_succeeds_and_a_bad_signature_is_refused() {
    let issuer =
        std::env::var("RAS_DEX_ISSUER").unwrap_or_else(|_| "http://127.0.0.1:5556/dex".to_string());
    let http: Arc<dyn HttpClient> = Arc::new(ReqwestHttpClient::new().unwrap());

    let oidc = provider(http.clone(), &issuer);
    let metadata = oidc.metadata("dex").await.unwrap();
    assert_eq!(metadata.issuer, issuer);

    let login = oidc
        .complete_login("dex", callback(&oidc, http.as_ref()).await)
        .await
        .unwrap();
    assert_eq!(login.issuer, issuer);
    assert!(!login.subject.is_empty());
    assert_eq!(login.claims.aud, ["ras-test-client"]);
    assert_eq!(login.claims.email.as_deref(), Some("kilgore@kilgore.trout"));
    assert_eq!(login.claims.email_verified, Some(true));
    println!(
        "signed in at Dex as subject {} ({:?})",
        login.subject, login.claims.name
    );

    // The same exchange, with one bit of the signature flipped on the way back.
    let tampering = provider(Arc::new(CorruptSignature(http.clone())), &issuer);
    let error = tampering
        .complete_login("dex", callback(&tampering, http.as_ref()).await)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            OidcError::InvalidIdToken(IdTokenError::Signature(JwtError::InvalidSignature))
        ),
        "{error:?}"
    );
}
