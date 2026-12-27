use anyhow::{Context, Result};
use clap::Parser;
use tokio::task::JoinSet;
use woom::{runtime, version};

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("woom {}", version::full_version());
        return Ok(());
    }
    let args = woom_config::CliArgs::parse();
    let config = woom_config::load(&args.config)?;
    runtime::init("woom", &config, args.verbose);
    let shutdown = runtime::shutdown_token();
    let mut tasks = JoinSet::new();

    {
        let config = config.clone();
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            runtime::serve_api(config, shutdown)
                .await
                .context("woom-api stopped")
        });
    }
    {
        let config = config.clone();
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            runtime::serve_worker(config, shutdown)
                .await
                .context("woom-worker stopped")
        });
    }
    {
        let config = config.clone();
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            woom_ai::serve(config, shutdown)
                .await
                .context("woom-ai stopped")
        });
    }
    if config.caption.enabled {
        let config = config.clone();
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            woom_caption_worker::serve(config, shutdown)
                .await
                .context("woom-caption-worker stopped")
        });
    }

    let mut failure = None;
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(Ok(())) if shutdown.is_cancelled() => {}
            Ok(Ok(())) => {
                failure.get_or_insert_with(|| anyhow::anyhow!("a service stopped unexpectedly"));
                shutdown.cancel();
            }
            Ok(Err(error)) => {
                failure.get_or_insert(error);
                shutdown.cancel();
            }
            Err(error) => {
                failure.get_or_insert_with(|| anyhow::anyhow!("service task failed: {error}"));
                shutdown.cancel();
            }
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}
