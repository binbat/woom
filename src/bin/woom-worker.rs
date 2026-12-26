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
    outbox::spawn(state.clone(), true);
    job_runner::spawn(state.clone());
    usage::spawn(state.clone());
    asr_keywords::spawn(state.clone());
    proxy::spawn_revocation_retry(state.clone());

    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                interval.tick().await;
                if let Err(error) = state.store.refresh().await {
                    tracing::error!("could not refresh shared state before sweep: {error}");
                    continue;
                }
                api::sweep(&state).await;
            }
        });
    }

    let health_state = state.clone();
    let app = Router::new()
        .route("/health/live", get(|| async { StatusCode::OK }))
        .route(
            "/health/ready",
            get(move || {
                let state = health_state.clone();
                async move {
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
    axum::serve(listener, app)
        .await
        .expect("worker server error");
}
