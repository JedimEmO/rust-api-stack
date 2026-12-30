use crate::config;
use bidirectional_chat_api::auth::{
    HealthResponse, LoginRequest, LoginResponse, RegisterRequest, RegisterResponse,
};
use jiff::Timestamp;
use ras_auth_core::AuthenticatedUser;
use ras_identity_core::{UserPermissions, VerifiedIdentity};
use ras_identity_local::{LocalUserError, LocalUserProvider};
use ras_identity_session::SessionService;
use ras_rest_core::{RestError, RestResponse, RestResult};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use tracing::{debug, info, warn};

/// The shortest password for a new account.
const MIN_PASSWORD: usize = 8;

#[derive(Clone)]
pub(crate) struct ChatPermissions {
    admin_users: Vec<config::AdminUser>,
}

// REST API handlers
#[derive(Clone)]
pub(crate) struct AuthHandlers {
    pub(crate) session_service: Arc<SessionService>,
    pub(crate) identity_provider: Arc<LocalUserProvider>,
    /// Names that carry configured permissions, and that nobody may register.
    pub(crate) reserved_usernames: Arc<HashSet<String>>,
}

impl ChatPermissions {
    pub(crate) fn new(admin_users: Vec<config::AdminUser>) -> Self {
        Self { admin_users }
    }
}

#[async_trait::async_trait]
impl UserPermissions for ChatPermissions {
    async fn get_permissions(
        &self,
        identity: &VerifiedIdentity,
    ) -> ras_identity_core::IdentityResult<Vec<String>> {
        // Configured admins are local accounts; a namesake at another provider is
        // a different user and gets no admin rights.
        if identity.provider_id != "local" {
            return Ok(vec!["user".to_string()]);
        }
        for admin_user in &self.admin_users {
            if admin_user.username == identity.subject {
                return Ok(admin_user.permissions.clone());
            }
        }

        // Default permissions for regular users
        Ok(vec!["user".to_string()])
    }
}

impl AuthHandlers {
    async fn handle_login(&self, request: LoginRequest) -> RestResult<LoginResponse> {
        debug!("Processing login request");

        // Create auth payload
        let provider_id = request.provider.as_deref().unwrap_or("local");
        let auth_payload = json!({
            "username": request.username,
            "password": request.password,
            "provider": provider_id,
        });

        // Begin session
        let token = self
            .session_service
            .begin_session(provider_id, auth_payload)
            .await
            .map_err(|error| {
                warn!(provider = %provider_id, %error, "Login failed");
                if error.is_outage() {
                    return RestError::new(503, "Try again later");
                }
                RestError::unauthorized("Invalid credentials")
            })?;

        // Parse token to get user info (for response)
        let claims = self
            .session_service
            .verify_session(&token)
            .await
            .map_err(|e| {
                warn!("Token verification failed: {}", e);
                RestError::internal_server_error("Token verification failed")
            })?;

        info!(user_id = %claims.sub, "User logged in successfully");
        Ok(RestResponse::ok(LoginResponse {
            token,
            expires_at: claims.exp,
            user_id: claims.sub,
        }))
    }

    async fn handle_register(&self, request: RegisterRequest) -> RestResult<RegisterResponse> {
        debug!("Processing registration request");

        // The name is shown to others and written to the log.
        let name = &request.username;
        let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        if !(1..=32).contains(&name.len()) || !name.chars().all(allowed) {
            return Err(RestError::bad_request(
                "A username has 1 to 32 letters, digits, dots, dashes and underscores",
            ));
        }
        if request.password.chars().count() < MIN_PASSWORD {
            return Err(RestError::bad_request(
                "A password has at least 8 characters",
            ));
        }

        // Permissions follow the username, so a configured administrator who has no account yet
        // must not lose the name to whoever registers it first.
        if self.reserved_usernames.contains(&request.username) {
            warn!(username = %request.username, "Registration of a reserved username refused");
            return Err(RestError::conflict("Username already exists"));
        }

        // Add user
        self.identity_provider
            .add_user(
                request.username.clone(),
                request.password,
                request.email.clone(),
                request.display_name.clone(),
            )
            .await
            .map_err(|error| {
                warn!(username = %request.username, %error, "Registration failed");
                match error {
                    LocalUserError::UserAlreadyExists { .. } => {
                        RestError::conflict("Username already exists")
                    }
                    LocalUserError::PasswordTooLong { max_bytes } => {
                        RestError::bad_request(format!("A password has at most {max_bytes} bytes"))
                    }
                    error => RestError::with_internal(500, "Registration failed", error),
                }
            })?;

        info!(username = %request.username, email = ?request.email, "User registered successfully");

        Ok(RestResponse::created(RegisterResponse {
            message: "User registered successfully".to_string(),
            username: request.username,
            display_name: request.display_name,
        }))
    }

    async fn handle_health(&self) -> RestResult<HealthResponse> {
        Ok(RestResponse::ok(HealthResponse {
            status: "OK".to_string(),
            timestamp: Timestamp::now().to_string(),
        }))
    }
}
pub(crate) struct AuthServiceImpl {
    pub(crate) handlers: AuthHandlers,
}

#[async_trait::async_trait]
impl bidirectional_chat_api::auth::ChatAuthServiceTrait for AuthServiceImpl {
    async fn post_auth_login(&self, request: LoginRequest) -> RestResult<LoginResponse> {
        self.handlers.handle_login(request).await
    }

    async fn post_auth_register(&self, request: RegisterRequest) -> RestResult<RegisterResponse> {
        self.handlers.handle_register(request).await
    }

    /// Forgetting the token is not enough: whoever has a copy could go on.
    async fn post_auth_logout(&self, user: &AuthenticatedUser) -> RestResult<()> {
        let ended = self.handlers.session_service.end_session(user).await;
        ended.map_err(|error| RestError::with_internal(503, "Try again later", error))?;
        Ok(RestResponse::no_content())
    }

    async fn get_health(&self) -> RestResult<HealthResponse> {
        self.handlers.handle_health().await
    }
}
