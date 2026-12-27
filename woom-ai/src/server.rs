use std::net::SocketAddr;

use anyhow::{Context, Result};
use axum::Router;
use tokio_util::sync::CancellationToken;

pub async fn serve(unified: woom_config::Config, shutdown: CancellationToken) -> Result<()> {
    let database_url = unified.database.url;
    anyhow::ensure!(
        !database_url.trim().is_empty(),
        "database.url is required for woom-ai"
    );
    let listen = unified.ai.listen;
    let token = unified.ai.token.clone();
    let mut config = crate::Config::from_unified(unified.ai)?;
    tracing::info!(
        text = config.text_enabled(),
        transcription = config.transcription_enabled(),
        "AI provider capabilities configured"
    );
    config.vocabulary_file = None;
    config.usage_database = Some(":memory:".into());
    let mut engine = crate::Engine::new(config);
    engine
        .init_database(&database_url)
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    if let Some(meter) = &engine.usage {
        let mut meter = meter.as_ref().clone();
        meter.journal = woom_usage::Journal::connect_postgres(&database_url).await?;
        engine.usage = Some(std::sync::Arc::new(meter));
    }
    let app = crate::router(engine, token)?;
    serve_router(app, listen, shutdown).await
}

pub async fn serve_router(
    app: Router,
    listen: SocketAddr,
    shutdown: CancellationToken,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("could not bind woom-ai to {listen}"))?;
    tracing::info!(address = %listener.local_addr()?, "woom-ai ready");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        .context("serve woom-ai")
}
