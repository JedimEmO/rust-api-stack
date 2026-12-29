//! The access check of `file_service!` runs before the handler, and before any of an upload is
//! read. Nothing but an `Ok` from the service lets a request through.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use ras_auth_core::{AccessError, AccessResult, AuthenticatedUser, Caller};
use ras_file_core::{
    DownloadResponse, FileError, FileRequestContext, FileResult, JsonResponse, UploadSummary,
};
use ras_file_macro::file_service;
use serde::{Deserialize, Serialize};
use std::{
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
    resources: {
        /// A document in the folder of one user.
        document(folder: String, id: u32): [read, write],
        picture(id: u32): [read],
    },
    endpoints: [
        DOWNLOAD WITH_PERMISSIONS(["user"]) folders/{folder: String}/{id: u32} {
            ranges: true,
            access: document.read(id, folder),
        },
        UPLOAD WITH_PERMISSIONS(["user"]) inbox/{owner: String}/{id: u32} multipart {
            max_total_bytes: 2048,
            parts: [text note { required: true, max_bytes: 1024 }],
        } -> Stored { access: document.write(folder: owner, id) },
        DOWNLOAD OPTIONAL_AUTH pictures/{id: u32} { access: picture.read(id) },
        DOWNLOAD WITH_PERMISSIONS(["user"]) index { access: in_handler },
        DOWNLOAD UNAUTHORIZED logo,
    ]
});

pub struct Document(String);

/// Document 1 of alice is shared with u-bob for reading. Document 13 cannot be checked.
#[derive(Default)]
struct Service {
    handled: Arc<Mutex<Vec<String>>>,
}

impl Service {
    fn handled(&self, what: impl Into<String>) {
        self.handled.lock().unwrap().push(what.into());
    }

    fn download(&self, what: &str) -> FileResult<DownloadResponse> {
        self.handled(what);
        Ok(DownloadResponse::bytes(what.to_string()))
    }
}

#[async_trait::async_trait]
impl VaultTrait for Service {
    type Document = Document;
    type Picture = &'static str;
    type InboxByOwnerByIdState = Document;

    async fn authorize_document(
        &self,
        user: &AuthenticatedUser,
        action: VaultDocumentAction,
        key: VaultDocumentKey<'_>,
    ) -> AccessResult<Document> {
        if *key.id == 13 {
            return Err(AccessError::internal("dsn=postgres://secret"));
        }
        if key.folder != "alice" || *key.id != 1 {
            return Err(AccessError::NotFound);
        }
        match (user.user_id.as_str(), action) {
            ("alice", _) | ("bob", VaultDocumentAction::Read) => {
                Ok(Document("alice/1".to_string()))
            }
            ("bob", VaultDocumentAction::Write) => Err(AccessError::Forbidden),
            _ => Err(AccessError::NotFound),
        }
    }

    async fn authorize_picture(
        &self,
        caller: &Caller,
        action: VaultPictureAction,
        key: VaultPictureKey<'_>,
    ) -> AccessResult<&'static str> {
        let VaultPictureAction::Read = action;
        match (key.id, caller) {
            (1, _) => Ok("public picture"),
            (2, Caller::Authenticated(user)) if user.user_id == "alice" => Ok("private picture"),
            _ => Err(AccessError::NotFound),
        }
    }

    async fn folders_by_folder_by_id(
        &self,
        _ctx: &FileRequestContext<'_>,
        document: Document,
        _path: VaultFoldersByFolderByIdPath,
    ) -> FileResult<DownloadResponse> {
        self.download(&document.0)
    }

    async fn inbox_by_owner_by_id_begin(
        &self,
        _ctx: &FileRequestContext<'_>,
        document: Document,
        _path: &VaultInboxByOwnerByIdPath,
    ) -> FileResult<Document> {
        self.handled("begin");
        Ok(document)
    }

    async fn inbox_by_owner_by_id_part(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: &VaultInboxByOwnerByIdPath,
        state: &mut Document,
        part: &mut VaultInboxByOwnerByIdPart<'_>,
    ) -> FileResult<()> {
        if let VaultInboxByOwnerByIdPart::Note(note) = part {
            state.0 = format!("{}: {note}", state.0);
        }
        Ok(())
    }

    async fn inbox_by_owner_by_id_finish(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: &VaultInboxByOwnerByIdPath,
        state: Document,
        _summary: UploadSummary,
    ) -> FileResult<JsonResponse<Stored>> {
        Ok(JsonResponse::ok(Stored { note: state.0 }))
    }

    async fn inbox_by_owner_by_id_abort(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: &VaultInboxByOwnerByIdPath,
        _state: Document,
        _error: &FileError,
    ) {
        self.handled("abort");
    }

    async fn pictures_by_id(
        &self,
        _ctx: &FileRequestContext<'_>,
        picture: &'static str,
        _path: VaultPicturesByIdPath,
    ) -> FileResult<DownloadResponse> {
        self.download(picture)
    }

    /// Asks for access itself, and passes the denial on.
    async fn index(
        &self,
        ctx: &FileRequestContext<'_>,
        _path: VaultIndexPath,
    ) -> FileResult<DownloadResponse> {
        let user = ctx.user.ok_or(FileError::Unauthorized)?;
        let key = VaultDocumentKey {
            folder: &"alice".to_string(),
            id: &1,
        };
        let document = self
            .authorize_document(user, VaultDocumentAction::Write, key)
            .await?;
        self.download(&document.0)
    }

    async fn logo(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: VaultLogoPath,
    ) -> FileResult<DownloadResponse> {
        self.download("logo")
    }
}

/// The token is the user ID. Everybody is a `user`, except `guest`, who has no permission.
#[derive(Clone)]
struct Tokens;

impl ras_auth_core::AuthProvider for Tokens {
    fn authenticate(&self, token: String) -> ras_auth_core::AuthFuture<'_> {
        Box::pin(async move {
            let permission = match token.as_str() {
                "invalid" => return Err(ras_auth_core::AuthError::InvalidToken),
                "guest" => "none",
                _ => "user",
            };
            Ok(AuthenticatedUser {
                user_id: token,
                permissions: [permission.to_string()].into(),
                tenant: None,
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

/// Sends one request to a fresh service. A `POST` carries a valid upload.
async fn send(caller: Option<&str>, method: &str, uri: &str) -> Outcome {
    let service = Service::default();
    let handled = service.handled.clone();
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

/// What the policy above should answer, written out independently of it.
fn expected(caller: Option<&str>, folder: &str, id: u32, write: bool) -> u16 {
    match caller {
        None | Some("invalid") => 401,
        Some("guest") => 403,
        _ if id == 13 => 500,
        _ if (folder, id) != ("alice", 1) => 404,
        Some("alice") => 200,
        Some("bob") if write => 403,
        Some("bob") => 200,
        Some(_) => 404,
    }
}

#[tokio::test]
async fn only_a_grant_reaches_the_handler_or_the_body() {
    let callers = [
        None,
        Some("invalid"),
        Some("guest"),
        Some("alice"),
        Some("bob"),
        Some("eve"),
    ];
    let mut grants = 0;
    for caller in callers {
        for folder in ["alice", "bob", "eve"] {
            for id in [1, 2, 13] {
                for (method, route, write) in [
                    ("GET", "folders", false),
                    ("HEAD", "folders", false),
                    ("POST", "inbox", true),
                ] {
                    let uri = format!("/files/{route}/{folder}/{id}");
                    let context = format!("{caller:?} {method} {uri}");
                    let outcome = send(caller, method, &uri).await;
                    let status = expected(caller, folder, id, write);
                    assert_eq!(outcome.status.as_u16(), status, "{context}");
                    let granted = status == 200;
                    assert_eq!(outcome.handled.len(), usize::from(granted), "{context}");
                    assert_eq!(outcome.body_read, granted && write, "{context}");
                    grants += usize::from(granted);
                }
            }
        }
    }
    // alice on all three, bob on the two that read.
    assert_eq!(grants, 5);
}

#[tokio::test]
async fn the_upload_continues_with_the_resource_of_the_check() {
    let outcome = send(Some("alice"), "POST", "/files/inbox/alice/1").await;
    assert_eq!(outcome.text, r#"{"note":"alice/1: hello"}"#);
    assert_eq!(outcome.handled, ["begin"]);
}

#[tokio::test]
async fn denials_do_not_say_why() {
    let hidden = send(Some("eve"), "GET", "/files/folders/alice/1").await;
    let missing = send(Some("eve"), "GET", "/files/folders/alice/2").await;
    assert_eq!(hidden.status, missing.status);
    assert_eq!(hidden.text, missing.text);

    let failed = send(Some("alice"), "GET", "/files/folders/alice/13").await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!failed.text.contains("secret"), "{}", failed.text);
}

#[tokio::test]
async fn an_optional_caller_reaches_the_policy_as_a_caller() {
    let cases = [
        (None, 1, 200),
        (Some("invalid"), 1, 200),
        (None, 2, 404),
        // A bad credential is an anonymous caller, not the user it claims to be.
        (Some("invalid"), 2, 404),
        (Some("eve"), 2, 404),
        (Some("alice"), 2, 200),
    ];
    for (caller, id, status) in cases {
        let outcome = send(caller, "GET", &format!("/files/pictures/{id}")).await;
        assert_eq!(outcome.status.as_u16(), status, "{caller:?} picture {id}");
        assert_eq!(outcome.handled.len(), usize::from(status == 200));
    }
    assert_eq!(send(None, "GET", "/files/logo").await.status, 200);
}

#[tokio::test]
async fn a_handler_can_ask_for_access_itself() {
    for (caller, status) in [("alice", 200), ("bob", 403), ("eve", 404)] {
        let outcome = send(Some(caller), "GET", "/files/index").await;
        assert_eq!(outcome.status.as_u16(), status, "{caller}");
        assert_eq!(outcome.handled.len(), usize::from(status == 200));
    }
}

/// A reviewed list of the operations the server does not check, as a service can keep in CI.
#[cfg(feature = "permissions")]
#[test]
fn the_manifest_lists_the_operations_without_a_check() {
    use ras_permission_manifest::{AccessInfo, PermissionManifest};
    let manifest = PermissionManifest::from_services([generate_vault_permission_manifest()]);
    let unchecked: Vec<_> = manifest
        .unchecked_operations()
        .map(|(_, operation)| (operation.operation_name.as_str(), &operation.access))
        .collect();
    assert_eq!(unchecked, [("index", &AccessInfo::InHandler)]);

    let checked: Vec<_> = manifest.services[0]
        .operations
        .iter()
        .filter(|operation| {
            operation.access
                == AccessInfo::Checked {
                    resource: "document".to_string(),
                    action: "write".to_string(),
                }
        })
        .collect();
    assert_eq!(checked.len(), 1);
}

#[test]
fn the_openapi_document_names_the_checks_and_their_404() {
    let paths = generate_vault_openapi()["paths"].clone();
    let upload = &paths["/inbox/{owner}/{id}"]["post"];
    assert_eq!(
        upload["x-resource-access"],
        serde_json::json!({ "resource": "document", "action": "write" })
    );
    assert!(upload["responses"]["404"].is_object());
    assert!(paths["/index"]["get"]["x-resource-access"].is_null());
}
