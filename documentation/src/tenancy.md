# Tenancy

Many services keep several customers in one database.
Every row belongs to a tenant, and every query has to say which one:

```sql
SELECT * FROM projects WHERE id = $1 AND tenant_id = $2
```

Leave out the second condition and the query still works.
It returns the right project to the right people, and it also returns it to every other customer who guesses the ID.
No test fails until somebody writes one that signs in as the wrong tenant.

A service can declare that it works inside a tenant.
The generated server then takes the tenant from the caller's session, never from the request,
and withholds a resource that belongs to another one.

Tenancy is opt-in.
A definition without the field generates a trait without tenants.

## Declaring it

Add `tenancy: required` to the service.
It works with all four macros, and next to [`resources`](resource-access.md):

```rust,ignore
rest_service!({
    service_name: TrackerService,
    base_path: "/api",
    tenancy: required,
    resources: {
        project(id: u32): [read, write],
    },
    endpoints: [
        GET WITH_PERMISSIONS(["projects:read"]) projects/{id: u32}() -> Project {
            access: project.read(id),
        },
        GET WITH_PERMISSIONS(["projects:read"]) projects() -> Vec<Project> {
            access: in_handler,
        },
        GET WITH_PERMISSIONS([]) tenants() -> Vec<String> {
            access: in_handler,
            tenant: none,
        },
    ]
});
```

Every operation with a caller then needs a session with a tenant.
A session without one is refused, with a 403 or `-32002`,
before the server reads a body, asks about a resource or runs a handler.

`tenant: none` exempts an operation, such as the list of tenants to choose from.
An `OPTIONAL_AUTH` operation must say it, because an anonymous caller has no tenant.
An exempt operation cannot name a resource in `access`, since a resource belongs to a tenant.
`UNAUTHORIZED` operations have no caller and take no `tenant` option.

`tenancy` does not need `resources`.
Without them the handlers still receive the tenant, and there is nothing for the server to compare.

## Implementing the service

Handlers and `authorize_<resource>` methods receive the tenant as an argument of its own, after the caller:

```rust,ignore
#[async_trait]
impl TrackerServiceTrait for Tracker {
    type Project = ProjectRow;

    async fn authorize_project(
        &self,
        user: &AuthenticatedUser,
        tenant: &TenantId,
        _action: TrackerServiceProjectAction,
        key: TrackerServiceProjectKey<'_>,
    ) -> AccessResult<ProjectRow> {
        self.projects
            .find(tenant, &user.user_id, *key.id)
            .await
            .map_err(AccessError::internal)?
            .ok_or(AccessError::NotFound)
    }

    async fn get_projects(
        &self,
        user: &AuthenticatedUser,
        tenant: &TenantId,
    ) -> RestResult<Vec<Project>> {
        // ...
    }

    // ...
}
```

`TenantId` has no `Deserialize`, so it cannot be a path parameter or part of a request body.
A tenant that a client typed never ends up where the session's tenant belongs.

The resource type has to say which tenant its row was stored under:

```rust,ignore
impl TenantOwned for ProjectRow {
    fn tenant_id(&self) -> Cow<'_, str> {
        self.tenant_id.as_str().into()
    }
}
```

Return the column, not the tenant you were called with.
The server compares this with the session after `authorize_project` returns.
When they differ, the client gets the same 404 as for a missing project, and the server logs an error,
because the query behind it does not filter on the tenant.

## One query per request

The membership, the tenant and the resource can be answered together:

```sql
SELECT p.* FROM projects p
JOIN members m ON m.tenant_id = p.tenant_id AND m.user_id = $2
WHERE p.tenant_id = $1 AND p.id = $3
```

No row means a missing project, a foreign one, or a caller who is not a member any more.
All three are `NotFound`.
The handler receives the row, so the request costs one read.

Leave out the join when it is enough that a removed member is out when their sessions end;
[Removing a member](#removing-a-member) covers that.

## The tenant in the session

The tenant is part of the token.
A user who belongs to two tenants holds a token for one of them at a time,
so a mistake in a handler cannot mix the two.

`ras-identity-session` issues these tokens.
It asks your store what a user may do in a tenant, through the `TenantPermissions` trait:

```rust,ignore
#[async_trait]
impl TenantPermissions for Members {
    /// `None` when the user is not a member, or the tenant does not exist.
    async fn tenant_permissions(
        &self,
        user_id: &str,
        tenant: &str,
    ) -> IdentityResult<Option<Vec<String>>> {
        // ...
    }
}

let sessions = SessionService::new(config)?.with_tenant_permissions(Arc::new(members));
```

Signing in gives a session without a tenant.
The client then picks one, and `switch_tenant` exchanges the token:

```rust,ignore
let token = sessions.switch_tenant(&token, "acme").await?;
```

The new session carries the permissions the user has in `acme` and none of the old ones.
It replaces the old session and expires when that one would have,
so switching back and forth does not prolong a sign-in.
A user who works in two tenants at the same time signs in twice.

The endpoint that calls `switch_tenant` decides how far a stolen token reaches.
Whoever holds a user's token can call it as well, and enter every tenant that user belongs to.
Ask for the password again there, or refuse a session that already has a tenant, when that is too far.

With another token issuer, set the field in your own `AuthProvider`:
`AuthenticatedUser::new(user_id).with_tenant(TenantId::new(claim)?)`.
`TenantId::new` refuses an empty string, which would match every row whose tenant was never filled in.

## Permissions stay in their tenant

An `admin` of one customer is not an administrator of your platform,
but both hold a permission called `admin`.
The generated server therefore refuses a session with a tenant
on every operation that requires a permission and is not limited to a tenant.
That covers operations with `tenant: none`, and all operations of a service without `tenancy`.

`WITH_PERMISSIONS([])` and `OPTIONAL_AUTH` operations require no permission, so those accept any session.
A handler there that reads `user.permissions` itself has to look at `user.tenant` as well.

## Reads the server cannot check

The server sees the one resource an operation names.
It does not see what a handler loads by itself, such as the rows of a list.
Filter on `tenant` in the query, and use `confirm_tenant` when you want the same safety net:

```rust,ignore
let projects = self.projects.list(tenant).await.map_err(AccessError::internal)?;
let projects = projects
    .into_iter()
    .map(|project| confirm_tenant(project, tenant))
    .collect::<AccessResult<Vec<_>>>()?;
```

The same goes for a handler that calls `authorize_project` itself, and for the condition of an `UPDATE` or `DELETE`.
A store trait whose methods all take a `&TenantId` leaves no query to write without one.

## Removing a member

Permissions are copied into the token and not reloaded.
After removing a member or taking a permission away, end their sessions in that tenant:

```rust,ignore
members.remove(tenant, user_id).await?;
sessions.end_tenant_sessions(user_id, tenant.as_str()).await;
```

Change the membership first.
A switch that is under way at that moment looks the membership up again, so it cannot slip through.

This reaches the sessions that one `SessionService` keeps in memory.
A service that verifies tokens [through a JWKS](asymmetric-sessions.md) accepts the token until it expires.
Give those tokens a short `jwt_ttl`, or join the membership into the query as above.

## WebSockets

A server keeps the connections of all tenants in one `ConnectionManager`,
and a broadcast is a query without a `WHERE` just as easily.
In a service with `tenancy: required`, every method and callback receives a manager limited to its connection's tenant.
Connections of other tenants do not exist there: a lookup does not find them and a broadcast does not reach them.

Topics are kept apart too.
`room:1` of one tenant is not `room:1` of another, although both clients use that name.
`authorize_subscribe` receives the user and the tenant, and is only asked for a session that has one:

```rust,ignore
async fn authorize_subscribe(
    &self,
    _client_id: ConnectionId,
    _connection_manager: &dyn ConnectionManager,
    user: &AuthenticatedUser,
    tenant: &TenantId,
    topic: &str,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    // ...
}
```

Code outside a handler, such as a background job, builds the same view around the server's manager:

```rust,ignore
let connections = TenantConnectionManager::new(manager.as_ref(), Some(&tenant));
connections.broadcast_to_topic("room:1", message).await?;
```

A broadcast to a topic on the server's own manager reaches nobody in such a service.
`broadcast_to_permission` on it leaves out every session with a tenant.
`broadcast_to_authenticated` on it reaches all tenants, and so do the handler's `get_client` and `get_all_clients`.

A connection whose token turns out to belong to another tenant on re-validation is closed.

## Reviewing the exemptions

OpenAPI and OpenRPC documents mark an operation that needs a tenant with `x-tenant-required: true`.
They do not point out the exemptions.

The [permission manifest](permission-manifests.md) lists those,
so a test can hold the ones you reviewed:

```rust,ignore
let exempt: Vec<_> = manifest
    .tenant_exempt_operations()
    .map(|(_, operation)| operation.operation_name.as_str())
    .collect();

assert_eq!(exempt, ["get_tenants", "post_tenants_by_name_session"]);
```

The [multi-tenant example](https://github.com/JedimEmO/rust-api-stack/tree/master/examples/multi-tenant)
is a complete service.
Its tests try to get from one tenant into the other on every route,
and fail when a route is added that they do not try.
