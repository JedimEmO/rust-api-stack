//! The same flow over real HTTP: the test issuer behind an axum server on the
//! loopback interface, and `ReqwestHttpClient` as the injected client.

mod common;

use common::*;
use ras_identity_oidc::{
    HttpClient, InMemoryStateStore, LoginCallback, LoginRequest, OidcProvider, OidcProviderConfig,
    ReqwestHttpClient,
};
use std::sync::Arc;

async fn serve(listener: tokio::net::TcpListener, issuer: Arc<MockIssuer>) {
    let base = issuer.issuer.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let issuer = issuer.clone();
        let base = base.clone();
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, 1024 * 1024)
                .await
                .unwrap()
                .to_vec();
            let mut forwarded = http::Request::builder()
                .method(parts.method)
                .uri(format!("{base}{}", parts.uri.path()))
                .body(body)
                .unwrap();
            *forwarded.headers_mut() = parts.headers;
            let response = issuer.execute(forwarded).await.unwrap();
            let (parts, body) = response.into_parts();
            axum::response::Response::from_parts(parts, axum::body::Body::from(body))
        }
    });
    axum::serve(listener, app).await.unwrap();
}

#[tokio::test]
async fn a_login_over_http_succeeds_and_redirects_are_not_followed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let issuer = MockIssuer::at(&base);
    tokio::spawn(serve(listener, issuer.clone()));

    let http: Arc<dyn HttpClient> = Arc::new(ReqwestHttpClient::new().unwrap());
    let oidc = OidcProvider::new(http.clone(), Arc::new(InMemoryStateStore::new()));
    let config = || {
        OidcProviderConfig::new("test", &base, CLIENT_ID, REDIRECT_URI)
            .with_client_secret(CLIENT_SECRET)
    };

    // A plain-HTTP issuer needs the explicit opt-in.
    assert!(oidc.add_provider(config()).is_err());
    oidc.add_provider(config().allow_insecure_endpoints())
        .unwrap();

    let redirect = oidc.start_login("test", LoginRequest::new()).await.unwrap();
    let code = issuer.authorize(&redirect.url);
    let callback = LoginCallback::new(redirect.state, code).with_binding(redirect.binding.unwrap());
    let login = oidc.complete_login("test", callback).await.unwrap();
    assert_eq!(login.issuer, base);
    assert_eq!(login.subject, SUBJECT);

    // The client hands a redirect back instead of following it.
    let redirecting = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirecting_base = format!("http://{}", redirecting.local_addr().unwrap());
    let target = format!("{base}/jwks");
    tokio::spawn(async move {
        let app = axum::Router::new()
            .fallback(move || async move { axum::response::Redirect::temporary(&target) });
        axum::serve(redirecting, app).await.unwrap();
    });
    let request = http::Request::get(format!("{redirecting_base}/jwks"))
        .body(Vec::new())
        .unwrap();
    let response = http.execute(request).await.unwrap();
    assert_eq!(response.status(), 307);
    let before = issuer.jwks_fetches();
    let jwks = ras_identity_session::RemoteJwks::new(format!("{redirecting_base}/jwks"), http);
    assert!(jwks.refresh().await.is_err());
    assert_eq!(
        issuer.jwks_fetches(),
        before,
        "the redirect target was never requested"
    );
}
