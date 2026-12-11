use crate::validate::KeySource;
use crate::{JwkSet, JwtError, SigningKey, VerificationKey};
use async_trait::async_trait;
use serde::Serialize;
use std::sync::{Arc, RwLock};

/// The keys of a token issuer: one key that signs, and every key that is published.
///
/// A rotation takes three calls, spread over time:
///
/// 1. [`KeyRing::publish`] the next key's public half. Validators pick it up from the
///    JWKS document while the current key still signs.
/// 2. [`KeyRing::rotate`] to the next key, once every validator has refreshed.
/// 3. [`KeyRing::retire`] the previous key, once its last token has expired.
///
/// All methods take `&self`, so a running service rotates through a shared
/// `Arc<KeyRing>`. The ring holds its state in memory only; where keys are stored and
/// when they rotate is the service's concern.
pub struct KeyRing {
    state: RwLock<State>,
}

struct State {
    signing: Arc<SigningKey>,
    published: Vec<Arc<VerificationKey>>,
}

impl std::fmt::Debug for KeyRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyRing")
            .field("signing_kid", &self.signing_kid())
            .field("published", &self.kids())
            .finish()
    }
}

impl KeyRing {
    /// A ring that signs with `signing` and publishes its public half.
    pub fn new(signing: SigningKey) -> Self {
        let published = vec![Arc::new(signing.verification_key())];
        Self {
            state: RwLock::new(State {
                signing: Arc::new(signing),
                published,
            }),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Adds a verification key to the published set without signing with it.
    ///
    /// Publishing the same key ID again replaces the earlier entry. Fails when the
    /// key has no key ID, or when the ID belongs to the current signing key.
    pub fn publish(&self, key: VerificationKey) -> Result<(), JwtError> {
        let Some(kid) = key.kid().map(str::to_string) else {
            return Err(JwtError::InvalidKey(
                "a published key needs a key ID".to_string(),
            ));
        };
        let mut state = self.write();
        if state.signing.kid() == kid {
            return Err(JwtError::InvalidKey(
                "the key ID belongs to the current signing key".to_string(),
            ));
        }
        state
            .published
            .retain(|published| published.kid() != Some(kid.as_str()));
        state.published.push(Arc::new(key));
        Ok(())
    }

    /// Makes `signing` the key that signs, and publishes its public half.
    ///
    /// The previous signing key stays published, so its tokens keep verifying until
    /// [`KeyRing::retire`] removes it.
    pub fn rotate(&self, signing: SigningKey) {
        let mut state = self.write();
        let kid = signing.kid().to_string();
        state
            .published
            .retain(|published| published.kid() != Some(kid.as_str()));
        state.published.push(Arc::new(signing.verification_key()));
        state.signing = Arc::new(signing);
    }

    /// Removes a key from the published set. Tokens it signed are refused from then on.
    ///
    /// Returns whether a key was removed. Fails for the current signing key, which
    /// must be rotated away first.
    pub fn retire(&self, kid: &str) -> Result<bool, JwtError> {
        let mut state = self.write();
        if state.signing.kid() == kid {
            return Err(JwtError::InvalidKey(
                "the current signing key cannot be retired".to_string(),
            ));
        }
        let before = state.published.len();
        state
            .published
            .retain(|published| published.kid() != Some(kid));
        Ok(state.published.len() != before)
    }

    /// The key ID of the key that signs.
    pub fn signing_kid(&self) -> String {
        self.read().signing.kid().to_string()
    }

    /// The key IDs of every published key, in publication order.
    pub fn kids(&self) -> Vec<String> {
        self.read()
            .published
            .iter()
            .filter_map(|key| key.kid().map(str::to_string))
            .collect()
    }

    /// Signs `claims` with the current signing key. See [`SigningKey::sign`].
    pub fn sign<C: Serialize>(&self, claims: &C) -> Result<String, JwtError> {
        let signing = self.read().signing.clone();
        signing.sign(claims)
    }

    /// The published keys as a JWKS document.
    pub fn jwks(&self) -> JwkSet {
        JwkSet {
            keys: self
                .read()
                .published
                .iter()
                .map(|key| key.jwk().clone())
                .collect(),
        }
    }
}

#[async_trait]
impl KeySource for KeyRing {
    async fn keys_for(&self, kid: Option<&str>) -> Result<Vec<Arc<VerificationKey>>, JwtError> {
        let state = self.read();
        Ok(match kid {
            Some(kid) => state
                .published
                .iter()
                .filter(|key| key.kid() == Some(kid))
                .cloned()
                .collect(),
            None => state.published.clone(),
        })
    }
}
