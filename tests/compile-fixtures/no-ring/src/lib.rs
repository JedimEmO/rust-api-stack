//! Compile fixture: both service macros with the reqwest-backed client `build()`,
//! OpenID Connect sign-in and asymmetric sessions on aws-lc-rs,
//! and no `ring` in the dependency graph.

use ras_jsonrpc_macro::jsonrpc_service;
use ras_rest_macro::rest_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub text: String,
}

jsonrpc_service!({
    service_name: Notes,
    methods: [
        UNAUTHORIZED save(Note) -> Note,
        WITH_PERMISSIONS(["admin"]) remove(Note) -> (),
    ]
});

rest_service!({
    service_name: NotesRest,
    base_path: "/api",
    endpoints: [
        GET UNAUTHORIZED notes/{id: u32} ? tag: Option<String> () -> Note,
        PUT WITH_PERMISSIONS(["admin"]) notes/{id: u32}(Note) -> Note,
    ]
});

/// The generated `build()` exists only with the reqwest transport, so calling it
/// here proves the feature set generates it. Building a client opens no connection.
pub fn default_clients(
    url: &str,
) -> Result<(NotesClient, NotesRestClient), Box<dyn std::error::Error + Send + Sync>> {
    Ok((
        NotesClientBuilder::new(url).build()?,
        NotesRestClientBuilder::new(url).build()?,
    ))
}

/// Sign-in, session signing, the JWKS route and JWKS validation, all on the
/// aws-lc-rs backend and with the provider-free reqwest client.
pub mod identity {
    use ras_identity_oidc::{InMemoryStateStore, OidcProvider, OidcProviderConfig, OidcResult};
    use ras_identity_session::{
        CryptoBackend, HttpClient, JwksAuthProvider, KeyRing, RemoteJwks, ReqwestHttpClient,
        SessionConfig, SessionError, SessionService, SessionValidator, SignatureAlgorithm,
        SigningKey, crypto_backend, jwks_router,
    };
    use std::sync::Arc;

    /// The backend this fixture is built with.
    pub fn backend() -> Option<CryptoBackend> {
        crypto_backend()
    }

    /// An OpenID Connect provider over an injected HTTP client.
    pub fn oidc(http: Arc<dyn HttpClient>) -> OidcResult<OidcProvider> {
        let oidc = OidcProvider::new(http, Arc::new(InMemoryStateStore::new()));
        oidc.add_provider(OidcProviderConfig::new(
            "google",
            "https://accounts.google.com",
            "client-id",
            "https://app.example.com/auth/callback",
        ))?;
        Ok(oidc)
    }

    /// An issuer: sessions signed with Ed25519, and the route that publishes the keys.
    pub fn issuer(
        private_key_pem: &[u8],
    ) -> Result<(SessionService, axum::Router), Box<dyn std::error::Error + Send + Sync>> {
        let key = SigningKey::from_pem("2026-12", SignatureAlgorithm::EdDsa, private_key_pem)?;
        let ring = Arc::new(KeyRing::new(key));
        let config = SessionConfig::new_asymmetric("https://auth.example.com", "orders")?;
        let sessions = SessionService::with_key_ring(config, ring.clone())?;
        Ok((sessions, axum::Router::new().merge(jwks_router(ring))))
    }

    /// A validating service: keys fetched through the provider-free reqwest client.
    /// Building the client panics unless a rustls crypto provider is installed in the
    /// process, so the fixture compiles this function and never calls it.
    pub fn validator() -> Result<JwksAuthProvider, SessionError> {
        let http = ReqwestHttpClient::new()
            .map_err(|error| SessionError::InvalidConfig(error.to_string()))?;
        let jwks = Arc::new(RemoteJwks::new(
            "https://auth.example.com/.well-known/jwks.json",
            Arc::new(http),
        ));
        Ok(JwksAuthProvider::new(SessionValidator::new(
            jwks,
            "https://auth.example.com",
            "orders",
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::identity;
    use ras_identity_session::CryptoBackend;

    const ED25519_KEY: &[u8] =
        include_bytes!("../../../../crates/core/ras-jwt-core/tests/keys/ed25519-a.pem");

    /// Run with `cargo test -p compile-fixture-no-ring`, so that Cargo resolves the
    /// features of this package alone.
    #[tokio::test]
    async fn sessions_are_signed_and_verified_with_aws_lc_rs() {
        assert_eq!(identity::backend(), Some(CryptoBackend::AwsLcRs));
        let (sessions, _router) = identity::issuer(ED25519_KEY).unwrap();
        let ring = sessions.key_ring().unwrap();
        let token = ring
            .sign(&serde_json::json!({
                "iss": "https://auth.example.com",
                "aud": "orders",
                "exp": 4_102_444_800_i64,
            }))
            .unwrap();
        let validator = ras_jwt_core::JwtValidator::new(
            ring.clone(),
            ras_jwt_core::Validation::new("https://auth.example.com", "orders"),
        );
        let claims: serde_json::Value = validator.validate(&token).await.unwrap();
        assert_eq!(claims["aud"], "orders");
    }
}
