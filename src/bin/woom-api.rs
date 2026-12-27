use woom::{api, outbox, runtime, version};

#[tokio::main]
async fn main() {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("woom-api {}", version::full_version());
        return;
    }
    let cfg = runtime::init("woom-api");
    let state = runtime::app_state(&cfg).await;
    outbox::spawn(state.clone(), false);
    let app = api::router(state);
    let bind_ip = std::env::var("WOOM_BIND_IP").ok();
    let address = runtime::listen_addr(bind_ip.as_deref(), &cfg.port)
        .unwrap_or_else(|error| panic!("{error}"));
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("failed to bind port");
    tracing::info!("=== woom-api started on {address} ===");
    axum::serve(listener, app).await.expect("server error");
}
