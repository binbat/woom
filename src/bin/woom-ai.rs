use clap::{Parser, ValueEnum};
use woom::{runtime, version};

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Serve,
    Streaming,
    Corrector,
}

#[derive(Parser)]
#[command(disable_version_flag = true)]
struct Args {
    #[command(flatten)]
    common: woom_config::CliArgs,
    #[arg(value_enum, default_value_t = Mode::Serve)]
    mode: Mode,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("woom-ai {}", version::full_version());
        return Ok(());
    }
    let args = Args::parse();
    let config = woom_config::load(&args.common.config)?;
    runtime::init("woom-ai", &config, args.common.verbose);
    let shutdown = runtime::shutdown_token();
    match args.mode {
        Mode::Serve => woom_ai::serve(config, shutdown).await,
        Mode::Streaming => {
            #[cfg(feature = "local-speech")]
            {
                let (app, listen) = woom_ai::local::streaming(
                    &config.ai.streaming,
                    config.ai.local_asr_model.clone(),
                )?;
                woom_ai::serve_router(app, listen, shutdown).await
            }
            #[cfg(not(feature = "local-speech"))]
            {
                anyhow::bail!("streaming requires the local-speech feature")
            }
        }
        Mode::Corrector => {
            #[cfg(feature = "local-speech")]
            {
                let (app, listen) = woom_ai::local::corrector(
                    &config.ai.correction,
                    config.ai.local_correction_model.clone(),
                )?;
                woom_ai::serve_router(app, listen, shutdown).await
            }
            #[cfg(not(feature = "local-speech"))]
            {
                anyhow::bail!("corrector requires the local-speech feature")
            }
        }
    }
}
