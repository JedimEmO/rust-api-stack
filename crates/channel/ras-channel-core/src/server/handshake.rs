//! From an HTTP request to an admitted WebSocket.

// A refusal happens once in a connection, and boxing it would show in every signature.
#![allow(clippy::result_large_err)]

use super::{
    ChannelConfig, Shutdown,
    slots::{NoSlot, Slots},
};
use crate::{CloseReason, RefusalReason, SUBPROTOCOL, TOKEN_SUBPROTOCOL_PREFIX};
use axum::{
    Json,
    extract::{FromRequestParts, Path, Request, WebSocketUpgrade, ws::WebSocket},
    http::{
        Extensions, HeaderMap, HeaderValue, StatusCode,
        header::{AUTHORIZATION, COOKIE, HOST, ORIGIN, SEC_WEBSOCKET_PROTOCOL},
        request::Parts,
    },
    response::{IntoResponse, Response},
};
use ras_auth_core::{
    AccessError, AuthProvider, AuthTransportConfig, AuthorizeError, Caller,
    authorize_request_with_extensions, check_permission_groups, sanitize_log_detail,
};
use serde::de::DeserializeOwned;
use std::{future::Future, sync::Arc};
use tokio::time::Instant;

/// Bytes to read from a connection at once.
const READ_BUFFER: usize = 4 * 1024;

/// Who may open a channel, or send a message in it.
#[derive(Debug, Clone)]
pub enum Requirement {
    /// `UNAUTHORIZED`: the server reads no credential.
    Unauthorized,
    /// `OPTIONAL_AUTH`: the caller may be anonymous.
    Optional,
    /// `WITH_PERMISSIONS`: the caller holds every permission of one of these groups.
    Permissions(Vec<Vec<String>>),
}

/// What all channels of one service share.
pub struct ChannelServer {
    provider: Option<Arc<dyn AuthProvider>>,
    transport: AuthTransportConfig,
    allowed_origins: Vec<String>,
    config: Arc<ChannelConfig>,
    shutdown: Shutdown,
    slots: Slots,
}

impl ChannelServer {
    /// # Panics
    ///
    /// When the auth transport, an allowed origin or the config is invalid.
    pub fn new(
        provider: Option<Arc<dyn AuthProvider>>,
        transport: AuthTransportConfig,
        allowed_origins: Vec<String>,
        config: ChannelConfig,
        shutdown: Shutdown,
    ) -> Self {
        transport
            .validate()
            .expect("invalid auth transport configuration");
        config.validate().expect("invalid channel configuration");
        for origin in &allowed_origins {
            assert!(
                is_origin(origin),
                "{origin:?} is no origin; write the scheme and the host only, in lowercase, such \
                 as https://app.example.com"
            );
        }
        Self {
            provider,
            transport,
            allowed_origins,
            config: Arc::new(config),
            shutdown,
            slots: Slots::default(),
        }
    }

    /// Identifies the caller of a request, before anything else of the request is looked at.
    ///
    /// # Errors
    ///
    /// The response for a caller who may not open the channel.
    pub async fn begin(
        &self,
        request: Request,
        requirement: Requirement,
    ) -> Result<Handshake, Response> {
        let (parts, _) = request.into_parts();
        let session = Session {
            provider: self.provider.clone(),
            transport: self.transport.clone(),
            credentials: self.credentials(&parts),
            // The provider sees these again at every recheck.
            extensions: parts.extensions.clone(),
            requirement,
            identified_at: Instant::now(),
        };
        let caller = session.identify().await.map_err(|error| {
            error.log();
            let message = match error.status() {
                StatusCode::UNAUTHORIZED => "Authentication required",
                StatusCode::FORBIDDEN => "Insufficient permissions",
                StatusCode::SERVICE_UNAVAILABLE => "Service unavailable",
                _ => "Internal server error",
            };
            rejection(error.status(), message)
        })?;
        Ok(Handshake {
            parts,
            session,
            caller,
            config: self.config.clone(),
            shutdown: self.shutdown.clone(),
            slots: self.slots.clone(),
        })
    }

    /// The headers that carry a credential, as the shared authorization pipeline expects them.
    ///
    /// A browser sends cookies with a WebSocket request from *any* site, and applies no CORS to
    /// it. A cookie therefore counts only when the page that opened the socket belongs to this
    /// host or to an allowed origin.
    fn credentials(&self, parts: &Parts) -> HeaderMap {
        let headers = &parts.headers;
        let mut credentials = HeaderMap::new();
        if let Some(authorization) = headers.get(AUTHORIZATION) {
            credentials.insert(AUTHORIZATION, authorization.clone());
        } else if let Some(authorization) = subprotocol_token(headers) {
            credentials.insert(AUTHORIZATION, authorization);
        }
        if headers.contains_key(COOKIE) {
            if self.trusts_origin(parts) {
                for cookie in headers.get_all(COOKIE) {
                    credentials.append(COOKIE, cookie.clone());
                }
            } else if self.transport.cookie.is_some() {
                let origin = headers.get(ORIGIN).and_then(|origin| origin.to_str().ok());
                tracing::warn!(
                    origin = %sanitize_log_detail(origin.unwrap_or("none")),
                    "ignored the cookies of a WebSocket request from another origin"
                );
            }
        }
        credentials
    }

    fn trusts_origin(&self, parts: &Parts) -> bool {
        let mut origins = parts.headers.get_all(ORIGIN).iter();
        let (Some(origin), None) = (origins.next(), origins.next()) else {
            return false;
        };
        let Ok(origin) = origin.to_str() else {
            return false;
        };
        if self.allowed_origins.iter().any(|allowed| allowed == origin) {
            return true;
        }
        // Over HTTP/2 the host is in the request target.
        let host = match parts.headers.get(HOST) {
            Some(host) => host.to_str().ok(),
            None => parts.uri.authority().map(|authority| authority.as_str()),
        };
        let origin_host = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"));
        matches!((origin_host, host), (Some(origin), Some(host)) if origin.eq_ignore_ascii_case(host))
    }
}

/// Whether a browser could send this text as an `Origin`. Another one would never match.
fn is_origin(origin: &str) -> bool {
    let host = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"));
    host.is_some_and(|host| {
        !host.is_empty() && !host.contains(|c: char| "/?#@*".contains(c) || c.is_ascii_uppercase())
    })
}

/// The bearer token a browser offers as a subprotocol.
fn subprotocol_token(headers: &HeaderMap) -> Option<HeaderValue> {
    let token = headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|protocols| protocols.to_str().ok())
        .flat_map(|protocols| protocols.split(','))
        .find_map(|protocol| protocol.trim().strip_prefix(TOKEN_SUBPROTOCOL_PREFIX))?;
    let mut authorization = HeaderValue::try_from(format!("Bearer {token}")).ok()?;
    authorization.set_sensitive(true);
    Some(authorization)
}

/// The credential a connection was opened with, to identify its caller again.
pub struct Session {
    provider: Option<Arc<dyn AuthProvider>>,
    transport: AuthTransportConfig,
    credentials: HeaderMap,
    extensions: Extensions,
    requirement: Requirement,
    identified_at: Instant,
}

impl Session {
    /// When the caller was identified for the first time.
    pub fn identified_at(&self) -> Instant {
        self.identified_at
    }

    /// A WebSocket request is a GET, so the pipeline asks for no CSRF token. The origin check on
    /// the cookies takes its place.
    const METHOD: &'static str = "GET";

    async fn identify(&self) -> Result<Caller, AuthorizeError> {
        match &self.requirement {
            Requirement::Unauthorized => Ok(Caller::Anonymous),
            Requirement::Optional => match self.authenticate(&[]).await {
                Ok(user) => Ok(Caller::Authenticated(user)),
                // Other public routes answer an outage as they answer an anonymous caller. A
                // channel would keep a signed-in user anonymous long after the outage.
                Err(error) if error.status() == StatusCode::SERVICE_UNAVAILABLE => Err(error),
                Err(_) => Ok(Caller::Anonymous),
            },
            Requirement::Permissions(groups) => {
                self.authenticate(groups).await.map(Caller::Authenticated)
            }
        }
    }

    async fn authenticate(
        &self,
        groups: &[Vec<String>],
    ) -> Result<ras_auth_core::AuthenticatedUser, AuthorizeError> {
        authorize_request_with_extensions(
            Self::METHOD,
            &self.credentials,
            &self.extensions,
            &self.transport,
            self.provider.as_deref(),
            groups,
        )
        .await
    }

    /// Identifies the caller of an open connection again, with the permissions held by now.
    ///
    /// # Errors
    ///
    /// Why the connection must close: the session is over, is another user's or another
    /// tenant's, or lost the permission of the channel.
    pub async fn identify_again(&self, previous: &Caller) -> Result<Caller, CloseReason> {
        let Caller::Authenticated(previous) = previous else {
            return Ok(Caller::Anonymous);
        };
        // An OPTIONAL_AUTH channel does not go on as anonymous when the session ends: the caller
        // would silently lose what it had.
        let groups: &[Vec<String>] = match &self.requirement {
            Requirement::Permissions(groups) => groups,
            Requirement::Optional | Requirement::Unauthorized => &[],
        };
        let user = self.authenticate(groups).await.map_err(|error| {
            error.log();
            match error.status() {
                StatusCode::UNAUTHORIZED => CloseReason::SessionEnded,
                StatusCode::FORBIDDEN => CloseReason::Denied,
                _ => CloseReason::Unavailable,
            }
        })?;
        if user.user_id != previous.user_id || user.tenant != previous.tenant {
            tracing::warn!("the session of a channel belongs to another user or tenant");
            return Err(CloseReason::SessionEnded);
        }
        Ok(Caller::Authenticated(user))
    }

    /// Refuses a message unless the caller holds the permissions of one of the groups.
    pub fn permit(
        &self,
        message: &str,
        caller: &Caller,
        groups: &[Vec<String>],
    ) -> Result<(), RefusalReason> {
        if let (Caller::Authenticated(user), Some(provider)) = (caller, &self.provider)
            && check_permission_groups(provider.as_ref(), user, groups).is_ok()
        {
            return Ok(());
        }
        let user = caller
            .authenticated()
            .map(|user| sanitize_log_detail(&user.user_id));
        tracing::warn!(
            message,
            user = user.as_deref().unwrap_or("anonymous"),
            "refused a channel message: missing permission"
        );
        Err(RefusalReason::Forbidden)
    }
}

/// A request whose caller may open the channel, as far as permissions go.
pub struct Handshake {
    parts: Parts,
    session: Session,
    caller: Caller,
    config: Arc<ChannelConfig>,
    shutdown: Shutdown,
    slots: Slots,
}

impl Handshake {
    /// The caller.
    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    /// Decodes the path parameters.
    ///
    /// # Errors
    ///
    /// The response for a path that does not decode.
    pub async fn path<P>(&mut self) -> Result<P, Response>
    where
        P: DeserializeOwned + Send,
    {
        match Path::<P>::from_request_parts(&mut self.parts, &()).await {
            Ok(Path(path)) => Ok(path),
            Err(error) => {
                tracing::warn!(
                    detail = %sanitize_log_detail(&error.body_text()),
                    "rejected request: invalid path parameters"
                );
                Err(rejection(
                    StatusCode::BAD_REQUEST,
                    "Invalid path parameters",
                ))
            }
        }
    }

    /// The response for a caller that the access check of the channel denied.
    pub fn deny(&self, error: AccessError) -> Response {
        match error {
            AccessError::NotFound => rejection(StatusCode::NOT_FOUND, "Resource not found"),
            AccessError::Forbidden => rejection(StatusCode::FORBIDDEN, "Insufficient permissions"),
            _ => rejection(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"),
        }
    }

    /// Takes a place for the connection and upgrades it. `connected` gets the socket.
    ///
    /// Answers with an error instead when the request is no WebSocket request, when the service or
    /// the caller has no place left, or when the server stops.
    pub async fn accept<F, Fut>(
        mut self,
        connected: impl FnOnce(Session, Caller, Arc<ChannelConfig>, Shutdown) -> F,
    ) -> Response
    where
        F: FnOnce(WebSocket) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let upgrade = match WebSocketUpgrade::from_request_parts(&mut self.parts, &()).await {
            Ok(upgrade) => upgrade,
            Err(error) => return error.into_response(),
        };
        let slot = match self.slots.take(&self.caller, &self.config) {
            Ok(slot) => slot,
            Err(limit) => {
                tracing::warn!(?limit, "rejected a channel: connection limit reached");
                return match limit {
                    NoSlot::Service => {
                        rejection(StatusCode::SERVICE_UNAVAILABLE, "Service unavailable")
                    }
                    NoSlot::Caller => {
                        rejection(StatusCode::TOO_MANY_REQUESTS, "Too many connections")
                    }
                };
            }
        };
        let Some(open) = self.shutdown.enter() else {
            return rejection(StatusCode::SERVICE_UNAVAILABLE, "Service unavailable");
        };
        let connected = connected(
            self.session,
            self.caller,
            self.config.clone(),
            self.shutdown,
        );
        upgrade
            .protocols([SUBPROTOCOL])
            // Allocated for every connection, also an idle one. It grows for a longer message.
            .read_buffer_size(READ_BUFFER)
            // Refused by the header of the frame, before the server buffers the rest.
            .max_message_size(self.config.max_message_size)
            .max_frame_size(self.config.max_message_size)
            .on_upgrade(move |socket| async move {
                let _held = (slot, open);
                connected(socket).await;
            })
    }
}

fn rejection(status: StatusCode, message: &'static str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_browser_sends_is_an_origin() {
        for origin in ["https://app.example.com", "http://localhost:3000"] {
            assert!(is_origin(origin), "{origin}");
        }
        for other in [
            "app.example.com",
            "https://",
            "https://app.example.com/",
            "https://App.example.com",
            "https://*.example.com",
            "*",
            "null",
            "",
        ] {
            assert!(!is_origin(other), "{other}");
        }
    }
}
