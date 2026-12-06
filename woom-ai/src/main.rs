use anyhow::{bail, Context, Result};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("woom_ai=info")),
        )
        .init();
    let mode = std::env::args().nth(1).unwrap_or_else(|| "serve".into());
    let (app, host, port) = match mode.as_str() {
        "serve" => {
            let mut config = woom_ai::Config::from_env()?;
            if config.vocabulary_file.is_none() {
                config.vocabulary_file = Some("./data/asr-vocabularies.json".into());
            }
            if config.usage_database.is_none() {
                config.usage_database = Some("./data/ai-usage.sqlite".into());
            }
            let token = std::env::var("WOOM_AI_TOKEN").context("WOOM_AI_TOKEN is required")?;
            let app = woom_ai::router(woom_ai::Engine::new(config), token)?;
            let host = std::env::var("WOOM_AI_HOST").unwrap_or_else(|_| "127.0.0.1".into());
            let port = std::env::var("WOOM_AI_PORT")
                .unwrap_or_else(|_| "6005".into())
                .parse::<u16>()
                .context("invalid WOOM_AI_PORT")?;
            (app, host, port)
        }
        #[cfg(feature = "local-speech")]
        "streaming" => woom_ai::local::streaming_from_env()?,
        #[cfg(feature = "local-speech")]
        "corrector" => woom_ai::local::corrector_from_env()?,
        _ => bail!("usage: woom-ai [serve|streaming|corrector]"),
    };
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .context("bind AI service")?;
    tracing::info!(address=%listener.local_addr()?,mode,"AI service ready");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("serve AI service")
}
