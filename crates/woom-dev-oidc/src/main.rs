use std::net::SocketAddr;
use std::sync::Arc;

use woom_dev_oidc::{router, DevOidcConfig, DevOidcState, DevUser};

const DEFAULT_LISTEN: &str = "0.0.0.0:4001";
const DEFAULT_ISSUER: &str = "http://localhost:4001";
const DEFAULT_CLIENT_ID: &str = "woom";
const DEFAULT_CLIENT_SECRET: &str = "woom-dev-oidc-secret";
const DEFAULT_REDIRECT_URIS: &str =
    "http://localhost:4000/auth/callback,http://127.0.0.1:4000/auth/callback,http://localhost:5173/auth/callback";

fn parse_users(raw: &str) -> Vec<DevUser> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| {
            let mut parts = entry.splitn(3, ':');
            let sub = parts.next()?.trim();
            if sub.is_empty() {
                return None;
            }
            let name = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(sub);
            let email = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{sub}@example.test"));
            Some(DevUser {
                sub: sub.to_string(),
                name: name.to_string(),
                preferred_username: sub.to_string(),
                email,
            })
        })
        .collect()
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

#[tokio::main]
async fn main() {
    for arg in std::env::args().skip(1) {
        if arg == "--version" || arg == "-V" {
            println!("woom-dev-oidc {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        if arg == "--help" || arg == "-h" {
            println!(
                "woom-dev-oidc — DEVELOPMENT / TEST ONLY OIDC Provider\n\
                 \n\
                 Env vars:\n\
                   DEV_OIDC_LISTEN         ({DEFAULT_LISTEN})\n\
                   DEV_OIDC_ISSUER         ({DEFAULT_ISSUER})\n\
                   DEV_OIDC_CLIENT_ID      ({DEFAULT_CLIENT_ID})\n\
                   DEV_OIDC_CLIENT_SECRET  (default set)\n\
                   DEV_OIDC_REDIRECT_URIS  (comma-separated callback URLs)\n\
                   DEV_OIDC_USERS          (optional sub:Name:email,...)"
            );
            return;
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "woom_dev_oidc=info".into()),
        )
        .init();

    let listen = env_or("DEV_OIDC_LISTEN", DEFAULT_LISTEN);
    let addr: SocketAddr = listen
        .parse()
        .unwrap_or_else(|error| panic!("invalid DEV_OIDC_LISTEN '{listen}': {error}"));
    let issuer = env_or("DEV_OIDC_ISSUER", DEFAULT_ISSUER);
    let client_id = env_or("DEV_OIDC_CLIENT_ID", DEFAULT_CLIENT_ID);
    let client_secret = env_or("DEV_OIDC_CLIENT_SECRET", DEFAULT_CLIENT_SECRET);
    let redirect_uris = env_or("DEV_OIDC_REDIRECT_URIS", DEFAULT_REDIRECT_URIS)
        .split(',')
        .map(str::trim)
        .filter(|uri| !uri.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let users = std::env::var("DEV_OIDC_USERS")
        .ok()
        .map(|raw| parse_users(&raw))
        .filter(|users| !users.is_empty())
        .unwrap_or_else(DevUser::presets);

    tracing::warn!(
        issuer = %issuer,
        client_id = %client_id,
        listen = %addr,
        "woom-dev-oidc is for DEVELOPMENT / TESTING ONLY — DO NOT USE IN PRODUCTION"
    );

    let state = Arc::new(DevOidcState::new(DevOidcConfig {
        issuer,
        client_id,
        client_secret,
        redirect_uris,
        users,
    }));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind dev OIDC listener");
    axum::serve(listener, router(state))
        .await
        .expect("dev OIDC server error");
}
