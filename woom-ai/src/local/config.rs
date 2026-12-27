use anyhow::{ensure, Context, Result};
use sherpa_onnx::{OfflineRecognizerConfig, OnlineRecognizerConfig};
use std::path::{Path, PathBuf};
use woom_config::{CorrectionConfig, StreamingConfig};

fn positive(value: usize, name: &str) -> Result<usize> {
    ensure!(
        value > 0 && value <= i32::MAX as usize,
        "{name} must be a positive 32-bit integer"
    );
    Ok(value)
}

fn seconds(value: f32, name: &str) -> Result<f32> {
    ensure!(
        value.is_finite() && value > 0.0,
        "{name} must be finite and positive"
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

pub fn online_config(settings: &StreamingConfig) -> Result<OnlineRecognizerConfig> {
    let directory = &settings.model_dir;
    positive(settings.num_threads, "ai.streaming.num_threads")?;
    positive(settings.max_connections, "ai.streaming.max_connections")?;
    let mut config = OnlineRecognizerConfig {
        enable_endpoint: true,
        rule1_min_trailing_silence: seconds(
            settings.rule1_min_trailing_silence,
            "ai.streaming.rule1_min_trailing_silence",
        )?,
        rule2_min_trailing_silence: seconds(
            settings.rule2_min_trailing_silence,
            "ai.streaming.rule2_min_trailing_silence",
        )?,
        rule3_min_utterance_length: seconds(
            settings.rule3_min_utterance_length,
            "ai.streaming.rule3_min_utterance_length",
        )?,
        decoding_method: Some("greedy_search".into()),
        ..Default::default()
    };
    let tokens = settings
        .tokens
        .clone()
        .unwrap_or_else(|| directory.join("tokens.txt"));
    config.model_config.tokens = Some(checked_file(tokens)?);
    config.model_config.num_threads = settings.num_threads as i32;
    config.model_config.provider = Some("cpu".into());
    let paths = [
        settings.encoder.clone(),
        settings.decoder.clone(),
        settings.joiner.clone(),
    ];
    let explicit = paths.iter().any(Option::is_some);
    let component = |index: usize, prefix: &str| -> Result<Option<String>> {
        match &paths[index] {
            Some(path) => Ok(Some(checked_file(path)?)),
            None => find_model(directory, prefix, settings.int8),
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

pub fn offline_config(settings: &CorrectionConfig) -> Result<OfflineRecognizerConfig> {
    let directory: &PathBuf = &settings.model_dir;
    positive(settings.num_threads, "ai.correction.num_threads")?;
    positive(settings.max_concurrent, "ai.correction.max_concurrent")?;
    let mut config = OfflineRecognizerConfig {
        decoding_method: Some("greedy_search".into()),
        ..Default::default()
    };
    let model = settings
        .model_path
        .clone()
        .unwrap_or_else(|| directory.join("model.int8.onnx"));
    let tokens = settings
        .tokens_path
        .clone()
        .unwrap_or_else(|| directory.join("tokens.txt"));
    config.model_config.paraformer.model = Some(checked_file(model)?);
    config.model_config.tokens = Some(checked_file(tokens)?);
    config.model_config.num_threads = settings.num_threads as i32;
    config.model_config.provider = Some("cpu".into());
    tracing::info!(model_dir = %directory.display(), "loading offline Paraformer");
    Ok(config)
}
