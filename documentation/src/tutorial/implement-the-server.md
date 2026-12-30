# Implement the server

The server crate depends on the API crate with `features = ["server"]`
and implements the generated traits.

```toml
[dependencies]
workspace-api = { path = "../workspace-api", default-features = false, features = ["server"] }
ras-auth-core = "0.4.0"
ras-rest-core = "0.3.0"
ras-file-core = "0.3.0"
ras-channel-core = { version = "0.1.0", features = ["server"] }
axum = "0.8"
tokio = { version = "1.0", features = ["full"] }
async-trait = "0.1"
```

## The auth provider

An auth provider turns a credential into an `AuthenticatedUser`.
The permission checks declared in the API definition run after authentication
and before the handler.

```rust,ignore
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser};

#[derive(Clone)]
pub struct AppAuthProvider {
    sessions: SessionStore,
}

impl AuthProvider for AppAuthProvider {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            let session = self
                .sessions
                .lookup(&token)
                .await
                .map_err(|error| AuthError::Internal(error.to_string()))?
                .ok_or(AuthError::InvalidToken)?;

            Ok(AuthenticatedUser::new(session.user_id).with_permissions(session.permissions))
        })
    }
}
```

Keep the two errors apart.
`InvalidToken` tells the client to sign in again,
and `Internal` becomes a 503, so a database outage does not sign everybody out.

Handlers do not parse tokens.
A protected generated method receives the authenticated user as a typed argument.

## The REST handlers

Generated REST handler methods return `RestResult<T>`,
which carries either a `RestResponse` with its status or a `RestError`.

```rust,ignore
use ras_auth_core::{AccessError, AccessResult, AuthenticatedUser};
use ras_rest_core::{RestResponse, RestResult};
use workspace_api::{
    CreateTaskRequest, Task, TaskServiceProjectAction, TaskServiceProjectKey, TaskServiceTrait,
    TasksResponse,
};

#[derive(Clone)]
pub struct TaskHandlers {
    tasks: TaskRepository,
}

#[async_trait::async_trait]
impl TaskServiceTrait for TaskHandlers {
    type Project = ProjectRow;

    async fn authorize_project(
        &self,
        user: &AuthenticatedUser,
        action: TaskServiceProjectAction,
        key: TaskServiceProjectKey<'_>,
    ) -> AccessResult<ProjectRow> {
        let project = self
            .tasks
            .project(key.project_id)
            .await
            .map_err(AccessError::internal)?
            .ok_or(AccessError::NotFound)?;
        match (project.role_of(&user.user_id), action) {
            (None, _) => Err(AccessError::NotFound),
            (Some(Role::Viewer), TaskServiceProjectAction::Write) => Err(AccessError::Forbidden),
            (Some(_), _) => Ok(project),
        }
    }

    async fn get_projects_by_project_id_tasks(
        &self,
        _user: &AuthenticatedUser,
        project: ProjectRow,
        _project_id: String,
    ) -> RestResult<TasksResponse> {
        let tasks = self.tasks.in_project(&project).await?;
        Ok(RestResponse::ok(TasksResponse { tasks }))
    }

    async fn post_projects_by_project_id_tasks(
        &self,
        user: &AuthenticatedUser,
        project: ProjectRow,
        _project_id: String,
        request: CreateTaskRequest,
    ) -> RestResult<Task> {
        let task = self.tasks.create(user, &project, request).await?;
        Ok(RestResponse::created(task))
    }

}
```

`authorize_project` answers for every operation on a project, so the membership rule is written once.
The server calls it after the permission check, and a handler only runs with the `ProjectRow` it returned.
Somebody outside the project gets the same 404 as for a project that does not exist.

The generated signature mirrors the API declaration.
Protected endpoints get `&AuthenticatedUser`, then the checked resource, path parameters are typed arguments,
and request bodies are typed structs.
The method name is the HTTP method followed by the path, with `by_` before each path parameter.

The `?` operators assume the repository's error type converts into `RestError`.
That `From` impl is where you decide the status and message a client sees;
`RestError::with_internal` keeps the underlying error for the server log
without sending it to the client.

## The file handlers

An upload runs in phases: `begin`, then `part` for each multipart field, then `finish`.
The phases let the generated code authenticate before any bytes are read,
enforce size limits, reject unknown fields and make sure every file stream is consumed.
An optional `abort` method cleans up when an upload fails part-way.

```rust,ignore
use ras_file_core::{FileRequestContext, FileResult, JsonResponse};
use workspace_api::{
    AttachmentServiceTrait, AttachmentServiceTasksByTaskIdUploadPart,
    AttachmentServiceTasksByTaskIdUploadPath, AttachmentUploadResponse,
};

pub struct UploadState {
    attachment_id: Option<String>,
    file_name: Option<String>,
    size: u64,
}

#[async_trait::async_trait]
impl AttachmentServiceTrait for AttachmentHandlers {
    type Task = TaskRow;
    type Attachment = AttachmentRow;
    type TasksByTaskIdUploadState = UploadState;

    async fn tasks_by_task_id_upload_begin(
        &self,
        ctx: &FileRequestContext<'_>,
        task: TaskRow,
        _path: &AttachmentServiceTasksByTaskIdUploadPath,
    ) -> FileResult<Self::TasksByTaskIdUploadState> {
        self.attachments.reserve(ctx.user, &task).await
    }

    async fn tasks_by_task_id_upload_part(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: &AttachmentServiceTasksByTaskIdUploadPath,
        state: &mut Self::TasksByTaskIdUploadState,
        part: &mut AttachmentServiceTasksByTaskIdUploadPart<'_>,
    ) -> FileResult<()> {
        match part {
            AttachmentServiceTasksByTaskIdUploadPart::File(file) => {
                while let Some(chunk) = file.next_chunk().await? {
                    state.size += chunk.len() as u64;
                    self.attachments.write_chunk(state, &chunk).await?;
                }
                state.file_name = file.file_name().map(str::to_owned);
            }
        }

        Ok(())
    }

    async fn tasks_by_task_id_upload_finish(
        &self,
        _ctx: &FileRequestContext<'_>,
        _path: &AttachmentServiceTasksByTaskIdUploadPath,
        state: Self::TasksByTaskIdUploadState,
        _summary: ras_file_core::UploadSummary,
    ) -> FileResult<JsonResponse<AttachmentUploadResponse>> {
        Ok(JsonResponse::ok(state.into_response()?))
    }

    // authorize_task, authorize_attachment and the download handler are left out here.
}
```

`begin` receives the task that `authorize_task` returned.
The check runs before the first byte of the file is read.

Generated names include the path segments, so several uploads can coexist in one service.
The authenticated user arrives in `ctx.user`,
an `Option` because the same context type serves public endpoints.

## Mount the app

Build the generated routers and merge them into one Axum app:

```rust,ignore
let auth = AppAuthProvider::new(session_store);

let task_routes = workspace_api::TaskServiceBuilder::new(TaskHandlers { tasks })
    .auth_provider(auth.clone())
    .build();

let attachment_routes =
    workspace_api::AttachmentServiceBuilder::new(AttachmentHandlers { attachments })
        .auth_provider(auth.clone())
        .build();

let app = axum::Router::new()
    .merge(task_routes)
    .merge(attachment_routes);
```

The activity channel is a router too, from `ActivityBuilder`.
The [channel guide](../macros/channel-service.md#implementing-the-server) shows how to implement and mount it.

## Generate the specs during the build

A server `build.rs` can write the OpenAPI documents for frontends.
It needs the API crate as a build dependency with the `server` feature:

```toml
[build-dependencies]
workspace-api = { path = "../workspace-api", default-features = false, features = ["server"] }
```

```rust,ignore
fn main() {
    workspace_api::generate_taskservice_openapi_to_file()
        .expect("generate task OpenAPI");
    workspace_api::generate_attachmentservice_openapi_to_file()
        .expect("generate attachment OpenAPI");
}
```

Each `_to_file` function writes `target/openapi/<service name in lowercase>.json`,
such as `target/openapi/taskservice.json`.
The path is relative to the directory the build script runs in, which is the server crate's own directory.
Give `openapi` an `output` path, as in `openapi: { output: "../../openapi/tasks.json" }`,
to choose the location.
With the `expect` calls above, an authored example that cannot go into the document fails the build,
and the message names the endpoint and the example.

This keeps the generated client input tied to the exact contract the server compiled against.

