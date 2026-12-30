use multi_tenant_example::{app, memory::MemoryStore};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    // A new key on every start, so tokens do not outlive the process.
    let signing_key = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
    let app = app(Arc::new(MemoryStore::demo()), signing_key).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    println!("Listening on http://{}/api", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
