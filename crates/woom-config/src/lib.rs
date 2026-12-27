mod model;

pub use model::*;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use anyhow::{bail, Context, Result};
use clap::{ArgAction, Parser};
use serde_json::Value;

pub const ENV_PREFIX: &str = "WOOM__";

#[derive(Debug, Parser)]
#[command(disable_version_flag = true)]
pub struct CliArgs {
    /// Set the TOML configuration file path.
    #[arg(short, long, default_value = "woom.toml")]
    pub config: std::path::PathBuf,
    /// Increase log verbosity (-v info, -vv debug, -vvv trace).
    #[arg(short = 'v', action = ArgAction::Count)]
    pub verbose: u8,
}

pub fn load(path: &Path) -> Result<Config> {
    let config = if path
        .try_exists()
        .with_context(|| format!("could not check configuration file {}", path.display()))?
    {
        let source = std::fs::read_to_string(path)
            .with_context(|| format!("could not read configuration file {}", path.display()))?;
        toml::from_str(&source)
            .with_context(|| format!("could not parse configuration file {}", path.display()))?
    } else {
        Config::default()
    };
    apply_env(config)
}

pub fn apply_env(config: Config) -> Result<Config> {
    apply_env_from(config, std::env::vars_os())
}

fn apply_env_from<I>(config: Config, vars: I) -> Result<Config>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut overrides = BTreeMap::new();
    for (key, value) in vars {
        let Some(key) = key.to_str() else {
            continue;
        };
        let Some(raw_path) = key.strip_prefix(ENV_PREFIX) else {
            continue;
        };
        let value = value
            .into_string()
            .map_err(|_| anyhow::anyhow!("{key}: value is not valid Unicode"))?;
        let path = parse_path(key, raw_path)?;
        overrides.insert(key.to_string(), (path, value));
    }

    let paths: Vec<_> = overrides.values().map(|(path, _)| path).collect();
    for (index, left) in paths.iter().enumerate() {
        for right in &paths[index + 1..] {
            if is_prefix(left, right) || is_prefix(right, left) {
                let left_key = overrides
                    .iter()
                    .find(|(_, (path, _))| path == *left)
                    .map(|(key, _)| key)
                    .expect("override key");
                let right_key = overrides
                    .iter()
                    .find(|(_, (path, _))| path == *right)
                    .map(|(key, _)| key)
                    .expect("override key");
                bail!("{left_key} conflicts with {right_key}");
            }
        }
    }

    let mut base = serde_json::to_value(config).context("could not serialize configuration")?;
    for (key, (path, raw)) in overrides {
        set_override(&mut base, &path, &raw, &key)?;
    }
    serde_json::from_value(base).map_err(|error| {
        anyhow::anyhow!(
            "could not apply environment configuration: {}",
            sanitize_error(&error.to_string())
        )
    })
}

fn sanitize_error(message: &str) -> String {
    for prefix in ["invalid type: ", "invalid value: ", "unknown variant "] {
        if let Some(rest) = message.strip_prefix(prefix) {
            let sanitized = prefix.trim_end();
            return match rest.find(", expected ") {
                Some(index) => format!("{sanitized}{}", &rest[index..]),
                None => sanitized.to_string(),
            };
        }
    }
    message.to_string()
}

fn parse_path(key: &str, raw: &str) -> Result<Vec<String>> {
    if raw.is_empty() {
        bail!("{key}: missing configuration path");
    }
    raw.split("__")
        .map(|segment| {
            if segment.is_empty()
                || !segment
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
            {
                bail!("{key}: invalid configuration path segment {segment:?}");
            }
            Ok(segment.to_ascii_lowercase())
        })
        .collect()
}

fn is_prefix(prefix: &[String], path: &[String]) -> bool {
    prefix.len() < path.len()
        && prefix
            .iter()
            .zip(path)
            .all(|(prefix, segment)| prefix == segment)
}

fn set_override(base: &mut Value, path: &[String], raw: &str, key: &str) -> Result<()> {
    let mut current = base;
    for segment in &path[..path.len() - 1] {
        let object = current.as_object_mut().ok_or_else(|| {
            anyhow::anyhow!("{key}: configuration path {} is not an object", segment)
        })?;
        current = object
            .get_mut(segment)
            .ok_or_else(|| anyhow::anyhow!("{key}: unknown configuration path"))?;
    }
    let field = path.last().expect("non-empty path");
    let object = current
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{key}: parent configuration path is not an object"))?;
    let value = object
        .get_mut(field)
        .ok_or_else(|| anyhow::anyhow!("{key}: unknown configuration path"))?;
    if is_optional_path(path) && (raw.is_empty() || raw == "null") {
        *value = Value::Null;
    } else {
        *value = parse_value(value, raw, key)?;
    }
    Ok(())
}

fn is_optional_path(path: &[String]) -> bool {
    let path = path.join(".");
    matches!(
        path.as_str(),
        "ai.usage_rates_file"
            | "liveman.turn_provider_id"
            | "ai.qwen_url"
            | "ai.qwen_api_key"
            | "ai.deepseek_url"
            | "ai.deepseek_api_key"
            | "ai.minutes_url"
            | "ai.minutes_model"
            | "ai.minutes_api_key"
            | "ai.minutes_fallback_url"
            | "ai.minutes_fallback_model"
            | "ai.minutes_fallback_api_key"
            | "ai.realtime_asr_ws_url"
            | "ai.caption_stt_fallback_ws_url"
            | "ai.corrector_url"
            | "ai.corrector_fallback_url"
            | "ai.ollama_url"
            | "ai.ollama_model"
            | "ai.streaming.tokens"
            | "ai.streaming.encoder"
            | "ai.streaming.decoder"
            | "ai.streaming.joiner"
            | "ai.correction.model_path"
            | "ai.correction.tokens_path"
    )
}

fn parse_value(current: &Value, raw: &str, key: &str) -> Result<Value> {
    match current {
        Value::String(_) => Ok(Value::String(raw.to_string())),
        Value::Bool(_) => match raw {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => bail!("{key}: expected true or false"),
        },
        Value::Number(_) => {
            let value: Value = serde_json::from_str(raw)
                .map_err(|_| anyhow::anyhow!("{key}: expected a number"))?;
            if !value.is_number() {
                bail!("{key}: expected a number");
            }
            Ok(value)
        }
        Value::Null if raw.is_empty() || raw == "null" => Ok(Value::Null),
        Value::Null => Ok(Value::String(raw.to_string())),
        Value::Array(_) => {
            let value = parse_json(raw, key)?;
            if !value.is_array() {
                bail!("{key}: expected a JSON array");
            }
            Ok(value)
        }
        Value::Object(_) => {
            let value = parse_json(raw, key)?;
            if !value.is_object() {
                bail!("{key}: expected a JSON object");
            }
            Ok(value)
        }
    }
}

fn parse_json(raw: &str, key: &str) -> Result<Value> {
    serde_json::from_str(raw).map_err(|_| anyhow::anyhow!("{key}: invalid JSON value"))
}

pub fn log_level(configured: &str, verbose: u8) -> String {
    match verbose {
        0 => configured.to_string(),
        1 => "info".into(),
        2 => "debug".into(),
        _ => "trace".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(entries: &[(&str, &str)]) -> Result<Config> {
        apply_env_from(
            Config::default(),
            entries
                .iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value))),
        )
    }

    #[test]
    fn overlays_typed_values_without_exposing_values_in_errors() {
        let config = apply(&[
            ("WOOM__API__LISTEN", "127.0.0.1:5000"),
            ("WOOM__EVENTS__CABLE", "true"),
            ("WOOM__CAPTION__MAX_STREAMS", "12"),
            ("WOOM__AI__QWEN_API_KEY", "secret-key"),
            ("WOOM__AI__MINUTES_FALLBACK_URL", ""),
        ])
        .unwrap();
        assert_eq!(config.api.listen.to_string(), "127.0.0.1:5000");
        assert!(config.events.cable);
        assert_eq!(config.caption.max_streams, 12);
        assert_eq!(config.ai.qwen_api_key.as_deref(), Some("secret-key"));
        assert_eq!(config.ai.minutes_fallback_url, None);

        let error = apply(&[("WOOM__EVENTS__CABLE", "secret-value")]).unwrap_err();
        assert!(error.to_string().contains("WOOM__EVENTS__CABLE"));
        assert!(!error.to_string().contains("secret-value"));
        let error = apply(&[("WOOM__AI__CAPTION_STT_PROVIDER", "secret-provider")])
            .unwrap_err()
            .to_string();
        assert!(!error.contains("secret-provider"));
    }

    #[test]
    fn rejects_unknown_and_conflicting_paths() {
        assert!(apply(&[("WOOM__UNKNOWN", "value")]).is_err());
        assert!(apply(&[("WOOM__AI", "{}"), ("WOOM__AI__TOKEN", "secret")]).is_err());
    }

    #[test]
    fn example_config_is_valid() {
        toml::from_str::<Config>(include_str!("../../../conf/woom.toml")).unwrap();
    }

    #[test]
    fn parses_toml_sections() {
        let config: Config = toml::from_str(
            r#"
            [database]
            url = "postgresql://localhost/woom"
            [auth]
            secret = "0123456789abcdef0123456789abcdef"
            [ai]
            token = "0123456789abcdef0123456789abcdef"
            caption_stt_provider = "sherpa"
            [caption.vad]
            silence_ms = 900
            "#,
        )
        .unwrap();
        assert_eq!(config.database.url, "postgresql://localhost/woom");
        assert_eq!(config.ai.caption_stt_provider, CaptionSttProvider::Sherpa);
        assert_eq!(config.caption.vad.silence_ms, 900);
    }
}
