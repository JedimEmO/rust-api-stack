//! Shared request-authorization pipeline for generated services.
//!
//! REST and file services share credential, CSRF, authentication, and permission
//! checks here. Generated code maps [`AuthorizeError`] to protocol responses.
//! JSON-RPC and WebSocket services also use the permission-group helpers.

use crate::{
    AuthError, AuthProvider, AuthTransportConfig, AuthenticatedUser, Caller,
    extract_auth_credential, validate_csrf_for_credential,
};
use http::{Extensions, HeaderMap, StatusCode};

/// Why [`authorize_request`] rejected a request.
#[derive(Debug)]
pub enum AuthorizeError {
    /// No usable credential was found in the request
    MissingCredential,
    /// CSRF validation failed for a cookie credential
    CsrfValidationFailed,
    /// The credential did not authenticate
    AuthenticationFailed(AuthError),
    /// The service was built without an auth provider
    NoAuthProvider,
    /// Authenticated, but no required permission group was satisfied
    InsufficientPermissions(AuthError),
}

impl AuthorizeError {
    /// The HTTP status that answers this rejection.
    ///
    /// `503` when the provider failed with [`AuthError::Internal`]: nothing is known about the
    /// credential then, and a `401` would make a client discard a good session.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::AuthenticationFailed(AuthError::Internal(_)) => StatusCode::SERVICE_UNAVAILABLE,
            Self::MissingCredential | Self::AuthenticationFailed(_) => StatusCode::UNAUTHORIZED,
            Self::CsrfValidationFailed | Self::InsufficientPermissions(_) => StatusCode::FORBIDDEN,
            Self::NoAuthProvider => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Logs the rejection, with the detail that the client does not get.
    ///
    /// A rejected caller is a warning, and a failure of the server is an error. The generated
    /// servers call this for every rejection, because a rejected request reaches no usage or
    /// duration tracker.
    pub fn log(&self) {
        let status = self.status();
        if status.is_server_error() {
            tracing::error!(status = status.as_u16(), error = ?self, "request could not be authorized");
        } else {
            tracing::warn!(status = status.as_u16(), error = ?self, "request rejected during authorization");
        }
    }
}

/// OR-of-AND permission check shared by all generated services.
///
/// `groups` is a disjunction of conjunctions: access is granted when the user
/// holds every permission of at least one group (verified through the
/// provider's `check_permissions`, which custom providers may override).
///
/// An empty group means "any authenticated user", but *only* as the entire
/// requirement — `WITH_PERMISSIONS([])`, i.e. no groups or only empty groups.
/// An empty group mixed with non-empty siblings (`["admin"] | []`) is ignored
/// here rather than treated as a blanket grant; the service macros reject that
/// shape at compile time; direct callers receive the same protection.
pub fn check_permission_groups<P>(
    provider: &P,
    user: &AuthenticatedUser,
    groups: &[Vec<String>],
) -> Result<(), AuthError>
where
    P: AuthProvider + ?Sized,
{
    if groups.iter().all(|group| group.is_empty()) {
        return Ok(());
    }

    for group in groups {
        if !group.is_empty() && provider.check_permissions(user, group).is_ok() {
            return Ok(());
        }
    }

    Err(AuthError::InsufficientPermissions {
        required: groups
            .iter()
            .find(|group| !group.is_empty())
            .cloned()
            .unwrap_or_default(),
        has: user.permissions.iter().cloned().collect(),
    })
}

/// Set-membership variant of [`check_permission_groups`] for contexts without
/// an auth provider (e.g. the bidirectional WebSocket handler, which
/// authorizes against the cached connection user).
pub fn user_satisfies_permission_groups(user: &AuthenticatedUser, groups: &[Vec<String>]) -> bool {
    if groups.iter().all(|group| group.is_empty()) {
        return true;
    }

    groups
        .iter()
        .any(|group| !group.is_empty() && group.iter().all(|perm| user.permissions.contains(perm)))
}

/// The credential → CSRF → authenticate → permission pipeline shared by the
/// generated REST and file-service servers.
///
/// `method` is the HTTP method, used to scope CSRF validation to unsafe
/// requests. This helper does not read the body; callers should authorize before
/// buffering or parsing it.
pub async fn authorize_request<P>(
    method: &str,
    headers: &HeaderMap,
    auth_transport: &AuthTransportConfig,
    auth_provider: Option<&P>,
    required_permission_groups: &[Vec<String>],
) -> Result<AuthenticatedUser, AuthorizeError>
where
    P: AuthProvider + ?Sized,
{
    authorize_request_with_extensions(
        method,
        headers,
        &Extensions::new(),
        auth_transport,
        auth_provider,
        required_permission_groups,
    )
    .await
}

/// [`authorize_request`] for a caller that holds the request's extensions.
///
/// The steps and results are the same. The provider is called through
/// [`AuthProvider::authenticate_request`] with `extensions`, so it can read what a
/// tower or axum layer attached to the request. The generated servers use this variant.
pub async fn authorize_request_with_extensions<P>(
    method: &str,
    headers: &HeaderMap,
    extensions: &Extensions,
    auth_transport: &AuthTransportConfig,
    auth_provider: Option<&P>,
    required_permission_groups: &[Vec<String>],
) -> Result<AuthenticatedUser, AuthorizeError>
where
    P: AuthProvider + ?Sized,
{
    let credential = extract_auth_credential(headers, auth_transport)
        .map_err(|_| AuthorizeError::MissingCredential)?;

    validate_csrf_for_credential(method, headers, &credential, auth_transport)
        .map_err(|_| AuthorizeError::CsrfValidationFailed)?;

    let provider = auth_provider.ok_or(AuthorizeError::NoAuthProvider)?;

    let user = provider
        .authenticate_request(credential.token().to_string(), extensions)
        .await
        .map_err(AuthorizeError::AuthenticationFailed)?;

    check_permission_groups(provider, &user, required_permission_groups)
        .map_err(AuthorizeError::InsufficientPermissions)?;

    Ok(user)
}

/// Best-effort authentication for `OPTIONAL_AUTH` routes — the non-rejecting
/// counterpart to [`authorize_request`].
///
/// An `OPTIONAL_AUTH` route is public, so this **never** rejects: it resolves to
/// [`Caller::Anonymous`] for a missing credential, an unauthenticatable
/// credential (invalid/expired token), a cookie credential that fails CSRF on an
/// unsafe method, or a missing auth provider; and to [`Caller::Authenticated`]
/// only when a presented credential authenticates. It performs **no** permission
/// check (an `OPTIONAL_AUTH` route has no required groups).
///
/// CSRF mirrors [`authorize_request`]: bearer credentials are exempt, GET/HEAD
/// are exempt, and a cookie credential on an unsafe method must pass CSRF — but
/// here a CSRF failure downgrades to anonymous rather than producing a 403, so a
/// forged/stale ambient credential simply executes as the public path.
pub async fn resolve_caller<P>(
    method: &str,
    headers: &HeaderMap,
    auth_transport: &AuthTransportConfig,
    auth_provider: Option<&P>,
) -> Caller
where
    P: AuthProvider + ?Sized,
{
    resolve_caller_with_extensions(
        method,
        headers,
        &Extensions::new(),
        auth_transport,
        auth_provider,
    )
    .await
}

/// [`resolve_caller`] for a caller that holds the request's extensions.
///
/// The steps and results are the same. The provider is called through
/// [`AuthProvider::authenticate_request`] with `extensions`. The generated servers use
/// this variant.
pub async fn resolve_caller_with_extensions<P>(
    method: &str,
    headers: &HeaderMap,
    extensions: &Extensions,
    auth_transport: &AuthTransportConfig,
    auth_provider: Option<&P>,
) -> Caller
where
    P: AuthProvider + ?Sized,
{
    let Ok(credential) = extract_auth_credential(headers, auth_transport) else {
        return Caller::Anonymous;
    };

    if validate_csrf_for_credential(method, headers, &credential, auth_transport).is_err() {
        return Caller::Anonymous;
    }

    let Some(provider) = auth_provider else {
        return Caller::Anonymous;
    };

    match provider
        .authenticate_request(credential.token().to_string(), extensions)
        .await
    {
        Ok(user) => Caller::Authenticated(user),
        Err(error) => {
            // The route is public, so an outage does not reject the request. It does hide who
            // the caller is, which nothing else reports.
            if let AuthError::Internal(_) = error {
                AuthorizeError::AuthenticationFailed(error).log();
            }
            Caller::Anonymous
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AuthFuture;

    struct StaticProvider;

    impl AuthProvider for StaticProvider {
        fn authenticate(&self, token: String) -> AuthFuture<'_> {
            Box::pin(async move {
                if token == "good" {
                    Ok(user(&["read", "write"]))
                } else {
                    Err(AuthError::InvalidToken)
                }
            })
        }
    }

    fn user(perms: &[&str]) -> AuthenticatedUser {
        AuthenticatedUser::new("u").with_permissions(perms.iter().map(|p| p.to_string()))
    }

    fn groups(groups: &[&[&str]]) -> Vec<Vec<String>> {
        groups
            .iter()
            .map(|g| g.iter().map(|p| p.to_string()).collect())
            .collect()
    }

    #[test]
    fn empty_group_list_is_authenticated_only() {
        assert!(check_permission_groups(&StaticProvider, &user(&[]), &[]).is_ok());
        assert!(user_satisfies_permission_groups(&user(&[]), &[]));
    }

    #[test]
    fn empty_inner_group_mixed_with_non_empty_does_not_grant_any_authenticated_user() {
        // `["admin"] | []` must NOT collapse to authenticated-only. A user with
        // no permissions is denied; only a user actually holding `admin` passes.
        let g = groups(&[&["admin"], &[]]);
        assert!(check_permission_groups(&StaticProvider, &user(&[]), &g).is_err());
        assert!(!user_satisfies_permission_groups(&user(&[]), &g));

        assert!(check_permission_groups(&StaticProvider, &user(&["admin"]), &g).is_ok());
        assert!(user_satisfies_permission_groups(&user(&["admin"]), &g));
    }

    #[test]
    fn only_empty_groups_are_authenticated_only() {
        // `[[]]` — a single empty group — remains authenticated-only, same as `[]`.
        let g = groups(&[&[]]);
        assert!(check_permission_groups(&StaticProvider, &user(&[]), &g).is_ok());
        assert!(user_satisfies_permission_groups(&user(&[]), &g));
    }

    #[test]
    fn and_within_group_or_between_groups() {
        let g = groups(&[&["read", "write"], &["admin"]]);

        // Satisfies the first group (all permissions present).
        assert!(check_permission_groups(&StaticProvider, &user(&["read", "write"]), &g).is_ok());
        assert!(user_satisfies_permission_groups(
            &user(&["read", "write"]),
            &g
        ));

        // Satisfies the second group.
        assert!(check_permission_groups(&StaticProvider, &user(&["admin"]), &g).is_ok());
        assert!(user_satisfies_permission_groups(&user(&["admin"]), &g));

        // Partial match on the first group, none on the second: denied.
        let denied = check_permission_groups(&StaticProvider, &user(&["read"]), &g).unwrap_err();
        assert!(matches!(
            denied,
            AuthError::InsufficientPermissions { required, .. } if required == vec!["read", "write"]
        ));
        assert!(!user_satisfies_permission_groups(&user(&["read"]), &g));
    }

    #[tokio::test]
    async fn authorize_request_full_pipeline() {
        let transport = AuthTransportConfig::default();
        let mut headers = HeaderMap::new();

        // No credential
        let err = authorize_request(
            "POST",
            &headers,
            &transport,
            Some(&StaticProvider),
            &groups(&[&["read"]]),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AuthorizeError::MissingCredential));

        headers.insert("authorization", "Bearer bad".parse().unwrap());
        let err = authorize_request(
            "POST",
            &headers,
            &transport,
            Some(&StaticProvider),
            &groups(&[&["read"]]),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AuthorizeError::AuthenticationFailed(_)));

        headers.insert("authorization", "Bearer good".parse().unwrap());

        // Missing provider
        let err = authorize_request(
            "POST",
            &headers,
            &transport,
            None::<&StaticProvider>,
            &groups(&[&["read"]]),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AuthorizeError::NoAuthProvider));

        // Insufficient permissions
        let err = authorize_request(
            "POST",
            &headers,
            &transport,
            Some(&StaticProvider),
            &groups(&[&["admin"]]),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AuthorizeError::InsufficientPermissions(_)));

        // Success
        let user = authorize_request(
            "POST",
            &headers,
            &transport,
            Some(&StaticProvider),
            &groups(&[&["read", "write"]]),
        )
        .await
        .unwrap();
        assert_eq!(user.user_id, "u");
    }

    #[tokio::test]
    async fn resolve_caller_is_lenient() {
        let transport = AuthTransportConfig::default();

        // No credential -> anonymous.
        let caller =
            resolve_caller("GET", &HeaderMap::new(), &transport, Some(&StaticProvider)).await;
        assert!(matches!(caller, Caller::Anonymous));

        // Present but unauthenticatable credential -> anonymous (lenient).
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer bad".parse().unwrap());
        let caller = resolve_caller("GET", &headers, &transport, Some(&StaticProvider)).await;
        assert!(matches!(caller, Caller::Anonymous));

        // No auth provider configured -> anonymous, never panics.
        let caller = resolve_caller("GET", &headers, &transport, None::<&StaticProvider>).await;
        assert!(matches!(caller, Caller::Anonymous));

        // Valid credential -> authenticated.
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer good".parse().unwrap());
        let caller = resolve_caller("POST", &headers, &transport, Some(&StaticProvider)).await;
        let Caller::Authenticated(user) = caller else {
            panic!("expected authenticated caller");
        };
        assert_eq!(user.user_id, "u");
    }

    /// Accepts a token only for the peer a layer attached to the request.
    struct PeerBoundProvider;

    #[derive(Clone)]
    struct Peer(&'static str);

    impl AuthProvider for PeerBoundProvider {
        fn authenticate(&self, _token: String) -> AuthFuture<'_> {
            Box::pin(async { Err(AuthError::InvalidToken) })
        }

        fn authenticate_request<'a>(
            &'a self,
            token: String,
            extensions: &'a Extensions,
        ) -> AuthFuture<'a> {
            Box::pin(async move {
                match extensions.get::<Peer>() {
                    Some(Peer(peer)) if token == "good" => Ok(AuthenticatedUser::new(*peer)),
                    _ => Err(AuthError::InvalidToken),
                }
            })
        }
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        headers
    }

    #[tokio::test]
    async fn authenticate_request_defaults_to_authenticate() {
        let mut extensions = Extensions::new();
        extensions.insert(Peer("gateway"));

        let user = StaticProvider
            .authenticate_request("good".to_string(), &extensions)
            .await
            .unwrap();
        assert_eq!(user.user_id, "u");
        assert!(matches!(
            StaticProvider
                .authenticate_request("bad".to_string(), &extensions)
                .await,
            Err(AuthError::InvalidToken)
        ));

        // The extension-aware entry points give the same result for such a provider.
        let transport = AuthTransportConfig::default();
        let user = authorize_request_with_extensions(
            "POST",
            &bearer("good"),
            &extensions,
            &transport,
            Some(&StaticProvider),
            &groups(&[&["read"]]),
        )
        .await
        .unwrap();
        assert_eq!(user.user_id, "u");
    }

    #[tokio::test]
    async fn extension_aware_entry_points_pass_extensions_to_the_provider() {
        let transport = AuthTransportConfig::default();
        let headers = bearer("good");
        let mut extensions = Extensions::new();
        extensions.insert(Peer("gateway"));

        let user = authorize_request_with_extensions(
            "POST",
            &headers,
            &extensions,
            &transport,
            Some(&PeerBoundProvider),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(user.user_id, "gateway");

        let caller = resolve_caller_with_extensions(
            "POST",
            &headers,
            &extensions,
            &transport,
            Some(&PeerBoundProvider),
        )
        .await;
        assert_eq!(caller.authenticated().unwrap().user_id, "gateway");
    }

    #[tokio::test]
    async fn plain_entry_points_pass_empty_extensions() {
        let transport = AuthTransportConfig::default();
        let headers = bearer("good");

        let err = authorize_request("POST", &headers, &transport, Some(&PeerBoundProvider), &[])
            .await
            .unwrap_err();
        assert!(matches!(err, AuthorizeError::AuthenticationFailed(_)));

        let caller = resolve_caller("POST", &headers, &transport, Some(&PeerBoundProvider)).await;
        assert!(!caller.is_authenticated());
    }
}
