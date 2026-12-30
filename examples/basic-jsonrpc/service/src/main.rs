use axum::Router;
use basic_jsonrpc_api::{
    CreateTaskRequest, DashboardStats, MyServiceBuilder, MyServiceTrait, SignInRequest,
    SignInResponse, Task, TaskListResponse, TaskPriority, UpdateProfileRequest, UpdateTaskRequest,
    UserProfile,
};
use jiff::Timestamp;
use ras_jsonrpc_core::{AuthFuture, AuthProvider, AuthenticatedUser, PublicRpcError};
use ras_observability_core::{MethodDurationTracker, RequestContext, UsageTracker};
use ras_observability_otel::OtelSetupBuilder;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use tracing::info;
use uuid::Uuid;

// Example auth provider
pub struct MyAuthProvider;

impl AuthProvider for MyAuthProvider {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            // Simple example - in real implementation, validate JWT
            if token == "valid_token" {
                let mut permissions = HashSet::new();
                permissions.insert("user".to_string());

                Ok(AuthenticatedUser::new("user123").with_permissions(permissions))
            } else if token == "admin_token" {
                let mut permissions = HashSet::new();
                permissions.insert("user".to_string());
                permissions.insert("admin".to_string());

                Ok(AuthenticatedUser::new("admin123").with_permissions(permissions))
            } else {
                Err(ras_jsonrpc_core::AuthError::InvalidToken)
            }
        })
    }
}

/// The tasks of each user, by user ID and task ID. Nobody sees those of another user.
#[derive(Clone)]
struct TaskStorage {
    tasks: Arc<Mutex<HashMap<String, HashMap<String, Task>>>>,
}

impl TaskStorage {
    fn new() -> Self {
        Self {
            tasks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns `None` when a task with the same title exists.
    fn create_task(&self, user: &str, req: CreateTaskRequest) -> Option<Task> {
        let mut tasks = self.tasks.lock().unwrap();
        let tasks = tasks.entry(user.to_string()).or_default();
        if tasks.values().any(|task| task.title == req.title) {
            return None;
        }
        let task = Task {
            id: Uuid::new_v4().to_string(),
            title: req.title,
            description: req.description,
            completed: false,
            priority: req.priority,
            created_at: Timestamp::now().to_string(),
            updated_at: Timestamp::now().to_string(),
        };

        tasks.insert(task.id.clone(), task.clone());
        Some(task)
    }

    fn update_task(&self, user: &str, req: UpdateTaskRequest) -> Option<Task> {
        let mut tasks = self.tasks.lock().unwrap();

        tasks.get_mut(user)?.get_mut(&req.id).map(|task| {
            if let Some(title) = req.title {
                task.title = title;
            }
            if let Some(description) = req.description {
                task.description = description;
            }
            if let Some(completed) = req.completed {
                task.completed = completed;
            }
            if let Some(priority) = req.priority {
                task.priority = priority;
            }
            task.updated_at = Timestamp::now().to_string();
            task.clone()
        })
    }

    fn delete_task(&self, user: &str, id: String) -> bool {
        let mut tasks = self.tasks.lock().unwrap();
        tasks
            .get_mut(user)
            .is_some_and(|tasks| tasks.remove(&id).is_some())
    }

    fn get_task(&self, user: &str, id: String) -> Option<Task> {
        self.tasks.lock().unwrap().get(user)?.get(&id).cloned()
    }

    fn list_tasks(&self, user: &str) -> TaskListResponse {
        let tasks = self.tasks.lock().unwrap();
        let tasks = tasks.get(user).into_iter().flat_map(HashMap::values);
        let task_vec: Vec<Task> = tasks.cloned().collect();
        let total = task_vec.len();

        TaskListResponse {
            tasks: task_vec,
            total,
        }
    }

    fn get_stats(&self, user: &str) -> DashboardStats {
        let tasks = self.tasks.lock().unwrap();
        let tasks: Vec<&Task> = tasks
            .get(user)
            .into_iter()
            .flat_map(HashMap::values)
            .collect();
        let total_tasks = tasks.len();
        let completed_tasks = tasks.iter().filter(|t| t.completed).count();
        let pending_tasks = total_tasks - completed_tasks;
        let high_priority_tasks = tasks
            .iter()
            .filter(|t| matches!(t.priority, TaskPriority::High))
            .count();

        DashboardStats {
            total_tasks,
            completed_tasks,
            pending_tasks,
            high_priority_tasks,
        }
    }
}

struct MyServiceImpl {
    storage: Arc<TaskStorage>,
}

impl MyServiceTrait for MyServiceImpl {
    async fn sign_in(
        &self,
        request: SignInRequest,
    ) -> Result<SignInResponse, Box<dyn std::error::Error + Send + Sync>> {
        match request {
            SignInRequest::WithCredentials { username, password } => {
                if username == "admin" && password == "secret" {
                    Ok(SignInResponse::Success {
                        jwt: "admin_token".to_string(),
                    })
                } else if username == "user" && password == "password" {
                    Ok(SignInResponse::Success {
                        jwt: "valid_token".to_string(),
                    })
                } else {
                    Ok(SignInResponse::Failure {
                        msg: "Invalid credentials".to_string(),
                    })
                }
            }
        }
    }

    async fn sign_out(
        &self,
        user: &AuthenticatedUser,
        _request: (),
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        info!("User {} signed out", user.user_id);
        Ok(())
    }

    async fn delete_everything(
        &self,
        user: &AuthenticatedUser,
        _request: (),
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        tracing::warn!("Admin {} is deleting everything!", user.user_id);
        Ok(())
    }

    async fn list_tasks(
        &self,
        user: &AuthenticatedUser,
        _request: (),
    ) -> Result<TaskListResponse, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.storage.list_tasks(&user.user_id))
    }

    async fn create_task(
        &self,
        user: &AuthenticatedUser,
        request: CreateTaskRequest,
    ) -> Result<Task, Box<dyn std::error::Error + Send + Sync>> {
        self.storage
            .create_task(&user.user_id, request)
            .ok_or_else(|| {
                // A public error reaches the client with its code and message.
                Box::new(PublicRpcError::new(
                    1001,
                    "A task with this title already exists",
                )) as Box<dyn std::error::Error + Send + Sync>
            })
    }

    async fn update_task(
        &self,
        user: &AuthenticatedUser,
        request: UpdateTaskRequest,
    ) -> Result<Task, Box<dyn std::error::Error + Send + Sync>> {
        self.storage
            .update_task(&user.user_id, request)
            .ok_or_else(|| {
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Task not found",
                )) as Box<dyn std::error::Error + Send + Sync>
            })
    }

    async fn delete_task(
        &self,
        user: &AuthenticatedUser,
        id: String,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.storage.delete_task(&user.user_id, id))
    }

    async fn get_task(
        &self,
        user: &AuthenticatedUser,
        id: String,
    ) -> Result<Option<Task>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.storage.get_task(&user.user_id, id))
    }

    async fn get_profile(
        &self,
        user: &AuthenticatedUser,
        _request: (),
    ) -> Result<UserProfile, Box<dyn std::error::Error + Send + Sync>> {
        Ok(UserProfile {
            username: if user.user_id == "admin123" {
                "admin"
            } else {
                "user"
            }
            .to_string(),
            email: format!("{}@example.com", user.user_id),
            permissions: user.permissions.iter().cloned().collect(),
            created_at: "2024-01-01T00:00:00Z".to_string(),
        })
    }

    async fn update_profile(
        &self,
        user: &AuthenticatedUser,
        request: UpdateProfileRequest,
    ) -> Result<UserProfile, Box<dyn std::error::Error + Send + Sync>> {
        Ok(UserProfile {
            username: if user.user_id == "admin123" {
                "admin"
            } else {
                "user"
            }
            .to_string(),
            email: request
                .email
                .unwrap_or_else(|| format!("{}@example.com", user.user_id)),
            permissions: user.permissions.iter().cloned().collect(),
            created_at: "2024-01-01T00:00:00Z".to_string(),
        })
    }

    async fn get_dashboard_stats(
        &self,
        user: &AuthenticatedUser,
        _request: (),
    ) -> Result<DashboardStats, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.storage.get_stats(&user.user_id))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    // Initialize observability with the new crates
    info!("Initializing OpenTelemetry with unified observability...");
    let otel = OtelSetupBuilder::new("basic-jsonrpc-service")
        .build()
        .map_err(|e| anyhow::anyhow!("Failed to set up OpenTelemetry: {e}"))?;

    // Note about OTLP: For OTLP export, you would typically run this service
    // alongside an OpenTelemetry Collector that scrapes the /metrics endpoint
    // and forwards to your OTLP backend
    let otlp_note = std::env::var("OTLP_ENDPOINT")
        .map(|endpoint| format!("Configure your OpenTelemetry Collector to scrape metrics from http://localhost:3000/metrics and forward to {}", endpoint))
        .unwrap_or_else(|_| "To use OTLP, run an OpenTelemetry Collector that scrapes http://localhost:3000/metrics".to_string());

    // Initialize task storage
    let task_storage = Arc::new(TaskStorage::new());

    let rpc_router = MyServiceBuilder::new(MyServiceImpl {
        storage: task_storage.clone(),
    })
    .base_url("/rpc")
    .with_usage_tracker({
        let usage_tracker = otel.usage_tracker();
        move |headers, user, payload| {
            let method = payload.method.clone();
            let context = RequestContext::jsonrpc(method);
            let usage_tracker = usage_tracker.clone();
            let headers_clone = headers.clone();
            let user_clone = user.cloned();

            async move {
                // Log the request
                match &user_clone {
                    Some(u) => {
                        info!(
                            "RPC call: method={}, user={}, permissions={:?}",
                            context.method, u.user_id, u.permissions,
                        );
                    }
                    None => {
                        info!("RPC call: method={}, user=anonymous", context.method,);
                    }
                }

                // Track the request
                usage_tracker
                    .track_request(&headers_clone, user_clone.as_ref(), &context)
                    .await;
            }
        }
    })
    .with_method_duration_tracker({
        let duration_tracker = otel.method_duration_tracker();
        move |method: &str,
              user: Option<&ras_jsonrpc_core::AuthenticatedUser>,
              duration: std::time::Duration,
              success: bool| {
            let context = RequestContext::jsonrpc(method.to_string());
            let duration_tracker = duration_tracker.clone();
            let user_clone = user.cloned();

            async move {
                duration_tracker
                    .track_duration(&context, user_clone.as_ref(), duration, success)
                    .await;
            }
        }
    })
    .auth_provider(MyAuthProvider)
    .build()
    .map_err(|e| anyhow::anyhow!("Failed to build JSON-RPC router: {e}"))?;

    // Create the main app with metrics endpoint
    let app = Router::new().merge(rpc_router).merge(otel.metrics_router());

    println!("Basic JSON-RPC Service");
    println!("===================");
    println!();
    println!("JSON-RPC endpoint: http://localhost:3000/rpc");
    println!("API Explorer: http://localhost:3000/rpc/explorer");
    println!("OpenRPC spec: http://localhost:3000/rpc/explorer/openrpc.json");
    println!();
    println!("Test credentials:");
    println!("  Admin: username='admin', password='secret'");
    println!("  User:  username='user', password='password'");
    println!();
    println!("Metrics available at: http://localhost:3000/metrics");
    println!();
    println!("{}", otlp_note);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> MyServiceImpl {
        MyServiceImpl {
            storage: Arc::new(TaskStorage::new()),
        }
    }

    fn auth_user(user_id: &str, permissions: &[&str]) -> AuthenticatedUser {
        AuthenticatedUser::new(user_id).with_permissions(
            permissions
                .iter()
                .map(|permission| (*permission).to_string()),
        )
    }

    #[tokio::test]
    async fn auth_provider_maps_user_and_admin_tokens() {
        let provider = MyAuthProvider;

        let user = provider
            .authenticate("valid_token".to_string())
            .await
            .expect("valid user token");
        assert_eq!(user.user_id, "user123");
        assert!(user.permissions.contains("user"));
        assert!(!user.permissions.contains("admin"));

        let admin = provider
            .authenticate("admin_token".to_string())
            .await
            .expect("valid admin token");
        assert_eq!(admin.user_id, "admin123");
        assert!(admin.permissions.contains("user"));
        assert!(admin.permissions.contains("admin"));
    }

    #[tokio::test]
    async fn auth_provider_rejects_unknown_tokens() {
        let provider = MyAuthProvider;

        let error = provider
            .authenticate("bad_token".to_string())
            .await
            .expect_err("unknown token should be rejected");

        assert!(matches!(error, ras_jsonrpc_core::AuthError::InvalidToken));
    }

    #[tokio::test]
    async fn sign_in_returns_documented_demo_tokens() {
        let service = service();

        let admin = service
            .sign_in(SignInRequest::WithCredentials {
                username: "admin".to_string(),
                password: "secret".to_string(),
            })
            .await
            .expect("admin sign in");
        assert!(matches!(
            admin,
            SignInResponse::Success { ref jwt } if jwt == "admin_token"
        ));

        let user = service
            .sign_in(SignInRequest::WithCredentials {
                username: "user".to_string(),
                password: "password".to_string(),
            })
            .await
            .expect("user sign in");
        assert!(matches!(
            user,
            SignInResponse::Success { ref jwt } if jwt == "valid_token"
        ));

        let failure = service
            .sign_in(SignInRequest::WithCredentials {
                username: "user".to_string(),
                password: "wrong".to_string(),
            })
            .await
            .expect("failed sign in response");
        assert!(matches!(
            failure,
            SignInResponse::Failure { ref msg } if msg == "Invalid credentials"
        ));
    }

    #[tokio::test]
    async fn duplicate_title_is_the_documented_public_error() {
        let service = service();
        let user = auth_user("user123", &["user"]);
        let request = || CreateTaskRequest {
            title: "Ship the example".to_string(),
            description: String::new(),
            priority: TaskPriority::Low,
        };

        service
            .create_task(&user, request())
            .await
            .expect("first create");
        let error = service
            .create_task(&user, request())
            .await
            .expect_err("duplicate title");
        let public = error
            .downcast_ref::<PublicRpcError>()
            .expect("a public error");
        assert_eq!(public.code, 1001);
        assert_eq!(public.message, "A task with this title already exists");
    }

    #[tokio::test]
    async fn task_lifecycle_updates_dashboard_stats() {
        let service = service();
        let user = auth_user("user123", &["user"]);

        let high = service
            .create_task(
                &user,
                CreateTaskRequest {
                    title: "Write docs".to_string(),
                    description: "Document the JSON-RPC example".to_string(),
                    priority: TaskPriority::High,
                },
            )
            .await
            .expect("create high priority task");
        let low = service
            .create_task(
                &user,
                CreateTaskRequest {
                    title: "Tidy examples".to_string(),
                    description: "Remove misleading snippets".to_string(),
                    priority: TaskPriority::Low,
                },
            )
            .await
            .expect("create low priority task");

        let updated = service
            .update_task(
                &user,
                UpdateTaskRequest {
                    id: high.id.clone(),
                    title: Some("Write verified docs".to_string()),
                    description: None,
                    completed: Some(true),
                    priority: Some(TaskPriority::Medium),
                },
            )
            .await
            .expect("update task");
        assert_eq!(updated.title, "Write verified docs");
        assert!(updated.completed);
        assert!(matches!(updated.priority, TaskPriority::Medium));

        let stats = service
            .get_dashboard_stats(&user, ())
            .await
            .expect("dashboard stats");
        assert_eq!(stats.total_tasks, 2);
        assert_eq!(stats.completed_tasks, 1);
        assert_eq!(stats.pending_tasks, 1);
        assert_eq!(stats.high_priority_tasks, 0);

        let list = service.list_tasks(&user, ()).await.expect("list tasks");
        assert_eq!(list.total, 2);

        assert!(
            service
                .delete_task(&user, low.id)
                .await
                .expect("delete task")
        );
        let after_delete = service
            .get_dashboard_stats(&user, ())
            .await
            .expect("stats after delete");
        assert_eq!(after_delete.total_tasks, 1);
    }

    #[tokio::test]
    async fn nobody_reaches_the_tasks_of_another_user() {
        let service = service();
        let [alice, bob] = ["alice", "bob"].map(|name| auth_user(name, &["user"]));
        let request = CreateTaskRequest {
            title: "Private".to_string(),
            description: String::new(),
            priority: TaskPriority::High,
        };
        let task = service.create_task(&alice, request.clone()).await.unwrap();

        assert_eq!(service.list_tasks(&bob, ()).await.unwrap().total, 0);
        let stats = service.get_dashboard_stats(&bob, ()).await.unwrap();
        assert_eq!(stats.total_tasks, 0);
        let update = UpdateTaskRequest {
            id: task.id.clone(),
            title: Some("Taken".to_string()),
            description: None,
            completed: None,
            priority: None,
        };
        assert!(service.update_task(&bob, update).await.is_err());
        assert!(!service.delete_task(&bob, task.id.clone()).await.unwrap());
        assert!(
            service
                .get_task(&bob, task.id.clone())
                .await
                .unwrap()
                .is_none()
        );
        // Not even that Alice has a task with this title.
        service.create_task(&bob, request).await.unwrap();

        let kept = service.get_task(&alice, task.id).await.unwrap().unwrap();
        assert_eq!(kept.title, "Private");
    }

    #[tokio::test]
    async fn updating_missing_task_returns_not_found_error() {
        let service = service();
        let user = auth_user("user123", &["user"]);

        let error = service
            .update_task(
                &user,
                UpdateTaskRequest {
                    id: "missing".to_string(),
                    title: Some("Missing".to_string()),
                    description: None,
                    completed: None,
                    priority: None,
                },
            )
            .await
            .expect_err("missing task should be rejected");

        assert_eq!(error.to_string(), "Task not found");
    }

    #[tokio::test]
    async fn missing_task_lookup_and_delete_are_non_error_absences() {
        let service = service();
        let user = auth_user("user123", &["user"]);

        let task = service
            .get_task(&user, "missing".to_string())
            .await
            .expect("missing get should be a successful absence");
        assert!(task.is_none());

        let deleted = service
            .delete_task(&user, "missing".to_string())
            .await
            .expect("missing delete should report false");
        assert!(!deleted);
    }

    #[tokio::test]
    async fn profile_methods_use_authenticated_user_and_requested_email() {
        let service = service();
        let admin = auth_user("admin123", &["admin", "user"]);

        let profile = service
            .get_profile(&admin, ())
            .await
            .expect("profile response");
        assert_eq!(profile.username, "admin");
        assert_eq!(profile.email, "admin123@example.com");
        assert!(profile.permissions.contains(&"admin".to_string()));

        let updated = service
            .update_profile(
                &admin,
                UpdateProfileRequest {
                    email: Some("admin@example.test".to_string()),
                },
            )
            .await
            .expect("profile update");
        assert_eq!(updated.email, "admin@example.test");
    }
}
