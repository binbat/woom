use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{http::StatusCode, routing::get, Router};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{self, AppState},
    asr_keywords, config, events, job_runner, outbox, proxy,
    store::Store,
    usage,
};

pub fn init(service: &str, cfg: &woom_config::Config, verbose: u8) {
    let level = woom_config::log_level(&cfg.log.level, verbose);
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                format!("woom={level},woom_ai={level},woom_caption_worker={level},client_log=info,tower_http=info")
                    .into()
            }),
        )
        .init();
    tracing::info!(
        service,
        version = crate::version::VERSION,
        commit = crate::version::COMMIT_HASH,
        "starting service"
    );
    tracing::info!("{cfg:?}");
}

pub async fn app_state(cfg: &config::Config, instance_id: Option<String>) -> AppState {
    let store = Arc::new(
        Store::connect(&cfg.database_url)
            .await
            .unwrap_or_else(|error| panic!("failed to connect to PostgreSQL: {error}")),
    );
    let mut local = cfg.clone();
    local.usage_database = ":memory:".into();
    let mut state = AppState::new_with_instance(store, events::new_bus(), local, instance_id);
    state.usage = woom_usage::Journal::connect_postgres(&cfg.database_url)
        .await
        .unwrap_or_else(|error| panic!("failed to initialize PostgreSQL usage journal: {error}"));
    state
}

pub async fn serve_api(unified: woom_config::Config, shutdown: CancellationToken) -> Result<()> {
    let listen = unified.api.listen;
    let instance_id = Some(unified.api.instance_id.clone());
    let cfg = config::Config::from_unified(unified)?;
    let state = app_state(&cfg, instance_id).await;
    outbox::spawn(state.clone(), false);
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("could not bind woom-api to {listen}"))?;
    tracing::info!(address = %listener.local_addr()?, "woom-api ready");
    axum::serve(listener, api::router(state))
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        .context("woom-api server error")
}

pub async fn serve_worker(unified: woom_config::Config, shutdown: CancellationToken) -> Result<()> {
    let listen = unified.worker.listen;
    let instance_id = Some(unified.api.instance_id.clone());
    let cfg = config::Config::from_unified(unified)?;
    let state = app_state(&cfg, instance_id).await;
    let mut tasks = Vec::new();
    tasks.extend(outbox::spawn(state.clone(), true));
    tasks.extend(job_runner::spawn(state.clone()));
    tasks.push(usage::spawn(state.clone()));
    tasks.push(asr_keywords::spawn(state.clone()));
    tasks.push(proxy::spawn_revocation_retry(state.clone()));
    tasks.push({
        let state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            loop {
                interval.tick().await;
                if state.is_draining() {
                    break;
                }
                if let Err(error) = state.store.refresh().await {
                    tracing::error!("could not refresh shared state before sweep: {error}");
                    continue;
                }
                api::sweep(&state).await;
            }
        })
    });

    let health_state = state.clone();
    let app = Router::new()
        .route("/health/live", get(|| async { StatusCode::OK }))
        .route(
            "/health/ready",
            get(move || {
                let state = health_state.clone();
                async move {
                    if state.is_draining() {
                        return StatusCode::SERVICE_UNAVAILABLE;
                    }
                    match state.store.refresh().await {
                        Ok(()) => StatusCode::OK,
                        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("could not bind woom-worker to {listen}"))?;
    tracing::info!(address = %listener.local_addr()?, "woom-worker ready");
    let shutdown_state = state.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown.cancelled().await;
            shutdown_state.begin_drain();
        })
        .await
        .context("woom-worker server error")?;

    if tokio::time::timeout(
        Duration::from_secs(30),
        futures_util::future::join_all(tasks.iter_mut()),
    )
    .await
    .is_err()
    {
        tracing::warn!("worker drain deadline exceeded; aborting remaining tasks");
        for task in tasks {
            task.abort();
        }
    }
    Ok(())
}

pub fn shutdown_token() -> CancellationToken {
    let token = CancellationToken::new();
    let trigger = token.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        trigger.cancel();
    });
    token
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
