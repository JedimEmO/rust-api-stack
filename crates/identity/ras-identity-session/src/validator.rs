use crate::{JwtClaims, SessionError, SessionStore};
use ras_auth_core::{AuthFuture, AuthProvider};
use ras_jwt_core::{JwtValidator, KeySource, Validation};
use std::sync::Arc;

/// Verifies session tokens in a service that did not issue them.
///
/// The issuer signs with a [`crate::KeyRing`] and serves its JWKS document; this
/// validator reads the public keys from a [`KeySource`], usually a
/// [`crate::RemoteJwks`]. It holds nothing that could sign a token.
///
/// The checks are those of [`JwtValidator`]: the algorithm pinned to the key, the
/// signature, `exp`, `nbf` and `iat` with a 60 second leeway, and the issuer and
/// audience. A session the issuer ended stays valid here until its token expires, unless
/// the validator can look into the issuer's session store; see
/// [`with_session_store`](Self::with_session_store). Without it, keep the issuer's
/// `jwt_ttl` short.
#[derive(Clone)]
pub struct SessionValidator {
    validator: JwtValidator,
    store: Option<Arc<dyn SessionStore>>,
}

impl SessionValidator {
    /// A validator for tokens from `issuer` meant for `audience`, with the defaults
    /// of [`Validation::new`].
    pub fn new(
        keys: Arc<dyn KeySource>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
    ) -> Self {
        Self::with_validation(keys, Validation::new(issuer, audience))
    }

    /// A validator with its own rules, for instance a narrower algorithm allow-list.
    pub fn with_validation(keys: Arc<dyn KeySource>, validation: Validation) -> Self {
        Self {
            validator: JwtValidator::new(keys, validation),
            store: None,
        }
    }

    /// Refuses a session that is not active in `store`, the one the issuer records them in.
    pub fn with_session_store(mut self, store: Arc<dyn SessionStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Verifies `token` and returns its claims.
    ///
    /// An expired token gives [`SessionError::TokenExpired`], a session that ended
    /// [`SessionError::SessionNotFound`], and every other refusal [`SessionError::JwtError`].
    /// [`SessionError::Unavailable`] is no refusal: the keys or the session store could not be
    /// reached.
    pub async fn verify(&self, token: &str) -> Result<JwtClaims, SessionError> {
        let claims: JwtClaims = self
            .validator
            .validate(token)
            .await
            .map_err(crate::jwt_error)?;
        if let Some(store) = &self.store
            && !store.is_active(&claims.sub, &claims.jti).await?
        {
            return Err(SessionError::SessionNotFound);
        }
        Ok(claims)
    }
}

/// An [`AuthProvider`] for services that validate session tokens through a JWKS.
///
/// It maps the claims to a `ras_auth_core::AuthenticatedUser` exactly as
/// [`crate::JwtAuthProvider`] does: `sub` becomes the user ID, and `permissions`, `tenant` and
/// `metadata` are passed on.
#[derive(Clone)]
pub struct JwksAuthProvider {
    validator: SessionValidator,
}

impl JwksAuthProvider {
    /// An auth provider over `validator`.
    pub fn new(validator: SessionValidator) -> Self {
        Self { validator }
    }
}

impl AuthProvider for JwksAuthProvider {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move { self.validator.verify(&token).await?.try_into() })
    }
}
