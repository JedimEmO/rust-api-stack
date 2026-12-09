use crate::config::check_scheme;
use crate::{OidcError, OidcProviderConfig, OidcResult};
use ras_jwt_core::http::get_json;
use ras_jwt_core::{HttpClient, HttpLimits};
use serde::Deserialize;
use tracing::warn;
use url::Url;

/// The parts of a provider's discovery document this crate uses.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct ProviderMetadata {
    /// The issuer identifier. Equal to the configured issuer.
    pub issuer: String,
    /// Where the browser is sent to sign in.
    pub authorization_endpoint: String,
    /// Where the authorization code is exchanged.
    pub token_endpoint: String,
    /// Where the provider publishes its signing keys.
    pub jwks_uri: String,
    /// The UserInfo endpoint, when the provider has one. It is not called here.
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    /// Client authentication methods the token endpoint supports. Empty when the
    /// document does not say; the default is then `client_secret_basic`.
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Vec<String>,
    /// Algorithms the provider signs `id_token`s with, as it declares them.
    #[serde(default)]
    pub id_token_signing_alg_values_supported: Vec<String>,
    /// Whether the provider adds the `iss` parameter to the authorization response
    /// (RFC 9207). When it does, a callback without it is refused.
    #[serde(default)]
    pub authorization_response_iss_parameter_supported: bool,
}

/// The discovery URL of an issuer: the issuer with `/.well-known/openid-configuration`
/// appended, as OpenID Connect Discovery defines it.
pub fn discovery_url(issuer: &str) -> String {
    format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    )
}

/// Fetches and checks the discovery document of `config.issuer`.
///
/// The document is refused when its `issuer` differs from the configured one, since a
/// document for another issuer would redirect the whole login. Every endpoint must be
/// an `https://` URL, unless the configuration allows insecure endpoints.
pub(crate) async fn discover(
    client: &dyn HttpClient,
    config: &OidcProviderConfig,
    limits: HttpLimits,
) -> OidcResult<ProviderMetadata> {
    let url = discovery_url(&config.issuer);
    let metadata: ProviderMetadata = get_json(client, &url, limits).await.map_err(|error| {
        warn!(provider = %config.provider_id, %error, "OpenID Connect discovery request failed");
        OidcError::Discovery(error.to_string())
    })?;

    if metadata.issuer != config.issuer {
        return Err(OidcError::Discovery(
            "the document names another issuer than the configured one".to_string(),
        ));
    }
    let endpoints = [
        (
            "authorization_endpoint",
            Some(&metadata.authorization_endpoint),
        ),
        ("token_endpoint", Some(&metadata.token_endpoint)),
        ("jwks_uri", Some(&metadata.jwks_uri)),
        ("userinfo_endpoint", metadata.userinfo_endpoint.as_ref()),
    ];
    for (name, endpoint) in endpoints {
        let Some(endpoint) = endpoint else { continue };
        let parsed = Url::parse(endpoint)
            .map_err(|_| OidcError::Discovery(format!("{name} is not a URL")))?;
        check_scheme(&parsed, name, config.allow_insecure_endpoints)
            .map_err(OidcError::Discovery)?;
    }
    Ok(metadata)
}
