use anyhow::Context;
use multi_instance_example::app;
use ras_channel_core::Shutdown;
use std::{env::var, time::Duration};
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    let database_url = var("DATABASE_URL").context("DATABASE_URL is not set")?;
    let signing_key = var("SESSION_KEY").context("SESSION_KEY is not set")?;
    let address = var("LISTEN").unwrap_or_else(|_| "127.0.0.1:3000".to_string());

    let shutdown = Shutdown::new();
    let app = app(&database_url, signing_key, shutdown.clone()).await?;

    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("http://{}/api", listener.local_addr()?);

    let mut terminate = signal(SignalKind::terminate())?;
    let stop = async move {
        terminate.recv().await;
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(stop)
        .await?;
    shutdown.close_channels(Duration::from_secs(3)).await;
    Ok(())
}
