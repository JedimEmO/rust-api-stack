# Create the API crate

The API crate owns the DTOs and the service declarations.
It should not own database connections, runtime configuration or concrete auth logic.

## Cargo features

The generated code refers to runtime crates by path,
so the API crate depends on them itself.
Its features forward to the macro crates' features and switch on the matching runtime dependencies:

```toml
[package]
name = "workspace-api"
edition = "2024"

[dependencies]
ras-rest-macro = { version = "0.5.0", default-features = false }
ras-file-macro = { version = "0.4.0", default-features = false }
ras-channel-core = "0.1.0"
ras-channel-macro = { version = "0.1.0", default-features = false }
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
schemars = { version = "1.2", optional = true }
async-trait = { version = "0.1", optional = true }
ras-transport-core = { version = "0.2.0", optional = true }

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
ras-auth-core = { version = "0.4.0", optional = true }
ras-rest-core = { version = "0.3.0", optional = true }
ras-file-core = { version = "0.3.0", optional = true }
axum = { version = "0.8", features = ["multipart"], optional = true }
axum-extra = { version = "0.10", features = ["query"], optional = true }

[features]
default = []
server = [
    "ras-rest-macro/server",
    "ras-file-macro/server",
    "ras-channel-macro/server",
    "ras-channel-core/server",
    "dep:schemars",
    "dep:async-trait",
    "dep:ras-auth-core",
    "dep:ras-rest-core",
    "dep:ras-file-core",
    "dep:axum",
    "dep:axum-extra",
]
client = [
    "ras-rest-macro/reqwest",
    "ras-file-macro/reqwest",
    "ras-channel-macro/client",
    "ras-channel-core/client",
    "ras-channel-core/rustls",
    "ras-transport-core/reqwest",
]
fs = ["ras-file-macro/fs", "ras-transport-core/fs"]
```

Server crates enable `workspace-api/server`,
and Rust or WASM clients enable `workspace-api/client`.
The macro crates' features decide which code is generated;
the API crate's features are a convenient way to select them from downstream crates.
The channel code reaches its other dependencies through `ras-channel-core`,
which picks the browser's WebSocket in a WASM build.
Its `rustls` feature is for `wss://` in a native client.

Enable `workspace-api/fs` for the native file-client helpers that stream upload
parts from disk.

One caveat applies when more than one crate in a workspace uses the same service macro.
Cargo unifies a macro crate's features across everything it builds in one invocation,
so a workspace build that enables `ras-rest-macro/server` for one crate
enables it for every crate that uses `ras-rest-macro`.
If that matters to you, set `feature_gated: true` in the service declaration.
The generated code is then wrapped in the API crate's own `server` and `client` features,
and the default `build()` constructors in a `reqwest` feature the API crate must declare.
The macro guides list the option.

## Source layout

Split the source by service boundary:

```text
src/
  lib.rs
  tasks.rs
  attachments.rs
  activity.rs
```

`lib.rs` re-exports the DTOs and the generated types:

```rust,ignore
pub mod activity;
pub mod attachments;
pub mod tasks;

pub use activity::*;
pub use attachments::*;
pub use tasks::*;
```

## The task service

`tasks.rs` holds the task DTOs from the previous chapter, a list response, and the REST declaration:

```rust,ignore
use ras_rest_macro::rest_service;
#[cfg(feature = "server")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "server", derive(JsonSchema))]
pub struct TasksResponse {
    pub tasks: Vec<Task>,
}

rest_service!({
    service_name: TaskService,
    base_path: "/api/v1",
    openapi: true,
    resources: {
        /// A project, visible to its members.
        project(project_id: String): [read, write],
    },
    endpoints: [
        GET WITH_PERMISSIONS(["project:read"]) projects/{project_id: String}/tasks() -> TasksResponse {
            access: project.read(project_id),
        },
        POST WITH_PERMISSIONS(["task:write"]) projects/{project_id: String}/tasks(CreateTaskRequest) -> Task {
            access: project.write(project_id),
        },
    ]
});
```

## The attachment service

`attachments.rs` uses the file macro,
because attachments should be streamed and validated before service code sees them:

```rust,ignore
use ras_file_macro::file_service;
#[cfg(feature = "server")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "server", derive(JsonSchema))]
pub struct AttachmentUploadResponse {
    pub attachment_id: String,
    pub file_name: String,
    pub size: u64,
}

file_service!({
    service_name: AttachmentService,
    base_path: "/api/v1/attachments",
    openapi: true,
    resources: {
        /// A task, visible to the members of its project.
        task(task_id: String): [attach],
        /// An attachment, visible to whoever sees its task.
        attachment(attachment_id: String): [read],
    },
    endpoints: [
        UPLOAD WITH_PERMISSIONS(["attachment:write"]) tasks/{task_id: String}/upload multipart {
            max_total_bytes: 52428800,
            reject_unknown_fields: true,
            parts: [
                file file {
                    required: true,
                    max_count: 1,
                    max_bytes: 52428800,
                    filename: required,
                },
            ],
        } -> AttachmentUploadResponse {
            access: task.attach(task_id),
        },

        DOWNLOAD WITH_PERMISSIONS(["attachment:read"]) download/{attachment_id: String} {
            access: attachment.read(attachment_id),
            content_types: ["application/octet-stream"],
            ranges: true,
        },
    ]
});
```

## Activity notifications

`activity.rs` defines the live notifications.
The channel only sends, so it has no `receive`:

```rust,ignore
use ras_channel_macro::channel_service;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActivityEvent {
    TaskChanged { task_id: String },
}

channel_service!({
    service_name: Activity,
    base_path: "/api/v1",
    resources: {
        /// A project, visible to its members.
        project(project_id: String): [read],
    },
    channels: [
        /// What happens in a project.
        WITH_PERMISSIONS(["project:read"]) activity: projects/{project_id: String}/activity {
            access: project.read(project_id),
            send: ActivityEvent,
        },
    ],
});
```

The API crate describes the whole externally visible boundary of the application.
The server crate can focus on persistence, auth and business rules.
