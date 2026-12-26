mod api;
mod asr_keywords;
mod auth;
mod cable;
mod caption_ai;
mod cluster;
mod config;
mod events;
mod helper;
mod log;
mod model;
mod proxy;
mod recorder;
mod recording_audio;
mod spa;
mod store;
mod transcription;
mod usage;
mod version;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use api::AppState;
use config::Config;
use store::Store;

fn listen_addr(bind_ip: Option<&str>, port: &str) -> Result<SocketAddr, String> {
    let raw_ip = bind_ip
        .filter(|value| !value.is_empty())
        .unwrap_or("0.0.0.0");
    let ip: IpAddr = raw_ip
        .parse()
        .map_err(|error| format!("WOOM_BIND_IP must be an IP address: {error}"))?;
    let port: u16 = port
        .parse()
        .map_err(|error| format!("PORT must be a valid TCP port: {error}"))?;
    Ok(SocketAddr::new(ip, port))
}

#[tokio::main]
async fn main() {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("woom {}", version::full_version());
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "woom=info,client_log=info,tower_http=info".into()),
        )
        .init();
    tracing::info!(
        version = version::VERSION,
        commit = version::COMMIT_HASH,
        "starting woom"
    );

    let cfg = Config::from_env().unwrap_or_else(|error| panic!("invalid configuration: {error}"));
    tracing::info!("{cfg:?}");

    let store = Arc::new(
        Store::open(&cfg.data_file)
            .await
            .unwrap_or_else(|error| panic!("failed to open data file: {error}")),
    );
    let state = AppState::new(store, events::new_bus(), cfg.clone());
    usage::spawn(state.clone());
    asr_keywords::spawn(state.clone());
    proxy::spawn_revocation_retry(state.clone());

    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                interval.tick().await;
                api::sweep(&state).await;
            }
        });
    }

    let app = api::router(state);
    let bind_ip = std::env::var("WOOM_BIND_IP").ok();
    let address =
        listen_addr(bind_ip.as_deref(), &cfg.port).unwrap_or_else(|error| panic!("{error}"));
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("failed to bind port");
    tracing::info!("=== started on {address} ===");
    axum::serve(listener, app).await.expect("server error");
}

#[cfg(test)]
mod tests {
    use super::listen_addr;

    #[test]
    fn listen_addr_defaults_and_validates() {
        assert_eq!(
            listen_addr(None, "4000").unwrap().to_string(),
            "0.0.0.0:4000"
        );
        assert_eq!(
            listen_addr(Some(""), "4000").unwrap().to_string(),
            "0.0.0.0:4000"
        );
        assert_eq!(
            listen_addr(Some("127.0.0.1"), "4000").unwrap().to_string(),
            "127.0.0.1:4000"
        );
        assert_eq!(
            listen_addr(Some("::1"), "4000").unwrap().to_string(),
            "[::1]:4000"
        );
        assert!(listen_addr(Some("not-an-ip"), "4000").is_err());
        assert!(listen_addr(Some("127.0.0.1"), "99999").is_err());
    }
}
