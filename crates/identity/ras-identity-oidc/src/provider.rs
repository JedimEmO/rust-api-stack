use crate::config::{ClientAuthMethod, reject_reserved_params};
use crate::discovery::{ProviderMetadata, discover};
use crate::id_token::{IdTokenClaims, validate_claims};
use crate::state::{OidcStateStore, PendingLogin};
use crate::{IdTokenError, OidcError, OidcProviderConfig, OidcResult, OidcSettings};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use ras_identity_core::{IdentityError, IdentityProvider, IdentityResult, VerifiedIdentity};
use ras_jwt_core::http::fetch;
use ras_jwt_core::{HttpClient, JwtValidator, RemoteJwks, Validation, unix_now};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use tracing::{info, warn};
use url::Url;

/// Options for one login.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct LoginRequest {
    /// Extra query parameters for this authorization request, such as `login_hint`.
    pub additional_params: HashMap<String, String>,
    /// A value to get back in [`OidcLogin::context`], such as the URL to return to.
    /// It is stored with the pending login and never sent to the provider.
    pub context: Option<serde_json::Value>,
    /// How the login is bound to the browser that starts it.
    pub binding: LoginBinding,
}

/// How a login is bound to the browser that starts it.
///
/// Without a binding, an attacker can start a login, stop before the callback, and
/// trick a victim's browser into finishing it. The victim is then signed in as the
/// attacker. The binding is a value only the starting browser holds, typically in a
/// cookie, and the callback must present it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum LoginBinding {
    /// Generate a random binding and return it in [`LoginRedirect::binding`].
    #[default]
    Generate,
    /// Use this value, for instance an existing pre-login session ID. An empty one is refused.
    Provided(String),
    /// No binding. Only for flows without a browser.
    Unbound,
}

impl LoginRequest {
    /// A request with a generated binding and nothing else.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a query parameter to the authorization request.
    pub fn with_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.additional_params.insert(name.into(), value.into());
        self
    }

    /// Attaches a value that comes back in [`OidcLogin::context`].
    pub fn with_context(mut self, context: serde_json::Value) -> Self {
        self.context = Some(context);
        self
    }

    /// Sets how the login is bound to the browser.
    pub fn with_binding(mut self, binding: LoginBinding) -> Self {
        self.binding = binding;
        self
    }
}

/// Where to send the browser, and what to remember about it.
///
/// `Debug` redacts the binding.
#[derive(Clone)]
#[non_exhaustive]
pub struct LoginRedirect {
    /// The authorization URL to redirect the browser to.
    pub url: String,
    /// The `state` parameter of this login.
    pub state: String,
    /// The binding to store with the browser, in an `HttpOnly`, `Secure` cookie, and
    /// to pass back in [`LoginCallback::binding`]. `None` for an unbound login.
    pub binding: Option<String>,
}

impl fmt::Debug for LoginRedirect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginRedirect")
            .field("url", &self.url)
            .field("state", &self.state)
            .field("binding", &self.binding.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// The parameters of the provider's redirect back, plus the binding.
///
/// The query parameters deserialize straight into it. `Debug` redacts the code and
/// the binding.
#[derive(Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LoginCallback {
    /// The `state` parameter.
    pub state: String,
    /// The authorization code. Absent when the provider reports an error.
    #[serde(default)]
    pub code: Option<String>,
    /// The error code, when the provider refused.
    #[serde(default)]
    pub error: Option<String>,
    /// The provider's description of the error. Logged, never returned.
    #[serde(default)]
    pub error_description: Option<String>,
    /// The `iss` response parameter of RFC 9207, when the provider sends it.
    #[serde(default)]
    pub iss: Option<String>,
    /// The binding from [`LoginRedirect::binding`], as the browser presents it. It
    /// is not a query parameter; read it from the cookie.
    #[serde(default)]
    pub binding: Option<String>,
}

impl LoginCallback {
    /// A callback with a `state` and an authorization `code`.
    pub fn new(state: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            state: state.into(),
            code: Some(code.into()),
            ..Self::default()
        }
    }

    /// Sets the binding the browser presented.
    pub fn with_binding(mut self, binding: impl Into<String>) -> Self {
        self.binding = Some(binding.into());
        self
    }

    /// Sets the `iss` response parameter.
    pub fn with_iss(mut self, iss: impl Into<String>) -> Self {
        self.iss = Some(iss.into());
        self
    }
}

impl fmt::Debug for LoginCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginCallback")
            .field("state", &self.state)
            .field("code", &self.code.as_ref().map(|_| "[REDACTED]"))
            .field("error", &self.error)
            .field("error_description", &self.error_description)
            .field("iss", &self.iss)
            .field("binding", &self.binding.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// The tokens of a completed login. `Debug` shows which are present, not their values.
#[derive(Clone)]
#[non_exhaustive]
pub struct TokenSet {
    /// The `id_token`, as the provider sent it. Its signature has been verified.
    pub id_token: String,
    /// The access token, when one was issued. It is opaque here and not validated.
    pub access_token: Option<String>,
    /// The refresh token, when one was issued.
    pub refresh_token: Option<String>,
    /// Lifetime of the access token in seconds, as the provider states it.
    pub expires_in: Option<u64>,
    /// The granted scope, when the provider states it.
    pub scope: Option<String>,
}

impl fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSet")
            .field("id_token", &"[REDACTED]")
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish()
    }
}

/// A completed login.
///
/// The user is identified by `issuer` and `subject` together. A subject is unique
/// only within its issuer, and an email address is not an identifier at all.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct OidcLogin {
    /// The provider the login went through, as registered here.
    pub provider_id: String,
    /// The issuer that vouches for the user.
    pub issuer: String,
    /// The user's identifier at that issuer.
    pub subject: String,
    /// The verified claims of the `id_token`.
    pub claims: IdTokenClaims,
    /// The value attached with [`LoginRequest::with_context`].
    pub context: Option<serde_json::Value>,
    /// The tokens the provider issued.
    pub tokens: TokenSet,
}

/// The payload [`IdentityProvider::verify`] takes: a callback and its provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcAuthPayload {
    /// The provider the login was started for.
    pub provider_id: String,
    /// The callback parameters and the binding.
    #[serde(flatten)]
    pub callback: LoginCallback,
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

struct Discovered {
    metadata: Arc<ProviderMetadata>,
    jwks: Arc<RemoteJwks>,
    fetched_at: Instant,
}

struct Registered {
    config: OidcProviderConfig,
    discovered: tokio::sync::Mutex<DiscoveryState>,
}

#[derive(Default)]
struct DiscoveryState {
    current: Option<Discovered>,
    failed_at: Option<Instant>,
}

struct Inner {
    http: Arc<dyn HttpClient>,
    store: Arc<dyn OidcStateStore>,
    settings: OidcSettings,
    providers: RwLock<HashMap<String, Arc<Registered>>>,
}

/// OpenID Connect sign-in: the authorization code flow with PKCE, against any number
/// of providers.
///
/// [`OidcProvider::start_login`] returns the URL to send the browser to, and
/// [`OidcProvider::complete_login`] turns the provider's redirect back into an
/// [`OidcLogin`]. The type also implements [`IdentityProvider`] under the ID `"oidc"`,
/// so `ras-identity-session` can issue a session from a callback.
///
/// Clones share their providers, caches and state store.
#[derive(Clone)]
pub struct OidcProvider {
    inner: Arc<Inner>,
}

fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

impl OidcProvider {
    /// A provider that sends every request through `http` and keeps pending logins
    /// in `store`, with the default [`OidcSettings`].
    ///
    /// No HTTP client is built here. Pass one that fits where the issuer URLs come
    /// from: `ReqwestHttpClient` (behind the `reqwest` feature) for issuers you
    /// chose yourself, or a client that refuses private addresses when users supply
    /// them.
    pub fn new(http: Arc<dyn HttpClient>, store: Arc<dyn OidcStateStore>) -> Self {
        Self::with_settings(http, store, OidcSettings::default())
    }

    /// A provider with its own settings.
    pub fn with_settings(
        http: Arc<dyn HttpClient>,
        store: Arc<dyn OidcStateStore>,
        settings: OidcSettings,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                http,
                store,
                settings,
                providers: RwLock::default(),
            }),
        }
    }

    /// Registers a provider, replacing one with the same ID.
    ///
    /// Nothing is fetched yet; discovery runs at the first login, or when
    /// [`OidcProvider::metadata`] is called. Fails when the configuration does not
    /// pass [`OidcProviderConfig::validate`].
    pub fn add_provider(&self, config: OidcProviderConfig) -> OidcResult<()> {
        config.validate()?;
        let registered = Arc::new(Registered {
            config,
            discovered: tokio::sync::Mutex::new(DiscoveryState::default()),
        });
        self.providers_mut()
            .insert(registered.config.provider_id.clone(), registered);
        Ok(())
    }

    /// Removes a provider. Logins already started for it can no longer complete.
    /// Returns whether it was registered.
    pub fn remove_provider(&self, provider_id: &str) -> bool {
        self.providers_mut().remove(provider_id).is_some()
    }

    /// The IDs of the registered providers.
    pub fn provider_ids(&self) -> Vec<String> {
        self.providers().keys().cloned().collect()
    }

    fn providers(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, Arc<Registered>>> {
        self.inner
            .providers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn providers_mut(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, Arc<Registered>>> {
        self.inner
            .providers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn registered(&self, provider_id: &str) -> OidcResult<Arc<Registered>> {
        self.providers()
            .get(provider_id)
            .cloned()
            .ok_or_else(|| OidcError::UnknownProvider(provider_id.to_string()))
    }

    /// The provider's discovery document, fetched when it is not cached.
    ///
    /// Call it at start-up to find a misconfigured issuer before the first user does.
    pub async fn metadata(&self, provider_id: &str) -> OidcResult<Arc<ProviderMetadata>> {
        let registered = self.registered(provider_id)?;
        Ok(self.discovered(&registered).await?.0)
    }

    /// The discovery document and key set, from the cache when it is fresh.
    ///
    /// One caller fetches while the others wait for it. A stale document stays in
    /// use when a refresh fails. After a failure, no new attempt is made for
    /// [`OidcSettings::discovery_retry_interval`].
    async fn discovered(
        &self,
        registered: &Registered,
    ) -> OidcResult<(Arc<ProviderMetadata>, Arc<RemoteJwks>)> {
        let settings = &self.inner.settings;
        let mut state = registered.discovered.lock().await;
        let now = Instant::now();
        if let Some(current) = &state.current
            && now.duration_since(current.fetched_at) < settings.discovery_ttl
        {
            return Ok((current.metadata.clone(), current.jwks.clone()));
        }
        let recently_failed = state
            .failed_at
            .is_some_and(|at| now.duration_since(at) < settings.discovery_retry_interval);
        if !recently_failed {
            match discover(
                self.inner.http.as_ref(),
                &registered.config,
                settings.limits,
            )
            .await
            {
                Ok(metadata) => {
                    // Keep the key cache when the key set has not moved.
                    let jwks = match &state.current {
                        Some(current) if current.jwks.url() == metadata.jwks_uri => {
                            current.jwks.clone()
                        }
                        _ => Arc::new(RemoteJwks::with_config(
                            metadata.jwks_uri.clone(),
                            self.inner.http.clone(),
                            settings.jwks.clone().with_rsa_default_algorithm(
                                registered.config.rsa_default_algorithm,
                            ),
                        )),
                    };
                    let metadata = Arc::new(metadata);
                    state.current = Some(Discovered {
                        metadata: metadata.clone(),
                        jwks: jwks.clone(),
                        fetched_at: now,
                    });
                    state.failed_at = None;
                    return Ok((metadata, jwks));
                }
                Err(error) => {
                    state.failed_at = Some(now);
                    if state.current.is_none() {
                        return Err(error);
                    }
                    warn!(
                        provider = %registered.config.provider_id,
                        %error,
                        "discovery refresh failed; using the previous document"
                    );
                }
            }
        }
        match &state.current {
            Some(current) => Ok((current.metadata.clone(), current.jwks.clone())),
            None => Err(OidcError::Discovery(
                "the last attempt failed; retrying later".to_string(),
            )),
        }
    }

    /// Starts a login and returns the URL to send the browser to.
    ///
    /// Every login gets a fresh `state`, nonce and PKCE verifier, stored as a
    /// [`PendingLogin`] for [`OidcSettings::state_ttl`]. With the default
    /// [`LoginBinding::Generate`], store [`LoginRedirect::binding`] in a cookie
    /// before redirecting.
    ///
    /// Fails for an unknown provider, a failed discovery, an empty binding, and a reserved
    /// name in the request's parameters.
    pub async fn start_login(
        &self,
        provider_id: &str,
        request: LoginRequest,
    ) -> OidcResult<LoginRedirect> {
        let registered = self.registered(provider_id)?;
        let config = &registered.config;
        reject_reserved_params(request.additional_params.keys(), "additional_params")?;
        let (metadata, _) = self.discovered(&registered).await?;

        let state = random_token();
        let nonce = random_token();
        let code_verifier = format!("{}{}", random_token(), random_token());
        let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()));
        let binding = match request.binding {
            LoginBinding::Generate => Some(random_token()),
            // Any callback without a binding would match an empty one.
            LoginBinding::Provided(binding) if binding.is_empty() => {
                return Err(OidcError::Config("the login binding is empty".to_string()));
            }
            LoginBinding::Provided(binding) => Some(binding),
            LoginBinding::Unbound => None,
        };

        let mut scopes = config.scopes.clone();
        if !scopes.iter().any(|scope| scope == "openid") {
            scopes.insert(0, "openid".to_string());
        }

        let mut url = Url::parse(&metadata.authorization_endpoint)
            .map_err(|_| OidcError::Discovery("authorization_endpoint is not a URL".to_string()))?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &config.client_id)
                .append_pair("redirect_uri", &config.redirect_uri)
                .append_pair("scope", &scopes.join(" "))
                .append_pair("state", &state)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge", &code_challenge)
                .append_pair("code_challenge_method", "S256");
            for (name, value) in config.auth_params.iter().chain(&request.additional_params) {
                query.append_pair(name, value);
            }
        }

        let now = unix_now();
        let ttl = i64::try_from(self.inner.settings.state_ttl.as_secs()).unwrap_or(i64::MAX);
        self.inner
            .store
            .store(PendingLogin {
                state: state.clone(),
                provider_id: config.provider_id.clone(),
                issuer: config.issuer.clone(),
                client_id: config.client_id.clone(),
                redirect_uri: config.redirect_uri.clone(),
                code_verifier,
                nonce,
                binding: binding.clone(),
                created_at: now,
                expires_at: now.saturating_add(ttl),
                context: request.context,
            })
            .await?;

        info!(provider = %config.provider_id, "started OpenID Connect login");
        Ok(LoginRedirect {
            url: url.into(),
            state,
            binding,
        })
    }

    /// Completes a login from the provider's redirect back.
    ///
    /// The checks run in this order, and the first failure is returned:
    ///
    /// 1. The `state` names a pending login. It is consumed here, so a second
    ///    callback with the same `state` fails whatever the first one's outcome.
    /// 2. The login has not expired, and was started for this provider, issuer,
    ///    client and redirect URI.
    /// 3. The callback presents the login's binding.
    /// 4. The `iss` response parameter, when present, is the issuer. It must be
    ///    present when the provider announces that it sends it.
    /// 5. The provider did not report an error, and sent a code.
    /// 6. The token endpoint accepts the code and the PKCE verifier.
    /// 7. The `id_token` is signed by a key from the provider's JWKS, under the
    ///    algorithm pinned to that key, and the algorithm is on the allow-list.
    /// 8. Its `iss`, `aud`, `azp`, `exp`, `iat`, `nonce` and `sub` are right, and
    ///    `at_hash` matches the access token when both are present.
    pub async fn complete_login(
        &self,
        provider_id: &str,
        callback: LoginCallback,
    ) -> OidcResult<OidcLogin> {
        let registered = self.registered(provider_id)?;
        let config = &registered.config;

        let pending = self
            .inner
            .store
            .take(&callback.state)
            .await?
            .ok_or(OidcError::StateNotFound)?;
        if pending.expires_at <= unix_now() {
            return Err(OidcError::StateNotFound);
        }
        if pending.state != callback.state
            || pending.provider_id != config.provider_id
            || pending.issuer != config.issuer
            || pending.client_id != config.client_id
            || pending.redirect_uri != config.redirect_uri
        {
            return Err(OidcError::InvalidState);
        }
        if let Some(expected) = &pending.binding {
            let presented = callback.binding.as_deref();
            if !presented.is_some_and(|presented| constant_time_eq(expected, presented)) {
                return Err(OidcError::InvalidState);
            }
        }

        let (metadata, jwks) = self.discovered(&registered).await?;
        match callback.iss.as_deref() {
            Some(iss) if iss != config.issuer => return Err(OidcError::InvalidState),
            None if metadata.authorization_response_iss_parameter_supported => {
                return Err(OidcError::InvalidState);
            }
            _ => {}
        }

        if let Some(error) = &callback.error {
            warn!(
                provider = %config.provider_id,
                error = %error,
                description = callback.error_description.as_deref().unwrap_or(""),
                "provider returned an error on the callback"
            );
            return Err(OidcError::ProviderDenied {
                error: error.clone(),
            });
        }
        let code = callback.code.as_deref().ok_or(OidcError::InvalidCallback)?;

        let tokens = self
            .exchange_code(config, &metadata, code, &pending)
            .await?;
        let id_token = tokens.id_token.ok_or(OidcError::MissingIdToken)?;

        let validation = Validation::new(config.issuer.clone(), config.client_id.clone())
            .with_algorithms(config.allowed_algorithms.iter().copied())
            .with_leeway_secs(config.leeway_secs)
            .allow_missing_kid();
        let verified = JwtValidator::new(jwks, validation)
            .verify_signature(&id_token)
            .await
            .map_err(IdTokenError::Signature)?;
        let claims = validate_claims(
            &verified,
            config,
            &pending.nonce,
            tokens.access_token.as_deref(),
            unix_now(),
        )?;

        info!(provider = %config.provider_id, "completed OpenID Connect login");
        Ok(OidcLogin {
            provider_id: config.provider_id.clone(),
            issuer: claims.iss.clone(),
            subject: claims.sub.clone(),
            claims,
            context: pending.context,
            tokens: TokenSet {
                id_token,
                access_token: tokens.access_token,
                refresh_token: tokens.refresh_token,
                expires_in: tokens.expires_in,
                scope: tokens.scope,
            },
        })
    }

    async fn exchange_code(
        &self,
        config: &OidcProviderConfig,
        metadata: &ProviderMetadata,
        code: &str,
        pending: &PendingLogin,
    ) -> OidcResult<TokenResponse> {
        let method = match (config.client_auth, &config.client_secret) {
            (Some(method), _) => method,
            (None, None) => ClientAuthMethod::None,
            (None, Some(_)) => {
                let supported = &metadata.token_endpoint_auth_methods_supported;
                if supported.is_empty() || supported.iter().any(|m| m == "client_secret_basic") {
                    ClientAuthMethod::Basic
                } else {
                    ClientAuthMethod::Post
                }
            }
        };
        let secret = config.client_secret.as_deref().unwrap_or_default();

        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", pending.redirect_uri.as_str()),
            ("code_verifier", pending.code_verifier.as_str()),
        ];
        let mut request = http::Request::builder()
            .method(http::Method::POST)
            .uri(&metadata.token_endpoint)
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(http::header::ACCEPT, "application/json");
        match method {
            ClientAuthMethod::Basic => {
                // RFC 6749 2.3.1: both parts are form-encoded before base64.
                let encode = |value: &str| -> String {
                    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
                };
                let credentials =
                    STANDARD.encode(format!("{}:{}", encode(&config.client_id), encode(secret)));
                request =
                    request.header(http::header::AUTHORIZATION, format!("Basic {credentials}"));
            }
            ClientAuthMethod::Post => {
                form.push(("client_id", config.client_id.as_str()));
                form.push(("client_secret", secret));
            }
            ClientAuthMethod::None => form.push(("client_id", config.client_id.as_str())),
        }
        let body = serde_urlencoded::to_string(&form).map_err(|_| {
            OidcError::TokenExchange("the request could not be encoded".to_string())
        })?;
        let request = request
            .body(body.into_bytes())
            .map_err(|_| OidcError::TokenExchange("token_endpoint is not a URL".to_string()))?;

        // The response body may hold tokens, and an error body may echo the code.
        // Neither is logged or returned; only the client's own message is.
        let body = fetch(
            self.inner.http.as_ref(),
            request,
            self.inner.settings.limits,
        )
        .await
        .map_err(|error| {
            warn!(provider = %config.provider_id, %error, "token request failed");
            OidcError::TokenExchange(error.to_string())
        })?;
        serde_json::from_slice(&body).map_err(|_| {
            OidcError::TokenExchange("the response is not a token response".to_string())
        })
    }
}

impl OidcLogin {
    /// The login as a `VerifiedIdentity` of the provider `oidc:<provider_id>`.
    ///
    /// The subject is the `sub` claim. The metadata holds `issuer`, `email_verified`
    /// when the token states it, and the claims named in
    /// [`OidcProviderConfig::metadata_claims`]. The email address is passed on as
    /// the provider gave it; check `email_verified` before relying on it.
    pub fn to_verified_identity(&self, metadata_claims: &[String]) -> VerifiedIdentity {
        let mut metadata = serde_json::Map::new();
        metadata.insert("issuer".to_string(), serde_json::json!(self.issuer));
        if let Some(verified) = self.claims.email_verified {
            metadata.insert("email_verified".to_string(), serde_json::json!(verified));
        }
        for claim in metadata_claims {
            if let Some(value) = self.claims.additional.get(claim) {
                metadata.insert(claim.clone(), value.clone());
            }
        }
        VerifiedIdentity {
            provider_id: format!("oidc:{}", self.provider_id),
            subject: self.subject.clone(),
            email: self.claims.email.clone(),
            display_name: self
                .claims
                .name
                .clone()
                .or_else(|| self.claims.preferred_username.clone()),
            metadata: Some(serde_json::Value::Object(metadata)),
        }
    }
}

#[async_trait]
impl IdentityProvider for OidcProvider {
    fn provider_id(&self) -> &str {
        "oidc"
    }

    /// Completes a login from an [`OidcAuthPayload`] and returns the identity
    /// `oidc:<provider_id>` with the `sub` claim as its subject.
    async fn verify(&self, auth_payload: serde_json::Value) -> IdentityResult<VerifiedIdentity> {
        let payload: OidcAuthPayload =
            serde_json::from_value(auth_payload).map_err(|_| IdentityError::InvalidPayload)?;
        let metadata_claims = self
            .registered(&payload.provider_id)
            .map(|registered| registered.config.metadata_claims.clone())
            .map_err(|error| IdentityError::ProviderError(error.to_string()))?;
        let login = self
            .complete_login(&payload.provider_id, payload.callback)
            .await
            .map_err(|error| IdentityError::ProviderError(error.to_string()))?;
        Ok(login.to_verified_identity(&metadata_claims))
    }
}
