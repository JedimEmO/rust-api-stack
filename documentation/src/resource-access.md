# Resource access

A permission says what kind of thing a caller may do.
It does not say which one they may do it to:

```rust,ignore
GET WITH_PERMISSIONS(["user"]) users/{user_id: String}/tasks/{task_id: String}() -> Task,
```

Every signed-in user holds `user`, so every user passes this check for every `user_id`.
Unless the handler compares the path with the caller, anybody can read anybody's tasks by changing the URL.
Nothing fails when the comparison is missing, and the endpoint looks protected in the generated documents.

A service can put this second check in its definition as well.
The generated server then asks the service about the resource before the handler runs,
and a service without an answer does not compile.

The service macros share the syntax:
`rest_service!`, `file_service!`, `jsonrpc_service!` and `channel_service!`.

## Declaring the check

We name the resources of the service, the keys that identify one, and the actions a caller may ask for.
Each operation then says which action it performs, and on what:

```rust,ignore
rest_service!({
    service_name: TaskService,
    base_path: "/api/v1",
    resources: {
        /// A task on the list of one user.
        task(user_id: String, task_id: String): [read, write],
    },
    endpoints: [
        GET WITH_PERMISSIONS(["user"]) users/{user_id: String}/tasks/{task_id: String}() -> Task {
            access: task.read(user_id, task_id),
        },
        PUT WITH_PERMISSIONS(["user"]) users/{user_id: String}/tasks/{task_id: String}(UpdateTask) -> Task {
            access: task.write(user_id, task_id),
        },
        GET WITH_PERMISSIONS(["user"]) tasks() -> Vec<Task> {
            access: in_handler,
        },
        DELETE WITH_PERMISSIONS(["admin"]) users/{user_id: String}() -> () {
            access: permission_only,
        },
    ]
});
```

`access` takes one of three values:

| Value | Meaning |
| --- | --- |
| `resource.action(keys)` | The server asks the service, and the handler runs only on a yes. |
| `in_handler` | The handler decides. Use it when there is no single resource to ask about, such as a list. |
| `permission_only` | Holding the permission is enough for every resource. |

In a service that declares `resources`, every `WITH_PERMISSIONS` and `OPTIONAL_AUTH` operation needs `access`.
Leaving it out is a compile error, so an endpoint added next year cannot skip the question.
`permission_only` is refused on `OPTIONAL_AUTH` and `WITH_PERMISSIONS([])`, which require no permission,
and `access` is refused on `UNAUTHORIZED`, which has no caller.
A service without `resources` needs no `access`, and its trait gets no extra items.

## Answering it

For the `task` resource the macro generates two types and adds two items to the service trait:

```rust,ignore
pub enum TaskServiceTaskAction { Read, Write }

pub struct TaskServiceTaskKey<'a> {
    pub user_id: &'a String,
    pub task_id: &'a String,
}

pub trait TaskServiceTrait {
    type Task: Send;

    async fn authorize_task(
        &self,
        user: &AuthenticatedUser,
        action: TaskServiceTaskAction,
        key: TaskServiceTaskKey<'_>,
    ) -> AccessResult<Self::Task>;

    // ... one method per endpoint
}
```

`authorize_task` is where the application's own rule goes.
It usually has to load the row to decide, so it returns what it loaded,
and the handler receives it as the argument after the caller:

```rust,ignore
#[async_trait::async_trait]
impl TaskServiceTrait for TaskServiceImpl {
    type Task = TaskRow;

    async fn authorize_task(
        &self,
        user: &AuthenticatedUser,
        action: TaskServiceTaskAction,
        key: TaskServiceTaskKey<'_>,
    ) -> AccessResult<TaskRow> {
        let task = self
            .tasks
            .find(key.user_id, key.task_id)
            .await
            .map_err(AccessError::internal)?
            .ok_or(AccessError::NotFound)?;

        match action {
            _ if task.owner == user.user_id => Ok(task),
            TaskServiceTaskAction::Read if task.shared_with(&user.user_id) => Ok(task),
            TaskServiceTaskAction::Write if task.shared_with(&user.user_id) => {
                Err(AccessError::Forbidden)
            }
            _ => Err(AccessError::NotFound),
        }
    }

    async fn get_users_by_user_id_tasks_by_task_id(
        &self,
        _user: &AuthenticatedUser,
        task: TaskRow,
        _user_id: String,
        _task_id: String,
    ) -> RestResult<Task> {
        Ok(RestResponse::ok(task.into()))
    }
}
```

The associated type has the name of the resource. Use `()` when there is nothing to pass on.
Neither item has a default, which is what makes a forgotten rule a compile error.
Name the actions in the `match` and an action added to the definition becomes one too.

A larger rule is easier to test as a function of plain values.
The [REST example](https://github.com/JedimEmO/rust-api-stack/tree/master/examples/rest-wasm-example)
keeps its rule in `policy.rs`, and `authorize_task_list` only calls it.

## What the client receives

The service answers with `Ok` or an `AccessError`:

| `AccessError` | Return it when | REST and files | JSON-RPC |
| --- | --- | --- | --- |
| `NotFound` | The resource is missing, or the caller may not know that it exists. | 404 | `-32005` |
| `Forbidden` | The caller may see the resource, but not do this to it. | 403 | `-32002` |
| `internal(cause)` | The question could not be answered, as when the database is down. | 500 | `-32603` |

A missing resource and a hidden one get the same response, byte for byte.
A `403` on somebody else's task confirms that the task exists, so prefer `NotFound` for strangers.
The time a check takes may still differ between the two.

A channel answers with HTTP while it opens, with the same 404, 403 and 500.
After that, a refused message gets a [refusal](macros/channel-service.md) and the channel stays open.

The cause of an internal error is logged on the server and never sent.
Each denial is logged with the operation, the resource, the action and the user ID, but not the key.

## Keys

Keys are matched by name. `task.read(task_id, user_id)` means the same as `task.read(user_id, task_id)`,
so two keys of the same type cannot be swapped by accident.
When the names differ, write the key first and its source second:

```rust,ignore
GET WITH_PERMISSIONS(["user"]) owners/{owner: String}/tasks/{id: String}() -> Task {
    access: task.read(user_id: owner, task_id: id),
},
```

What a source can be depends on the transport:

| Macro | Sources |
| --- | --- |
| `rest_service!` | Path and query parameters. |
| `file_service!` | Path parameters. |
| `jsonrpc_service!` | Fields of the request, such as `task.id`, or `self` for the whole request. |
| `channel_service!` | Path parameters. In a message also its fields, as `message.task_id`, or `message` for the whole payload. |

`self` is for a method that takes the ID directly:

```rust,ignore
WITH_PERMISSIONS(["user"]) get_note(NoteId) -> Note { access: note.read(id: self) },
```

A key and its source must have the same type.

## When the handler decides

A list has no single resource to ask about, so its handler filters what it returns.
`in_handler` says so where a reviewer can see it.

A REST body is not a source for keys, because the check runs before the body is read.
When the ID arrives in the body, the handler calls the same method itself:

```rust,ignore
async fn post_moves(&self, user: &AuthenticatedUser, request: MoveTask) -> RestResult<Task> {
    let key = TaskServiceTaskKey {
        user_id: &request.user_id,
        task_id: &request.task_id,
    };
    let task = self.authorize_task(user, TaskServiceTaskAction::Write, key).await?;
    // ...
}
```

`?` turns the `AccessError` into the response the generated check would have sent.
A channel handler is the exception: returning the error ends the channel.
Send the client a message of your own there when the channel should stay open.

## Anonymous callers

When an `OPTIONAL_AUTH` operation uses a resource, its method takes `caller: &Caller` in place of `user`,
for every operation on that resource:

```rust,ignore
async fn authorize_note(
    &self,
    caller: &Caller,
    action: NotesNoteAction,
    key: NotesNoteKey<'_>,
) -> AccessResult<NoteRow>;
```

The first such operation changes the signature, so a rule written for signed-in users stops compiling
and has to say what an anonymous caller may do.
A missing or invalid credential arrives as `Caller::Anonymous`.

## Where the check runs

The generated server authenticates the caller, checks the permissions, asks about the resource,
and only then calls the handler.
A REST body or an upload is not read before the caller is allowed to send it.
The usage and duration trackers do see a denied request;
the duration tracker reports it as failed.

A legacy version of an operation runs the same check as the current one.
Its request is migrated first, and the keys come from the migrated request, which is what the handler acts on.
A legacy REST route therefore reads its body before this check,
but not before the caller has passed authentication and the permission check.

The check answers for one moment.
When ownership can change while a request runs, repeat the condition in the write, such as `WHERE owner = $1`.

A [channel](macros/channel-service.md) stays open for long after that moment,
so the server repeats its check at an interval and closes the channel when the answer changes.

## Rows of another tenant

When rows belong to tenants, add `tenancy: required` to the service.
`authorize_task` then receives the tenant of the session,
and the server compares it with the row that comes back.
[Tenancy](tenancy.md) describes it.

## Reviewing the operations without a check

The generated API documents carry the check as `x-resource-access`, with the resource and the action.
They say nothing about `in_handler` and `permission_only`,
since a published document would otherwise point at the endpoints most worth probing.

The [permission manifest](permission-manifests.md#operations-without-a-resource-check) has all three.
A test can hold the list of unchecked operations, so that a new one has to be added where a reviewer sees it.
