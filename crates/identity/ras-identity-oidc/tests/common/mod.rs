//! A test OpenID Connect issuer that runs in the test process.
//!
//! It serves a discovery document, a JWKS and a token endpoint through the
//! `HttpClient` trait, signs `id_token`s with real keys, and checks the client's
//! requests as a real provider would: client authentication, a single-use code, the
//! redirect URI and the PKCE verifier. `Fault` makes it issue one specific bad token.
#![allow(dead_code)]

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use ras_identity_oidc::{
    HttpClient, HttpClientError, InMemoryStateStore, LoginCallback, LoginRedirect, LoginRequest,
    OidcLogin, OidcProvider, OidcProviderConfig, OidcResult, SignatureAlgorithm,
};
use ras_identity_session::{JwkSet, KeyRing, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const ISSUER: &str = "https://issuer.example.test";
pub const CLIENT_ID: &str = "ras-test-client";
pub const CLIENT_SECRET: &str = "s3cr3t/with:odd characters";
pub const REDIRECT_URI: &str = "https://app.example.test/auth/callback";
pub const SUBJECT: &str = "248289761001";

pub const RSA_A: &[u8] = include_bytes!("../keys/rsa-a.pem");
pub const RSA_A_PUBLIC: &[u8] = include_bytes!("../keys/rsa-a.pub.pem");
pub const RSA_B: &[u8] = include_bytes!("../keys/rsa-b.pem");
pub const ED_A: &[u8] = include_bytes!("../keys/ed25519-a.pem");

pub fn rsa(kid: &str, pem: &[u8]) -> SigningKey {
    SigningKey::from_pem(kid, SignatureAlgorithm::Rs256, pem).unwrap()
}

/// One thing the issuer does wrong when it builds the next `id_token`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    /// Signed by another key under the published key ID.
    BadSignature,
    WrongIssuer,
    WrongAudience,
    Expired,
    WrongNonce,
    NoNonce,
    IssuedInFuture,
    NoSubject,
    SeveralAudiencesWithoutAzp,
    ForeignAzp,
    BadAccessTokenHash,
    /// HS256 with the RSA public key PEM as the secret.
    HmacWithThePublicKey,
    /// `alg: none` and an empty signature.
    AlgNone,
    /// A valid PS256 signature by the RSA key that is published as an RS256 key.
    AnotherAlgorithmOfTheSameKey,
    /// Signed by a key the issuer does not publish, under a fresh key ID.
    UnknownKid,
    NoIdToken,
    /// The token endpoint answers 400 with an error body.
    TokenEndpointError,
}

struct Grant {
    client_id: String,
    redirect_uri: String,
    nonce: Option<String>,
    code_challenge: String,
    subject: String,
}

/// What the client sent to the token endpoint.
#[derive(Debug, Clone, Default)]
pub struct TokenRequest {
    pub authorization: Option<String>,
    pub form: HashMap<String, String>,
}

struct State {
    ring: KeyRing,
    grants: HashMap<String, Grant>,
    fault: Fault,
    discovery: serde_json::Value,
    token_requests: Vec<TokenRequest>,
    unknown_kids: usize,
}

pub struct MockIssuer {
    pub issuer: String,
    state: Mutex<State>,
    pub discovery_fetches: AtomicUsize,
    pub jwks_fetches: AtomicUsize,
}

impl MockIssuer {
    pub fn new() -> Arc<Self> {
        Self::at(ISSUER)
    }

    pub fn at(issuer: &str) -> Arc<Self> {
        let discovery = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
            "userinfo_endpoint": format!("{issuer}/userinfo"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
            "code_challenge_methods_supported": ["S256"],
        });
        Arc::new(Self {
            issuer: issuer.to_string(),
            state: Mutex::new(State {
                ring: KeyRing::new(rsa("rsa-1", RSA_A)),
                grants: HashMap::new(),
                fault: Fault::None,
                discovery,
                token_requests: Vec::new(),
                unknown_kids: 0,
            }),
            discovery_fetches: AtomicUsize::new(0),
            jwks_fetches: AtomicUsize::new(0),
        })
    }

    pub fn set_fault(&self, fault: Fault) {
        self.state.lock().unwrap().fault = fault;
    }

    /// Changes one member of the discovery document.
    pub fn set_discovery(&self, name: &str, value: serde_json::Value) {
        self.state.lock().unwrap().discovery[name] = value;
    }

    /// Starts signing with another key, and publishes it.
    pub fn rotate(&self, key: SigningKey) {
        self.state.lock().unwrap().ring.rotate(key);
    }

    pub fn retire(&self, kid: &str) {
        self.state.lock().unwrap().ring.retire(kid).unwrap();
    }

    pub fn jwks(&self) -> JwkSet {
        self.state.lock().unwrap().ring.jwks()
    }

    pub fn token_requests(&self) -> Vec<TokenRequest> {
        self.state.lock().unwrap().token_requests.clone()
    }

    pub fn jwks_fetches(&self) -> usize {
        self.jwks_fetches.load(Ordering::SeqCst)
    }

    pub fn discovery_fetches(&self) -> usize {
        self.discovery_fetches.load(Ordering::SeqCst)
    }

    /// The user signs in at the authorization endpoint. Returns the code the
    /// browser is redirected back with.
    pub fn authorize(&self, authorization_url: &str) -> String {
        let url = url::Url::parse(authorization_url).unwrap();
        assert!(authorization_url.starts_with(&format!("{}/authorize?", self.issuer)));
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["code_challenge_method"], "S256");
        assert!(params["scope"].split(' ').any(|scope| scope == "openid"));
        assert!(params["state"].len() >= 32);

        let mut state = self.state.lock().unwrap();
        let code = format!("code-{}", state.grants.len() + state.token_requests.len());
        state.grants.insert(
            code.clone(),
            Grant {
                client_id: params["client_id"].clone(),
                redirect_uri: params["redirect_uri"].clone(),
                nonce: params.get("nonce").cloned(),
                code_challenge: params["code_challenge"].clone(),
                subject: SUBJECT.to_string(),
            },
        );
        code
    }

    fn token_endpoint(&self, request: &http::Request<Vec<u8>>) -> http::Response<Vec<u8>> {
        let form: HashMap<String, String> = url::form_urlencoded::parse(request.body())
            .into_owned()
            .collect();
        let authorization = request
            .headers()
            .get(http::header::AUTHORIZATION)
            .map(|value| value.to_str().unwrap().to_string());
        let mut state = self.state.lock().unwrap();
        state.token_requests.push(TokenRequest {
            authorization: authorization.clone(),
            form: form.clone(),
        });

        let invalid = |error: &str| {
            json_response(
                400,
                &json!({"error": error, "error_description": "secret detail"}),
            )
        };
        if state.fault == Fault::TokenEndpointError {
            return invalid("server_error");
        }

        // Client authentication: Basic, or the secret in the form.
        let basic = format!(
            "Basic {}",
            STANDARD.encode(format!(
                "{}:{}",
                form_encode(CLIENT_ID),
                form_encode(CLIENT_SECRET)
            ))
        );
        let authenticated = authorization.as_deref() == Some(basic.as_str())
            || (form.get("client_id").map(String::as_str) == Some(CLIENT_ID)
                && form.get("client_secret").map(String::as_str) == Some(CLIENT_SECRET));
        if !authenticated {
            return invalid("invalid_client");
        }
        if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
            return invalid("unsupported_grant_type");
        }
        // A code is single use.
        let Some(grant) = form.get("code").and_then(|code| state.grants.remove(code)) else {
            return invalid("invalid_grant");
        };
        let challenge = form
            .get("code_verifier")
            .map(|verifier| URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())));
        if grant.client_id != CLIENT_ID
            || form.get("redirect_uri") != Some(&grant.redirect_uri)
            || challenge.as_deref() != Some(grant.code_challenge.as_str())
        {
            return invalid("invalid_grant");
        }

        let access_token = "access-token-value";
        let id_token = self.id_token(&mut state, &grant, access_token);
        let mut body = json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": 3600,
            "id_token": id_token,
        });
        if state.fault == Fault::NoIdToken {
            body.as_object_mut().unwrap().remove("id_token");
        }
        json_response(200, &body)
    }

    fn id_token(&self, state: &mut State, grant: &Grant, access_token: &str) -> String {
        let fault = state.fault;
        let now = unix_now();
        let at_hash = {
            let digest = Sha256::digest(access_token);
            URL_SAFE_NO_PAD.encode(&digest[..16])
        };
        let mut claims = json!({
            "iss": self.issuer,
            "sub": grant.subject,
            "aud": grant.client_id,
            "exp": now + 300,
            "iat": now,
            "auth_time": now,
            "nonce": grant.nonce,
            "at_hash": at_hash,
            "email": "alice@example.test",
            "email_verified": true,
            "name": "Alice Example",
            "groups": ["staff", "admins"],
            "locale": "nb",
        });
        match fault {
            Fault::WrongIssuer => claims["iss"] = json!("https://evil.example.test"),
            Fault::WrongAudience => claims["aud"] = json!("another-client"),
            Fault::Expired => {
                claims["exp"] = json!(now - 3600);
                claims["iat"] = json!(now - 7200);
            }
            Fault::WrongNonce => claims["nonce"] = json!("not-the-nonce-that-was-sent"),
            Fault::NoNonce => {
                claims.as_object_mut().unwrap().remove("nonce");
            }
            Fault::IssuedInFuture => claims["iat"] = json!(now + 3600),
            Fault::NoSubject => {
                claims.as_object_mut().unwrap().remove("sub");
            }
            Fault::SeveralAudiencesWithoutAzp => {
                claims["aud"] = json!([grant.client_id, "another-client"]);
            }
            Fault::ForeignAzp => claims["azp"] = json!("another-client"),
            Fault::BadAccessTokenHash => claims["at_hash"] = json!("AAAAAAAAAAAAAAAAAAAAAA"),
            _ => {}
        }

        let kid = state.ring.signing_kid();
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        match fault {
            Fault::BadSignature => rsa(&kid, RSA_B).sign(&claims).unwrap(),
            Fault::UnknownKid => {
                state.unknown_kids += 1;
                rsa(&format!("unpublished-{}", state.unknown_kids), RSA_B)
                    .sign(&claims)
                    .unwrap()
            }
            Fault::AnotherAlgorithmOfTheSameKey => {
                SigningKey::from_pem(kid, SignatureAlgorithm::Ps256, RSA_A)
                    .unwrap()
                    .sign(&claims)
                    .unwrap()
            }
            Fault::HmacWithThePublicKey => {
                let header = json!({"alg": "HS256", "typ": "JWT", "kid": kid});
                let signing_input =
                    format!("{}.{payload}", URL_SAFE_NO_PAD.encode(header.to_string()));
                let mut mac = Hmac::<Sha256>::new_from_slice(RSA_A_PUBLIC).unwrap();
                mac.update(signing_input.as_bytes());
                let signature = mac.finalize().into_bytes();
                format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
            }
            Fault::AlgNone => {
                let header = json!({"alg": "none", "typ": "JWT", "kid": kid});
                format!("{}.{payload}.", URL_SAFE_NO_PAD.encode(header.to_string()))
            }
            _ => state.ring.sign(&claims).unwrap(),
        }
    }
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn form_encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn json_response(status: u16, body: &serde_json::Value) -> http::Response<Vec<u8>> {
    http::Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(body.to_string().into_bytes())
        .unwrap()
}

#[async_trait]
impl HttpClient for MockIssuer {
    async fn execute(
        &self,
        request: http::Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, HttpClientError> {
        let uri = request.uri().to_string();
        let Some(path) = uri.strip_prefix(&self.issuer) else {
            return Err(HttpClientError::new(
                "the test issuer was asked for a foreign URL",
            ));
        };
        Ok(match (request.method().as_str(), path) {
            ("GET", "/.well-known/openid-configuration") => {
                self.discovery_fetches.fetch_add(1, Ordering::SeqCst);
                json_response(200, &self.state.lock().unwrap().discovery)
            }
            ("GET", "/jwks") => {
                self.jwks_fetches.fetch_add(1, Ordering::SeqCst);
                json_response(200, &serde_json::to_value(self.jwks()).unwrap())
            }
            ("POST", "/token") => self.token_endpoint(&request),
            _ => json_response(404, &json!({"error": "not_found"})),
        })
    }
}

pub fn config() -> OidcProviderConfig {
    OidcProviderConfig::new("test", ISSUER, CLIENT_ID, REDIRECT_URI)
        .with_client_secret(CLIENT_SECRET)
}

/// An `OidcProvider` with the test issuer registered as `test`.
pub fn provider(issuer: &Arc<MockIssuer>) -> OidcProvider {
    let oidc = OidcProvider::new(issuer.clone(), Arc::new(InMemoryStateStore::new()));
    oidc.add_provider(config()).unwrap();
    oidc
}

/// Starts a login and lets the user sign in at the issuer.
pub async fn begin(oidc: &OidcProvider, issuer: &MockIssuer) -> (LoginRedirect, LoginCallback) {
    let redirect = oidc.start_login("test", LoginRequest::new()).await.unwrap();
    let code = issuer.authorize(&redirect.url);
    let callback = LoginCallback::new(redirect.state.clone(), code)
        .with_binding(redirect.binding.clone().unwrap());
    (redirect, callback)
}

/// A whole login, from the redirect to the callback.
pub async fn login(oidc: &OidcProvider, issuer: &MockIssuer) -> OidcResult<OidcLogin> {
    let (_, callback) = begin(oidc, issuer).await;
    oidc.complete_login("test", callback).await
}
