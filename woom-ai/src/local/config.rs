use anyhow::{ensure, Context, Result};
use sherpa_onnx::{OfflineRecognizerConfig, OnlineRecognizerConfig};
use std::path::{Path, PathBuf};

pub fn env(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| default.to_string())
}

pub fn positive(key: &str, default: usize) -> Result<usize> {
    let value = env(key, &default.to_string())
        .parse::<usize>()
        .with_context(|| format!("invalid {key}"))?;
    ensure!(
        value > 0 && value <= i32::MAX as usize,
        "{key} must be a positive 32-bit integer"
    );
    Ok(value)
}

pub fn port(key: &str, default: u16) -> Result<u16> {
    env(key, &default.to_string())
        .parse()
        .with_context(|| format!("invalid {key}"))
}

fn seconds(key: &str, default: f32) -> Result<f32> {
    let value = env(key, &default.to_string())
        .parse::<f32>()
        .with_context(|| format!("invalid {key}"))?;
    ensure!(
        value.is_finite() && value > 0.0,
        "{key} must be finite and positive"
    );
    Ok(value)
}

fn checked_file(path: impl AsRef<Path>) -> Result<String> {
    let path = path.as_ref();
    ensure!(path.is_file(), "model file not found: {}", path.display());
    Ok(path
        .to_str()
        .context("model path must be UTF-8")?
        .to_string())
}

fn find_model(directory: &Path, prefix: &str, prefer_int8: bool) -> Result<Option<String>> {
    let mut paths = std::fs::read_dir(directory)
        .with_context(|| format!("read model directory {}", directory.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|path| {
        path.is_file()
            && path
                .file_name()
                .and_then(|x| x.to_str())
                .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".onnx"))
    });
    paths.sort_by_key(|path| {
        (
            path.to_string_lossy().contains(".int8.") != prefer_int8,
            path.clone(),
        )
    });
    paths.first().map(checked_file).transpose()
}

pub fn online_config() -> Result<OnlineRecognizerConfig> {
    let directory = PathBuf::from(env(
        "SHERPA_MODEL_DIR",
        "./sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20",
    ));
    let prefer_int8 = env("SHERPA_INT8", "1") != "0";
    let mut config = OnlineRecognizerConfig {
        enable_endpoint: true,
        rule1_min_trailing_silence: seconds("SHERPA_RULE1_MIN_TRAILING_SILENCE", 0.8)?,
        rule2_min_trailing_silence: seconds("SHERPA_RULE2_MIN_TRAILING_SILENCE", 0.25)?,
        rule3_min_utterance_length: seconds("SHERPA_RULE3_MIN_UTTERANCE_LENGTH", 20.0)?,
        decoding_method: Some("greedy_search".into()),
        ..Default::default()
    };
    config.model_config.tokens = Some(checked_file(env(
        "SHERPA_TOKENS",
        &directory.join("tokens.txt").to_string_lossy(),
    ))?);
    config.model_config.num_threads = positive("SHERPA_NUM_THREADS", 2)? as i32;
    config.model_config.provider = Some("cpu".into());
    let paths = ["SHERPA_ENCODER", "SHERPA_DECODER", "SHERPA_JOINER"]
        .into_iter()
        .map(|key| std::env::var(key).ok().filter(|x| !x.is_empty()))
        .collect::<Vec<_>>();
    let explicit = paths.iter().any(Option::is_some);
    let component = |index: usize, prefix: &str| -> Result<Option<String>> {
        match &paths[index] {
            Some(path) => Ok(Some(checked_file(path)?)),
            None => find_model(&directory, prefix, prefer_int8),
        }
    };
    let encoder = component(0, "encoder")?;
    let decoder = component(1, "decoder")?;
    let joiner = component(2, "joiner")?;
    if explicit || joiner.is_some() {
        ensure!(
            encoder.is_some() && decoder.is_some() && joiner.is_some(),
            "transducer requires encoder, decoder and joiner ONNX files"
        );
        config.model_config.transducer.encoder = encoder;
        config.model_config.transducer.decoder = decoder;
        config.model_config.transducer.joiner = joiner;
        tracing::info!(model_dir = %directory.display(), "loading streaming transducer");
    } else {
        ensure!(encoder.is_some() && decoder.is_some(), "expected streaming encoder+decoder(+joiner) ONNX files; offline model.onnx packages cannot stream");
        config.model_config.paraformer.encoder = encoder;
        config.model_config.paraformer.decoder = decoder;
        tracing::info!(model_dir = %directory.display(), "loading streaming Paraformer");
    }
    Ok(config)
}

pub fn offline_config() -> Result<OfflineRecognizerConfig> {
    let directory = PathBuf::from(env(
        "PARAFORMER_MODEL_DIR",
        "/opt/sherpa-onnx-paraformer-zh-2024-03-09",
    ));
    let mut config = OfflineRecognizerConfig {
        decoding_method: Some("greedy_search".into()),
        ..Default::default()
    };
    config.model_config.paraformer.model = Some(checked_file(env(
        "PARAFORMER_MODEL_PATH",
        &directory.join("model.int8.onnx").to_string_lossy(),
    ))?);
    config.model_config.tokens = Some(checked_file(env(
        "PARAFORMER_TOKENS_PATH",
        &directory.join("tokens.txt").to_string_lossy(),
    ))?);
    config.model_config.num_threads = positive("PARAFORMER_NUM_THREADS", 1)? as i32;
    config.model_config.provider = Some("cpu".into());
    tracing::info!(model_dir = %directory.display(), "loading offline Paraformer");
    Ok(config)
}
