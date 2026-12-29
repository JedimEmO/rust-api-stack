//! `tenancy: required` keeps every download and upload of `file_service!` inside the tenant of its
//! session.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use ras_auth_core::{
    AccessError, AccessResult, AuthError, AuthFuture, AuthProvider, AuthenticatedUser, TenantId,
    TenantOwned,
};
use ras_file_core::{
    DownloadResponse, FileRequestContext, FileResult, JsonResponse, UploadSummary,
};
use ras_file_macro::file_service;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};
use tower::ServiceExt;

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Stored {
    pub note: String,
}

file_service!({
    service_name: Vault,
    base_path: "/files",
    openapi: true,
    tenancy: required,
    resources: {
        document(id: u32): [read, write],
    },
    endpoints: [
        DOWNLOAD WITH_PERMISSIONS(["member"]) documents/{id: u32} { access: document.read(id) },
        UPLOAD WITH_PERMISSIONS(["member"]) inbox/{id: u32} multipart {
            max_total_bytes: 2048,
            parts: [text note { required: true, max_bytes: 1024 }],
        } -> Stored { access: document.write(id) },
        DOWNLOAD WITH_PERMISSIONS(["member"]) index { access: in_handler },
        DOWNLOAD WITH_PERMISSIONS(["member"]) audit { access: permission_only, tenant: none },
        DOWNLOAD OPTIONAL_AUTH logo { tenant: none, access: in_handler },
    ]
});

/// Document 1 is acme's, 2 is globex's, and 3 has no tenant filled in.
#[derive(Clone, Copy)]
pub struct Document {
    id: u32,
    tenant: &'static str,
}

const DOCUMENTS: [Document; 3] = [
    Document {
        id: 1,
        tenant: "acme",
    },
    Document {
        id: 2,
        tenant: "globex",
    },
    Document { id: 3, tenant: "" },
];

impl TenantOwned for Document {
    fn tenant_id(&self) -> Cow<'_, str> {
        self.tenant.into()
    }
}

struct Service {
    /// Whether the query filters on the tenant, as it should. The server has to give the same
    /// answers when it does not.
    filters: bool,
    handled: Arc<Mutex<Vec<String>>>,
}

impl Service {
    fn handled(&self, what: impl Into<String>) -> String {
        let what = what.into();
        self.handled.lock().unwrap().push(what.clone());
        what
    }
}

#[async_trait::async_trait]
impl VaultTrait for Service {
    type Document = Document;
    type InboxByIdState = String;

    async fn authorize_document(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        _action: VaultDocumentAction,
        key: VaultDocumentKey<'_>,
    ) -> AccessResult<Document> {
        DOCUMENTS
            .into_iter()
            .filter(|document| !self.filters || document.tenant == tenant.as_str())
            .find(|document| document.id == *key.id)
            .ok_or(AccessError::NotFound)
    }

    async fn documents_by_id(
        &self,
        _ctx: &FileRequestContext<'_>,
        tenant: &TenantId,
        document: Document,
        _path: VaultDocumentsByIdPath,
    ) -> FileResult<DownloadResponse> {
        let what = format!("{}/{} in {tenant}", document.tenant, document.id);
        Ok(DownloadResponse::bytes(self.handled(what)))
    }

    async fn inbox_by_id_begin(
        &self,
        _ctx: &FileRequestContext<'_>,
        tenant: &TenantId,
        document: Document,
        _path: &VaultInboxByIdPath,
    ) -> FileResult<String> {
        Ok(self.handled(format!("{}/{} in {tenant}", document.tenant, document.id)))
    }

    async fn inbox_by_id_part(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: &VaultInboxByIdPath,
        _state: &mut String,
        _part: &mut VaultInboxByIdPart<'_>,
    ) -> FileResult<()> {
        Ok(())
    }

    async fn inbox_by_id_finish(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: &VaultInboxByIdPath,
        state: String,
        _summary: UploadSummary,
    ) -> FileResult<JsonResponse<Stored>> {
        Ok(JsonResponse::ok(Stored { note: state }))
    }

    async fn index(
        &self,
        _ctx: &FileRequestContext<'_>,
        tenant: &TenantId,
        _path: VaultIndexPath,
    ) -> FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes(
            self.handled(format!("index {tenant}")),
        ))
    }

    async fn audit(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: VaultAuditPath,
    ) -> FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes(self.handled("audit")))
    }

    async fn logo(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: VaultLogoPath,
    ) -> FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes(self.handled("logo")))
    }
}

/// The token is `<user>` or `<user>@<tenant>`. Everybody is a `member`, except `guest`.
#[derive(Clone)]
struct Tokens;

impl AuthProvider for Tokens {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            let (user, tenant) = match token.split_once('@') {
                Some((user, tenant)) => {
                    let tenant = TenantId::new(tenant).map_err(|_| AuthError::InvalidToken)?;
                    (user, Some(tenant))
                }
                None => (&*token, None),
            };
            let permission = if user == "guest" { "none" } else { "member" };
            Ok(AuthenticatedUser {
                user_id: user.to_string(),
                permissions: [permission.to_string()].into(),
                tenant,
                metadata: None,
            })
        })
    }
}

struct Outcome {
    status: StatusCode,
    text: String,
    handled: Vec<String>,
    body_read: bool,
}

const UPLOAD: &str =
    "--x\r\ncontent-disposition: form-data; name=\"note\"\r\n\r\nhello\r\n--x--\r\n";

/// Sends one request to a fresh service. The body is a valid upload.
async fn send(filters: bool, caller: Option<&str>, method: &str, uri: &str) -> Outcome {
    let handled = Arc::<Mutex<Vec<String>>>::default();
    let service = Service {
        filters,
        handled: handled.clone(),
    };
    let app = VaultBuilder::new(service).auth_provider(Tokens).build();

    let read = Arc::new(AtomicBool::new(false));
    let probe = read.clone();
    let body = Body::from_stream(futures_util::stream::once(async move {
        probe.store(true, SeqCst);
        Ok::<_, Infallible>(UPLOAD)
    }));
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "multipart/form-data; boundary=x");
    if let Some(caller) = caller {
        request = request.header("authorization", format!("Bearer {caller}"));
    }
    let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let handled = handled.lock().unwrap().clone();
    Outcome {
        status,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
        handled,
        body_read: read.load(SeqCst),
    }
}

/// What a request for one document should answer, written out independently of the service.
fn expected(caller: Option<&str>, id: u32) -> u16 {
    match (caller, id) {
        (None, _) => 401,
        (Some("guest@acme" | "alice"), _) => 403,
        (Some("alice@acme"), 1) | (Some("alice@globex"), 2) => 200,
        _ => 404,
    }
}

#[tokio::test]
async fn a_request_reaches_only_the_documents_of_its_tenant() {
    let callers = [
        None,
        Some("guest@acme"),
        Some("alice"),
        Some("alice@acme"),
        Some("alice@globex"),
        Some("alice@ACME"),
    ];
    let mut grants = 0;
    for filters in [true, false] {
        for caller in callers {
            for id in 1..=4 {
                for (method, route) in [
                    ("GET", "documents"),
                    ("HEAD", "documents"),
                    ("POST", "inbox"),
                ] {
                    let uri = format!("/files/{route}/{id}");
                    let context = format!("{caller:?} {method} {uri} filters={filters}");
                    let outcome = send(filters, caller, method, &uri).await;
                    let expected = expected(caller, id);
                    assert_eq!(outcome.status.as_u16(), expected, "{context}");
                    if expected == 200 {
                        grants += 1;
                        let tenant = ["acme", "globex"][id as usize - 1];
                        assert_eq!(outcome.handled, [format!("{tenant}/{id} in {tenant}")]);
                    } else {
                        assert!(outcome.handled.is_empty(), "{context}");
                        assert!(!outcome.body_read, "{context}");
                    }
                }
            }
        }
    }
    assert_eq!(grants, 2 * 2 * 3);
}

#[tokio::test]
async fn a_document_of_another_tenant_answers_like_a_missing_one() {
    for filters in [true, false] {
        for (method, route) in [("GET", "documents"), ("POST", "inbox")] {
            let uri = |id: u32| format!("/files/{route}/{id}");
            let missing = send(filters, Some("alice@acme"), method, &uri(4)).await;
            for id in [2, 3] {
                let hidden = send(filters, Some("alice@acme"), method, &uri(id)).await;
                assert_eq!(hidden.status, missing.status);
                assert_eq!(hidden.text, missing.text);
            }
        }
    }
}

#[tokio::test]
async fn every_other_endpoint_needs_a_tenant_unless_it_is_exempt() {
    // Statuses for: anonymous, a member without a tenant, a member of acme.
    for (uri, statuses) in [
        ("/files/index", [401, 403, 200]),
        // A permission held in a tenant does not count outside it.
        ("/files/audit", [401, 200, 403]),
        ("/files/logo", [200, 200, 200]),
    ] {
        for (caller, status) in [None, Some("alice"), Some("alice@acme")]
            .into_iter()
            .zip(statuses)
        {
            let outcome = send(true, caller, "GET", uri).await;
            assert_eq!(outcome.status.as_u16(), status, "{caller:?} {uri}");
            assert_eq!(outcome.handled.len(), usize::from(status == 200));
        }
    }
}

#[test]
fn the_openapi_document_marks_the_endpoints_that_need_a_tenant() {
    let document = generate_vault_openapi();
    let mut marked = Vec::new();
    for (path, operations) in document["paths"].as_object().unwrap() {
        for operation in operations.as_object().unwrap().values() {
            if operation.get("x-tenant-required") == Some(&serde_json::json!(true)) {
                marked.push(path.trim_start_matches("/files"));
            }
        }
    }
    marked.sort();
    assert_eq!(marked, ["/documents/{id}", "/inbox/{id}", "/index"]);
}
