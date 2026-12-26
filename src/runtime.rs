use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use crate::{api::AppState, config::Config, events, store::Store};

pub fn init(service: &str) -> Config {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "woom=info,client_log=info,tower_http=info".into()),
        )
        .init();
    tracing::info!(
        service,
        version = crate::version::VERSION,
        commit = crate::version::COMMIT_HASH,
        "starting service"
    );
    let mut cfg =
        Config::from_env().unwrap_or_else(|error| panic!("invalid configuration: {error}"));
    if cfg.ai_url.is_none() {
        cfg.ai_url = Some("http://localhost:6005".into());
    }
    if cfg.ai_token.is_none() {
        panic!("WOOM_AI_GATEWAY_TOKEN must be configured for woom-api and woom-worker");
    }
    tracing::info!("{cfg:?}");
    cfg
}

pub fn listen_addr(bind_ip: Option<&str>, port: &str) -> Result<SocketAddr, String> {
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

pub async fn app_state(cfg: &Config) -> AppState {
    let store = Arc::new(
        Store::connect(&cfg.database_url)
            .await
            .unwrap_or_else(|error| panic!("failed to connect to PostgreSQL: {error}")),
    );
    let mut local = cfg.clone();
    local.usage_database = ":memory:".into();
    let mut state = AppState::new(store, events::new_bus(), local);
    state.usage = woom_usage::Journal::connect_postgres(&cfg.database_url)
        .await
        .unwrap_or_else(|error| panic!("failed to initialize PostgreSQL usage journal: {error}"));
    state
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
