use axum::{http::StatusCode, routing::get, Router};
use woom::{api, asr_keywords, job_runner, outbox, proxy, runtime, usage, version};

#[tokio::main]
async fn main() {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("woom-worker {}", version::full_version());
        return;
    }
    let cfg = runtime::init("woom-worker");
    let state = runtime::app_state(&cfg).await;
    let mut tasks = Vec::new();
    tasks.extend(outbox::spawn(state.clone(), true));
    tasks.extend(job_runner::spawn(state.clone()));
    tasks.push(usage::spawn(state.clone()));
    tasks.push(asr_keywords::spawn(state.clone()));
    tasks.push(proxy::spawn_revocation_retry(state.clone()));

    tasks.push({
        let state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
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
    let port = std::env::var("WOOM_WORKER_PORT").unwrap_or_else(|_| "4002".into());
    let bind_ip = std::env::var("WOOM_BIND_IP").ok();
    let address =
        runtime::listen_addr(bind_ip.as_deref(), &port).unwrap_or_else(|error| panic!("{error}"));
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("failed to bind worker health port");
    tracing::info!("=== woom-worker started on {address} ===");
    let shutdown_state = state.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            shutdown_state.begin_drain();
        })
        .await
        .expect("worker server error");

    if tokio::time::timeout(
        std::time::Duration::from_secs(30),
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
