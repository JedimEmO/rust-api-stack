//! Parsed JSON-RPC service contract shared by parser and emitters.

use ras_access_codegen::{AccessRules, CallerKind, Guard, GuardOptions};
use syn::{Ident, Type};

#[derive(Debug)]
pub(crate) struct ServiceDefinition {
    pub(crate) service_name: Ident,
    pub(crate) openrpc: Option<OpenRpcConfig>,
    pub(crate) explorer: Option<ExplorerConfig>,
    pub(crate) feature_gated: bool,
    /// Require an `application/json` request `Content-Type`. Defaults to `true`.
    /// Set `require_json_content_type: false` to accept any content type.
    pub(crate) require_json_content_type: bool,
    /// Maximum request body size in bytes. Defaults to 2 MiB (axum's default).
    pub(crate) body_limit: Option<usize>,
    /// Gate the explorer page and `openrpc.json` behind authentication (any
    /// authenticated user). Defaults to `false` — the explorer is public when
    /// enabled, matching conventional API-explorer behavior.
    pub(crate) docs_require_auth: bool,
    /// The declared resources, checked against the `access` option of every method.
    pub(crate) access: AccessRules,
    pub(crate) methods: Vec<MethodDefinition>,
}

/// Default maximum JSON body size in bytes (matches axum's default).
pub(crate) const DEFAULT_BODY_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub(crate) enum OpenRpcConfig {
    Enabled,
    WithPath(String),
}

#[derive(Debug)]
pub(crate) enum ExplorerConfig {
    Enabled,
    WithPath(String),
}

#[derive(Debug)]
pub(crate) struct MethodDefinition {
    pub(crate) docs: Option<DocComment>,
    pub(crate) auth: AuthRequirement,
    pub(crate) name: Ident,
    pub(crate) request_type: Type,
    pub(crate) response_type: Type,
    pub(crate) version: Option<String>,
    pub(crate) wire_name: Option<String>,
    pub(crate) versions: Vec<MethodVersionDefinition>,
    /// How the method is guarded. Covers the legacy versions as well.
    pub(crate) guard_options: GuardOptions,
    pub(crate) examples: Vec<MethodExample>,
}

/// An authored call example: typed request value and its result or error.
#[derive(Debug)]
pub(crate) struct MethodExample {
    pub(crate) name: Ident,
    pub(crate) docs: Option<DocComment>,
    /// `None` exactly when the request type is `()`.
    pub(crate) params: Option<syn::Expr>,
    pub(crate) outcome: ExampleOutcome,
}

#[derive(Debug)]
pub(crate) enum ExampleOutcome {
    Result(syn::Expr),
    Error {
        code: i32,
        message: String,
        data: Option<syn::Expr>,
    },
}

#[derive(Debug)]
pub(crate) struct MethodVersionDefinition {
    pub(crate) version: String,
    pub(crate) wire_name: String,
    pub(crate) request_type: Type,
    pub(crate) response_type: Type,
    pub(crate) migration_type: Type,
}

#[derive(Debug)]
pub(crate) struct DocComment {
    pub(crate) summary: String,
    pub(crate) description: String,
}

impl DocComment {
    pub(crate) fn from_lines(lines: Vec<String>) -> Option<Self> {
        let lines: Vec<String> = lines
            .into_iter()
            .map(|line| line.trim().to_string())
            .collect();
        let start = lines.iter().position(|line| !line.is_empty())?;
        let end = lines.iter().rposition(|line| !line.is_empty())?;
        let lines = &lines[start..=end];

        Some(Self {
            summary: lines[0].clone(),
            description: lines.join("\n"),
        })
    }
}

#[derive(Debug)]
pub(crate) enum AuthRequirement {
    Unauthorized,
    /// Public method that opportunistically identifies its caller. Never rejected
    /// for auth reasons; the handler receives a `ras_jsonrpc_core::Caller`.
    OptionalAuth,
    WithPermissions(Vec<Vec<String>>), // Vec of permission groups - OR between groups, AND within groups
}

impl MethodDefinition {
    pub(crate) fn guard(&self) -> Guard<'_> {
        Guard {
            caller: self.auth.caller_kind(),
            options: &self.guard_options,
        }
    }
}

impl AuthRequirement {
    fn caller_kind(&self) -> CallerKind {
        match self {
            Self::Unauthorized => CallerKind::Unidentified,
            Self::OptionalAuth => CallerKind::Optional,
            Self::WithPermissions(groups) => CallerKind::with_permissions(groups),
        }
    }
}
