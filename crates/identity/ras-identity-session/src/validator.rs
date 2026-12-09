use crate::{JwtClaims, SessionError};
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser};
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
/// audience. There is no session registry on this side, so a session the issuer ended
/// stays valid here until its token expires. Keep the issuer's `jwt_ttl` short.
#[derive(Clone)]
pub struct SessionValidator {
    validator: JwtValidator,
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
        }
    }

    /// Verifies `token` and returns its claims.
    ///
    /// An expired token gives [`SessionError::TokenExpired`], and every other
    /// refusal [`SessionError::JwtError`].
    pub async fn verify(&self, token: &str) -> Result<JwtClaims, SessionError> {
        self.validator
            .validate::<JwtClaims>(token)
            .await
            .map_err(crate::jwt_error)
    }
}

/// An [`AuthProvider`] for services that validate session tokens through a JWKS.
///
/// It maps the claims to an [`AuthenticatedUser`] exactly as
/// [`crate::JwtAuthProvider`] does: `sub` becomes the user ID, and `permissions` and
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
        Box::pin(async move {
            let claims = self
                .validator
                .verify(&token)
                .await
                .map_err(|err| match err {
                    SessionError::TokenExpired => AuthError::TokenExpired,
                    _ => AuthError::InvalidToken,
                })?;
            Ok(AuthenticatedUser {
                user_id: claims.sub,
                permissions: claims.permissions,
                metadata: claims.metadata,
            })
        })
    }
}
