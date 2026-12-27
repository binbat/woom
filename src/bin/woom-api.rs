use clap::Parser;
use woom::{runtime, version};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("woom-api {}", version::full_version());
        return Ok(());
    }
    let args = woom_config::CliArgs::parse();
    let config = woom_config::load(&args.config)?;
    runtime::init("woom-api", &config, args.verbose);
    runtime::serve_api(config, runtime::shutdown_token()).await
}
