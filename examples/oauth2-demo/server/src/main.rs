use anyhow::{Context, Result};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::{
    Json, Router,
    extract::{Query, State},
    response::{Html, IntoResponse, Redirect},
    routing::{get, post},
};
use ras_identity_oauth2::{
    InMemoryStateStore, OAuth2AuthPayload, OAuth2Config, OAuth2Provider, OAuth2ProviderConfig,
    OAuth2Response,
};
use ras_identity_session::{JwtAlgorithm, JwtAuthProvider, SessionConfig, SessionService};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tracing::{error, info, warn};

/// Cookie carrying the login-CSRF binding for an in-flight OAuth2 flow.
///
/// Not marked `Secure` because the example runs over plain HTTP on localhost; a
/// production deployment MUST serve over HTTPS and add `Secure`.
const BINDING_COOKIE: &str = "oauth2_binding";

/// Origin the browser front-end is served from (for CORS).
const DEMO_ORIGIN: &str = "http://localhost:3000";

fn set_binding_cookie(value: &str) -> String {
    format!("{BINDING_COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600")
}

fn clear_binding_cookie() -> String {
    format!("{BINDING_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

fn read_binding_cookie(headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get(COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|pair| {
        let (name, value) = pair.trim().split_once('=')?;
        (name == BINDING_COOKIE).then(|| value.to_string())
    })
}

mod permissions;
mod service;

use permissions::GoogleOAuth2Permissions;

/// Configuration for the Google OAuth2 example
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub google_client_id: String,
    pub google_client_secret: String,
    pub redirect_uri: String,
    pub jwt_secret: String,
    pub server_host: String,
    pub server_port: u16,
}

impl AppConfig {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            google_client_id: std::env::var("GOOGLE_CLIENT_ID")
                .context("GOOGLE_CLIENT_ID environment variable is required")?,
            google_client_secret: std::env::var("GOOGLE_CLIENT_SECRET")
                .context("GOOGLE_CLIENT_SECRET environment variable is required")?,
            redirect_uri: std::env::var("REDIRECT_URI")
                .unwrap_or_else(|_| "http://localhost:3000/auth/callback".to_string()),
            jwt_secret: std::env::var("JWT_SECRET")
                .context("JWT_SECRET environment variable is required")?,
            server_host: std::env::var("SERVER_HOST").unwrap_or_else(|_| "0.0.0.0".to_string()),
            server_port: std::env::var("SERVER_PORT")
                .unwrap_or_else(|_| "3000".to_string())
                .parse()
                .context("SERVER_PORT must be a valid port number")?,
        })
    }
}

/// Application state shared across handlers
#[derive(Clone)]
pub struct AppState {
    pub session_service: Arc<SessionService>,
    pub oauth2_provider: Arc<OAuth2Provider>,
}

/// OAuth2 callback query parameters
#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// OAuth2 flow initiation request.
///
/// Deliberately carries no client-controlled parameter map: forwarding an
/// arbitrary map into the authorize URL let a caller inject reserved OAuth
/// parameters. Any extra IdP parameters are hardcoded server-side in
/// `create_oauth2_provider`.
#[derive(Debug, Serialize, Deserialize)]
pub struct StartOAuth2Request {
    provider_id: String,
}

/// OAuth2 flow initiation response
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct StartOAuth2Response {
    authorization_url: String,
    state: String,
}

/// Session token response
#[derive(Debug, Serialize, Deserialize)]
pub struct SessionTokenResponse {
    token: String,
    user_info: UserInfo,
}

/// User information response
#[derive(Debug, Serialize, Deserialize)]
pub struct UserInfo {
    pub subject: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub picture: Option<String>,
    pub permissions: Vec<String>,
}

impl Default for SessionTokenResponse {
    fn default() -> Self {
        Self {
            token: String::new(),
            user_info: UserInfo {
                subject: String::new(),
                email: None,
                display_name: None,
                picture: None,
                permissions: Vec::new(),
            },
        }
    }
}

/// Initialize the OAuth2 provider with Google configuration
fn create_oauth2_provider(config: &AppConfig) -> Result<OAuth2Provider> {
    let oauth2_config = OAuth2Config::new()
        .with_state_ttl(600) // 10 minutes
        .with_http_timeout(30); // 30 seconds

    let google_config = OAuth2ProviderConfig {
        provider_id: "google".to_string(),
        client_id: config.google_client_id.clone(),
        client_secret: config.google_client_secret.clone(),
        authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
        token_endpoint: "https://oauth2.googleapis.com/token".to_string(),
        userinfo_endpoint: Some("https://www.googleapis.com/oauth2/v3/userinfo".to_string()),
        issuer: Some("https://accounts.google.com".to_string()),
        redirect_uri: config.redirect_uri.clone(),
        scopes: vec![
            "openid".to_string(),
            "email".to_string(),
            "profile".to_string(),
        ],
        auth_params: {
            let mut params = HashMap::new();
            params.insert("access_type".to_string(), "offline".to_string());
            params.insert("prompt".to_string(), "consent".to_string());
            params
        },
        use_pkce: true,
        user_info_mapping: None,
        metadata_claims: Vec::new(),
        allow_insecure_endpoints: false,
    };

    let state_store = Arc::new(InMemoryStateStore::new());
    let mut provider = OAuth2Provider::new(oauth2_config, state_store);
    provider
        .add_provider(google_config)
        .map_err(anyhow::Error::from)?;

    Ok(provider)
}

/// Initialize the session service
fn create_session_service(config: &AppConfig) -> Result<SessionService> {
    let session_config = SessionConfig {
        jwt_secret: config.jwt_secret.clone(),
        jwt_ttl: std::time::Duration::from_secs(24 * 60 * 60),
        // Enabled so logout/revocation actually invalidates a session.
        enforce_active_sessions: true,
        algorithm: JwtAlgorithm::HS256,
        iss: Some("oauth2-demo".to_string()),
        aud: Some("oauth2-demo".to_string()),
        require_iss_aud: true,
        max_sessions_per_user: ras_identity_session::DEFAULT_MAX_SESSIONS_PER_USER,
    };

    let permissions_provider = Arc::new(GoogleOAuth2Permissions::new());
    let session_service = SessionService::new(session_config)
        .map_err(anyhow::Error::from)?
        .with_permissions(permissions_provider);

    Ok(session_service)
}

/// Handler for the root page - serves a simple HTML page with OAuth2 login
async fn index_handler() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

/// Handler to start the OAuth2 flow.
///
/// `start_flow` generates a login-CSRF binding; we store it in an HttpOnly
/// cookie that the browser returns on the same-site callback.
async fn start_oauth2_handler(
    State(state): State<AppState>,
    Json(request): Json<StartOAuth2Request>,
) -> Result<impl IntoResponse, (StatusCode, &'static str)> {
    let failed = |detail: String| {
        error!("Could not start the OAuth2 flow: {detail}");
        (StatusCode::BAD_GATEWAY, "Could not start the sign-in")
    };
    info!("Starting OAuth2 flow for provider: {}", request.provider_id);

    match state
        .oauth2_provider
        .start_flow(&request.provider_id, None)
        .await
    {
        Ok(OAuth2Response::AuthorizationUrl {
            url,
            state,
            binding,
        }) => {
            let mut headers = HeaderMap::new();
            if let Some(binding) = binding {
                headers.insert(
                    SET_COOKIE,
                    HeaderValue::from_str(&set_binding_cookie(&binding))
                        .map_err(|e| failed(format!("invalid cookie: {e}")))?,
                );
            }
            Ok((
                headers,
                Json(StartOAuth2Response {
                    authorization_url: url,
                    state,
                }),
            ))
        }
        Ok(OAuth2Response::Error { message }) => Err(failed(message)),
        Err(e) => Err(failed(e.to_string())),
    }
}

/// Handler for OAuth2 callback.
///
/// However it ends, the binding cookie is cleared and the browser goes on to a page. The reason of a
/// failure is for the log.
async fn oauth2_callback_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> impl IntoResponse {
    let target = match complete_sign_in(&state, &headers, query).await {
        // Deliver the JWT in the URL *fragment*, not the query string: fragments are never sent to
        // a server, so the token stays out of access logs and the `Referer` header. success.html
        // moves it into sessionStorage and clears the fragment immediately. A production app
        // should prefer a Set-Cookie session with CSRF protection over any URL-based delivery.
        Ok(token) => format!("/success#token={token}"),
        Err(error) => {
            error!("OAuth2 sign-in failed: {error:#}");
            "/error".to_string()
        }
    };
    (
        [(SET_COOKIE, clear_binding_cookie())],
        Redirect::to(&target),
    )
}

async fn complete_sign_in(
    state: &AppState,
    headers: &HeaderMap,
    query: CallbackQuery,
) -> Result<String> {
    let payload = OAuth2AuthPayload::Callback {
        provider_id: "google".to_string(),
        // The provider checks that there is either a code or an error.
        code: query.code,
        state: query.state.context("the callback has no state")?,
        error: query.error,
        error_description: query.error_description,
        // The login-CSRF binding, read back from the cookie.
        binding: read_binding_cookie(headers),
    };
    let payload = serde_json::to_value(payload)?;
    Ok(state
        .session_service
        .begin_session("oauth2", payload)
        .await?)
}

/// Handler for success page.
async fn success_handler() -> Html<&'static str> {
    Html(include_str!("../static/success.html"))
}

/// Handler for error page
async fn error_handler() -> Html<&'static str> {
    Html(
        r#"
<!DOCTYPE html>
<html>
<head>
    <title>OAuth2 Error</title>
    <style>
        body { font-family: Arial, sans-serif; margin: 40px; }
        .error { color: red; }
        .button { background: #4285f4; color: white; padding: 10px 20px; text-decoration: none; border-radius: 4px; }
    </style>
</head>
<body>
    <h1 class="error">OAuth2 Authentication Failed</h1>
    <p>There was an error during the OAuth2 authentication process.</p>
    <a href="/" class="button">Try Again</a>
</body>
</html>
    "#,
    )
}

/// Handler for API documentation
async fn api_docs_handler() -> Html<&'static str> {
    Html(include_str!("../static/api-docs.html"))
}

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt::init();

    // Load the example-local .env when run from the workspace root with
    // `cargo run --locked -p oauth2-demo-server`; fall back to the current directory.
    let manifest_env = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".env");
    if dotenvy::from_path(&manifest_env).is_err() {
        let _ = dotenvy::dotenv();
    }

    // Load configuration
    let config = AppConfig::from_env()?;
    info!("Starting Google OAuth2 example server");

    // Create OAuth2 provider
    let oauth2_provider = Arc::new(create_oauth2_provider(&config)?);
    info!("OAuth2 provider initialized with Google configuration");

    // Create session service
    let session_service = Arc::new(create_session_service(&config)?);
    info!("Session service initialized");

    // Register OAuth2 provider with session service
    session_service
        .register_provider(Box::new((*oauth2_provider).clone()))
        .await;

    // Create application state
    let app_state = AppState {
        session_service: session_service.clone(),
        oauth2_provider,
    };

    // Create auth provider for JSON-RPC
    let auth_provider = JwtAuthProvider::new(session_service.clone());

    // Build the application router
    let app = Router::new()
        .route("/", get(index_handler))
        .route("/auth/start", post(start_oauth2_handler))
        .route("/auth/callback", get(oauth2_callback_handler))
        .route("/success", get(success_handler))
        .route("/error", get(error_handler))
        .route("/api-docs", get(api_docs_handler))
        .nest_service(
            "/static",
            ServeDir::new(concat!(env!("CARGO_MANIFEST_DIR"), "/static")),
        )
        .layer(
            // Restrict CORS to the demo's own origin rather than `Any`.
            CorsLayer::new()
                .allow_origin(HeaderValue::from_static(DEMO_ORIGIN))
                .allow_methods([Method::GET, Method::POST])
                .allow_headers([axum::http::header::CONTENT_TYPE]),
        )
        .with_state(app_state);

    // Build the JSON-RPC API router and mount it under the same Axum app.
    let api_router = service::create_api_router(auth_provider, session_service);

    let combined_app = Router::new().merge(app).nest("/api", api_router);

    // Start the server
    let bind_addr = format!("{}:{}", config.server_host, config.server_port);
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("Failed to bind to {}", bind_addr))?;

    info!("Server running on http://{}", bind_addr);
    info!("OAuth2 redirect URI: {}", config.redirect_uri);
    warn!(
        "This is an example application. Do not use in production without proper security review."
    );

    axum::serve(listener, combined_app)
        .await
        .context("Server error")?;

    Ok(())
}

#[cfg(test)]
mod static_page_tests {
    const INDEX_HTML: &str = include_str!("../static/index.html");
    const API_DOCS_HTML: &str = include_str!("../static/api-docs.html");
    const SUCCESS_HTML: &str = include_str!("../static/success.html");

    #[test]
    fn oauth_static_pages_do_not_persist_jwt_in_local_storage() {
        for (name, html) in [
            ("index", INDEX_HTML),
            ("api-docs", API_DOCS_HTML),
            ("success", SUCCESS_HTML),
        ] {
            assert!(
                !html.contains("localStorage.getItem('jwt_token')")
                    && !html.contains("localStorage.setItem('jwt_token'")
                    && !html.contains("localStorage.removeItem('jwt_token'"),
                "{name} must not persist JWTs in localStorage"
            );
        }
    }

    #[test]
    fn success_page_api_docs_action_preserves_session_token() {
        assert!(SUCCESS_HTML.contains("sessionStorage.setItem('jwt_token', jwtToken)"));
        assert!(SUCCESS_HTML.contains("onclick=\"storeAndRedirect()\">Interactive API Docs"));
    }

    #[test]
    fn success_page_reads_token_from_fragment_and_clears_url() {
        // Token is read from the URL fragment (never sent to the server) and the
        // URL is scrubbed immediately.
        assert!(SUCCESS_HTML.contains("window.location.hash"));
        assert!(SUCCESS_HTML.contains("history.replaceState"));
        // It must NOT read the token from the query string anymore.
        assert!(
            !SUCCESS_HTML.contains("URLSearchParams(window.location.search)"),
            "success page must not read the token from the query string"
        );
    }
}

#[cfg(test)]
mod handler_tests {
    use super::*;

    /// The page gets no detail, and the cookie of the failed attempt does not stay.
    #[tokio::test]
    async fn a_failed_callback_leads_to_the_error_page() {
        let config =
            SessionConfig::new("3f9c1e7a5b8d2046e1c7a9f3b5d80264c8e0a2f4", "demo", "demo").unwrap();
        let state = AppState {
            session_service: Arc::new(SessionService::new(config).unwrap()),
            oauth2_provider: Arc::new(OAuth2Provider::new(
                OAuth2Config::new(),
                Arc::new(InMemoryStateStore::new()),
            )),
        };
        for query in ["state=y&code=x", "code=x", "error=access_denied&state=y"] {
            let uri = format!("/auth/callback?{query}").parse().unwrap();
            let query = Query::try_from_uri(&uri).unwrap();
            let response = oauth2_callback_handler(State(state.clone()), HeaderMap::new(), query);
            let response = response.await.into_response();
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "{uri}");
            assert_eq!(response.headers()["location"], "/error");
            let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
            assert!(cookie.contains("Max-Age=0"));
        }
    }

    #[test]
    fn binding_cookie_round_trips_through_headers() {
        let set = set_binding_cookie("abc-123");
        assert!(set.contains("oauth2_binding=abc-123"));
        assert!(set.contains("HttpOnly"));
        assert!(set.contains("SameSite=Lax"));

        let mut headers = HeaderMap::new();
        headers.insert(
            COOKIE,
            HeaderValue::from_static("theme=dark; oauth2_binding=abc-123"),
        );
        assert_eq!(read_binding_cookie(&headers).as_deref(), Some("abc-123"));

        // Cleared cookie has Max-Age=0.
        assert!(clear_binding_cookie().contains("Max-Age=0"));
    }
}
