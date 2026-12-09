use crate::{OidcError, OidcResult};
use ras_jwt_core::{HttpLimits, RemoteJwksConfig, SignatureAlgorithm};
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;
use url::Url;

/// Query parameters this crate sets itself. Neither the provider configuration nor a
/// login request may set them: many providers honour the last occurrence of a
/// repeated parameter, so a second `redirect_uri` or `state` would hand the code to
/// someone else, and a `request` object overrides everything.
pub(crate) const RESERVED_AUTH_PARAMS: &[&str] = &[
    "response_type",
    "client_id",
    "client_secret",
    "redirect_uri",
    "state",
    "nonce",
    "scope",
    "code_challenge",
    "code_challenge_method",
    "grant_type",
    "code",
    "code_verifier",
    "request",
    "request_uri",
    "response_mode",
    "resource",
    "audience",
    "id_token_hint",
];

pub(crate) fn reject_reserved_params<'a>(
    keys: impl IntoIterator<Item = &'a String>,
    source: &str,
) -> OidcResult<()> {
    for key in keys {
        if RESERVED_AUTH_PARAMS
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(key))
        {
            return Err(OidcError::Config(format!(
                "{source} may not set the reserved parameter `{key}`"
            )));
        }
    }
    Ok(())
}

/// How the client authenticates at the token endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientAuthMethod {
    /// `client_secret_basic`: the credentials go in the `Authorization` header.
    Basic,
    /// `client_secret_post`: the credentials go in the form body.
    Post,
    /// `none`: a public client, protected by PKCE alone.
    None,
}

/// One OpenID Connect provider to sign in with.
///
/// Only the issuer is configured. The endpoints and the key set come from the
/// provider's discovery document.
///
/// `Debug` redacts the client secret.
#[derive(Clone)]
#[non_exhaustive]
pub struct OidcProviderConfig {
    /// The ID this provider is registered under. Non-empty and without `:`.
    pub provider_id: String,
    /// The issuer identifier, such as `https://accounts.google.com`. It must equal
    /// the `issuer` of the discovery document and the `iss` of every `id_token`,
    /// character for character.
    pub issuer: String,
    /// The client ID registered with the provider.
    pub client_id: String,
    /// The client secret. `None` for a public client.
    pub client_secret: Option<String>,
    /// The callback URL registered with the provider.
    pub redirect_uri: String,
    /// Scopes to request. `openid` is added when it is absent.
    pub scopes: Vec<String>,
    /// Extra query parameters for every authorization request, such as `prompt`.
    pub auth_params: HashMap<String, String>,
    /// Algorithms an `id_token` may be signed with.
    pub allowed_algorithms: Vec<SignatureAlgorithm>,
    /// Algorithm pinned to an RSA key that the provider publishes without `alg`.
    pub rsa_default_algorithm: SignatureAlgorithm,
    /// Token endpoint authentication. `None` picks from the discovery document:
    /// `client_secret_basic` when the provider lists it or lists nothing,
    /// `client_secret_post` otherwise, and `none` without a client secret.
    pub client_auth: Option<ClientAuthMethod>,
    /// Tolerance for clock differences, applied to `exp` and `iat`, in seconds.
    pub leeway_secs: u64,
    /// Additional `id_token` claims copied into `VerifiedIdentity::metadata`.
    pub metadata_claims: Vec<String>,
    /// Accept `http://` for the issuer and its endpoints. Only for a provider on
    /// the local machine; codes, tokens and the client secret travel over these URLs.
    pub allow_insecure_endpoints: bool,
}

impl OidcProviderConfig {
    /// A configuration with the scopes `openid`, `email` and `profile`, the
    /// algorithms `RS256`, `PS256`, `ES256`, `ES384` and `EdDSA`, and a leeway of 60
    /// seconds.
    pub fn new(
        provider_id: impl Into<String>,
        issuer: impl Into<String>,
        client_id: impl Into<String>,
        redirect_uri: impl Into<String>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            issuer: issuer.into(),
            client_id: client_id.into(),
            client_secret: None,
            redirect_uri: redirect_uri.into(),
            scopes: vec![
                "openid".to_string(),
                "email".to_string(),
                "profile".to_string(),
            ],
            auth_params: HashMap::new(),
            allowed_algorithms: vec![
                SignatureAlgorithm::Rs256,
                SignatureAlgorithm::Ps256,
                SignatureAlgorithm::Es256,
                SignatureAlgorithm::Es384,
                SignatureAlgorithm::EdDsa,
            ],
            rsa_default_algorithm: SignatureAlgorithm::Rs256,
            client_auth: None,
            leeway_secs: 60,
            metadata_claims: Vec::new(),
            allow_insecure_endpoints: false,
        }
    }

    /// Sets the client secret.
    pub fn with_client_secret(mut self, secret: impl Into<String>) -> Self {
        self.client_secret = Some(secret.into());
        self
    }

    /// Replaces the scopes.
    pub fn with_scopes<S: Into<String>>(mut self, scopes: impl IntoIterator<Item = S>) -> Self {
        self.scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// Adds a query parameter to every authorization request.
    pub fn with_auth_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.auth_params.insert(name.into(), value.into());
        self
    }

    /// Replaces the algorithm allow-list.
    pub fn with_allowed_algorithms(
        mut self,
        algorithms: impl IntoIterator<Item = SignatureAlgorithm>,
    ) -> Self {
        self.allowed_algorithms = algorithms.into_iter().collect();
        self
    }

    /// Fixes the token endpoint authentication method.
    pub fn with_client_auth(mut self, method: ClientAuthMethod) -> Self {
        self.client_auth = Some(method);
        self
    }

    /// Sets the clock tolerance.
    pub fn with_leeway_secs(mut self, leeway_secs: u64) -> Self {
        self.leeway_secs = leeway_secs;
        self
    }

    /// Names the additional claims that reach `VerifiedIdentity::metadata`.
    pub fn with_metadata_claims<S: Into<String>>(
        mut self,
        claims: impl IntoIterator<Item = S>,
    ) -> Self {
        self.metadata_claims = claims.into_iter().map(Into::into).collect();
        self
    }

    /// Accepts `http://` URLs. See [`OidcProviderConfig::allow_insecure_endpoints`].
    pub fn allow_insecure_endpoints(mut self) -> Self {
        self.allow_insecure_endpoints = true;
        self
    }

    /// Checks the configuration.
    ///
    /// Fails for an empty provider ID or one containing `:`, an empty client ID, an
    /// issuer or redirect URI that is not a URL, an issuer with a query or fragment,
    /// an issuer that is not `https://` unless insecure endpoints are allowed, an
    /// empty algorithm allow-list, and a reserved name in `auth_params`.
    pub fn validate(&self) -> OidcResult<()> {
        if self.provider_id.is_empty() || self.provider_id.contains(':') {
            return Err(OidcError::Config(format!(
                "provider_id {:?} must be non-empty and must not contain ':'",
                self.provider_id
            )));
        }
        if self.client_id.is_empty() {
            return Err(OidcError::Config("client_id must not be empty".to_string()));
        }
        let issuer = Url::parse(&self.issuer)
            .map_err(|_| OidcError::Config("issuer is not a URL".to_string()))?;
        if issuer.query().is_some() || issuer.fragment().is_some() {
            return Err(OidcError::Config(
                "issuer must not have a query or a fragment".to_string(),
            ));
        }
        check_scheme(&issuer, "issuer", self.allow_insecure_endpoints)
            .map_err(OidcError::Config)?;
        Url::parse(&self.redirect_uri)
            .map_err(|_| OidcError::Config("redirect_uri is not a URL".to_string()))?;
        if self.allowed_algorithms.is_empty() {
            return Err(OidcError::Config(
                "allowed_algorithms must not be empty".to_string(),
            ));
        }
        reject_reserved_params(self.auth_params.keys(), "auth_params")
    }
}

/// `https` always passes; `http` only when insecure endpoints are allowed.
pub(crate) fn check_scheme(url: &Url, name: &str, allow_insecure: bool) -> Result<(), String> {
    match url.scheme() {
        "https" => Ok(()),
        "http" if allow_insecure => Ok(()),
        _ => Err(format!("{name} must use https://")),
    }
}

impl fmt::Debug for OidcProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcProviderConfig")
            .field("provider_id", &self.provider_id)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("redirect_uri", &self.redirect_uri)
            .field("scopes", &self.scopes)
            .field("auth_params", &self.auth_params)
            .field("allowed_algorithms", &self.allowed_algorithms)
            .field("rsa_default_algorithm", &self.rsa_default_algorithm)
            .field("client_auth", &self.client_auth)
            .field("leeway_secs", &self.leeway_secs)
            .field("metadata_claims", &self.metadata_claims)
            .field("allow_insecure_endpoints", &self.allow_insecure_endpoints)
            .finish()
    }
}

/// Settings shared by every provider of one [`crate::OidcProvider`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct OidcSettings {
    /// How long a started login may take to come back. Default 10 minutes.
    pub state_ttl: Duration,
    /// How long a discovery document is used before it is fetched again. Default 1 hour.
    pub discovery_ttl: Duration,
    /// Shortest time between two discovery attempts after a failure. Default 10 seconds.
    pub discovery_retry_interval: Duration,
    /// Timeout and size limit for discovery and token requests.
    pub limits: HttpLimits,
    /// Caching and fetch limits for each provider's key set.
    pub jwks: RemoteJwksConfig,
}

impl Default for OidcSettings {
    fn default() -> Self {
        Self {
            state_ttl: Duration::from_secs(600),
            discovery_ttl: Duration::from_secs(3600),
            discovery_retry_interval: Duration::from_secs(10),
            limits: HttpLimits::default(),
            jwks: RemoteJwksConfig::default(),
        }
    }
}

impl OidcSettings {
    /// Sets [`OidcSettings::state_ttl`].
    pub fn with_state_ttl(mut self, ttl: Duration) -> Self {
        self.state_ttl = ttl;
        self
    }

    /// Sets [`OidcSettings::discovery_ttl`].
    pub fn with_discovery_ttl(mut self, ttl: Duration) -> Self {
        self.discovery_ttl = ttl;
        self
    }

    /// Sets [`OidcSettings::limits`].
    pub fn with_limits(mut self, limits: HttpLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Sets [`OidcSettings::jwks`].
    pub fn with_jwks(mut self, jwks: RemoteJwksConfig) -> Self {
        self.jwks = jwks;
        self
    }
}
