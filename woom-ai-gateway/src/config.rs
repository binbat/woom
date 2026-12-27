use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionSttProvider {
    Qwen,
    Sherpa,
}

#[derive(Clone)]
pub struct Config {
    pub local_asr_model: String,
    pub local_correction_model: String,
    pub usage_database: Option<String>,
    pub usage_rates_file: Option<String>,
    /// Speech providers stay independent from legacy text-only MINUTES overrides.
    pub qwen_url: Option<String>,
    pub qwen_api_key: Option<String>,
    pub deepseek_url: Option<String>,
    pub deepseek_api_key: Option<String>,
    pub translation_model: String,
    pub vocabulary_file: Option<std::path::PathBuf>,
    pub minutes_url: Option<String>,
    pub minutes_model: Option<String>,
    pub minutes_api_key: Option<String>,
    /// Audio model used for post-meeting recording transcription.
    pub asr_model: String,
    /// Optional secondary OpenAI-compatible endpoint for meeting artifacts.
    pub minutes_fallback_url: Option<String>,
    pub minutes_fallback_model: Option<String>,
    pub minutes_fallback_api_key: Option<String>,
    pub caption_stt_provider: CaptionSttProvider,
    pub realtime_asr_model: String,
    pub realtime_asr_ws_url: Option<String>,
    pub caption_stt_fallback_ws_url: Option<String>,
    pub caption_correction_model: String,
    pub corrector_url: Option<String>,
    pub corrector_fallback_url: Option<String>,
    pub ollama_url: Option<String>,
    pub ollama_model: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    WeakMinutesConfig,
    InvalidCaptionSttProvider,
    MissingCaptionSttUrl,
    InvalidOllamaConfig,
}
impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WeakMinutesConfig => "MINUTES_MODEL must be set when MINUTES_URL is set",
            Self::InvalidCaptionSttProvider => "CAPTION_STT_PROVIDER must be qwen or sherpa",
            Self::MissingCaptionSttUrl => "CAPTION_STT_FALLBACK_WS_URL is required for local ASR",
            Self::InvalidOllamaConfig => "OLLAMA_URL and OLLAMA_MODEL must be set together",
        })
    }
}
impl std::error::Error for ConfigError {}
impl Default for Config {
    fn default() -> Self {
        Self::from_lookup(|_| None).expect("default AI configuration")
    }
}
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("text_model", &self.minutes_model)
            .field("asr_model", &self.asr_model)
            .field("live_provider", &self.caption_stt_provider)
            .field("correction_enabled", &self.corrector_url.is_some())
            .field("ollama_model", &self.ollama_model)
            .finish_non_exhaustive()
    }
}
impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }
    pub fn from_lookup<F: Fn(&str) -> Option<String>>(lookup: F) -> Result<Self, ConfigError> {
        let minutes_url = match lookup("MINUTES_URL") {
            Some(url) if url.trim().is_empty() => None,
            Some(url) => Some(url),
            None => None,
        };
        let minutes_model = match lookup("MINUTES_MODEL") {
            Some(model) if model.trim().is_empty() => None,
            Some(model) => Some(model),
            None => None,
        };
        if minutes_url.is_some() && minutes_model.is_none() {
            return Err(ConfigError::WeakMinutesConfig);
        }
        let minutes_api_key = match lookup("MINUTES_API_KEY") {
            Some(key) if key.is_empty() => None,
            Some(key) => Some(key),
            None => None,
        };
        // Keep the original MINUTES_* variables as an override for existing
        // deployments. New installs use Qwen as primary and DeepSeek as the
        // fallback for meeting minutes and post-meeting transcript cleanup.
        let qwen_api_key = lookup("QWEN_API_KEY").filter(|value| !value.is_empty());
        let qwen_api_url = lookup("QWEN_API_BASE_URL")
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                qwen_api_key
                    .as_ref()
                    .map(|_| "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string())
            });
        let qwen_api_enabled = qwen_api_url.is_some();
        let minutes_url = minutes_url.or(qwen_api_url.clone());
        let minutes_model = minutes_model.or_else(|| {
            lookup("QWEN_TEXT_MODEL")
                .filter(|value| !value.trim().is_empty())
                .or_else(|| qwen_api_enabled.then(|| "qwen-plus".to_string()))
        });
        let minutes_api_key = minutes_api_key.or(qwen_api_key.clone());
        let deepseek_url = lookup("DEEPSEEK_API_BASE_URL")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some("https://api.deepseek.com/v1".into()));
        let deepseek_api_key = lookup("DEEPSEEK_API_KEY").filter(|s| !s.is_empty());
        let minutes_fallback_url = lookup("MINUTES_FALLBACK_URL")
            .filter(|value| !value.trim().is_empty())
            .or_else(|| deepseek_url.clone());
        let minutes_fallback_model = lookup("MINUTES_FALLBACK_MODEL")
            .filter(|value| !value.trim().is_empty())
            .or_else(|| Some("deepseek-chat".to_string()));
        let minutes_fallback_api_key = lookup("MINUTES_FALLBACK_API_KEY")
            .filter(|value| !value.is_empty())
            .or_else(|| lookup("DEEPSEEK_API_KEY").filter(|value| !value.is_empty()));
        let asr_model = lookup("POST_MEETING_ASR_MODEL")
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "qwen3-asr-flash".to_string());
        let realtime_asr_ws_url =
            lookup("QWEN_REALTIME_WS_URL").filter(|value| !value.trim().is_empty());
        let caption_stt_fallback_ws_url =
            lookup("CAPTION_STT_FALLBACK_WS_URL").filter(|value| !value.trim().is_empty());
        let caption_stt_provider = match lookup("CAPTION_STT_PROVIDER")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "qwen" => CaptionSttProvider::Qwen,
            "sherpa" => CaptionSttProvider::Sherpa,
            _ => return Err(ConfigError::InvalidCaptionSttProvider),
        };
        if caption_stt_provider == CaptionSttProvider::Sherpa
            && caption_stt_fallback_ws_url.is_none()
        {
            return Err(ConfigError::MissingCaptionSttUrl);
        }
        let caption_correction_model = lookup("CAPTION_CORRECTION_MODEL")
            .or_else(|| lookup("QWEN_ASR_MODEL"))
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "qwen3-asr-flash".to_string());
        let env = |key: &str, default: &str| lookup(key).unwrap_or_else(|| default.to_string());
        let endpoint = |key: &str, default: Option<&str>| match lookup(key) {
            Some(s) if s.trim().is_empty() || s.eq_ignore_ascii_case("off") => None,
            Some(s) => Some(s.trim_end_matches('/').to_string()),
            None => default.map(str::to_string),
        };
        let ollama_url = endpoint("OLLAMA_URL", None);
        let ollama_model = lookup("OLLAMA_MODEL").filter(|s| !s.trim().is_empty());
        if ollama_url.is_some() != ollama_model.is_some() {
            return Err(ConfigError::InvalidOllamaConfig);
        }
        Ok(Self {
            local_asr_model: lookup("LOCAL_ASR_MODEL")
                .unwrap_or_else(|| "local-streaming-asr".into()),
            local_correction_model: lookup("LOCAL_CORRECTION_MODEL")
                .unwrap_or_else(|| "paraformer-zh".into()),
            usage_database: lookup("WOOM_AI_USAGE_DATABASE").filter(|s| !s.is_empty()),
            usage_rates_file: lookup("WOOM_AI_RATES_FILE").filter(|s| !s.is_empty()),
            qwen_url: qwen_api_url,
            qwen_api_key,
            deepseek_url,
            deepseek_api_key,
            translation_model: env("QWEN_TRANSLATION_MODEL", "qwen-plus"),
            vocabulary_file: lookup("WOOM_AI_VOCABULARY_FILE")
                .filter(|s| !s.is_empty())
                .map(Into::into),
            minutes_url,
            minutes_model,
            minutes_api_key,
            asr_model,
            minutes_fallback_url,
            minutes_fallback_model,
            minutes_fallback_api_key,
            caption_stt_provider,
            realtime_asr_model: env("QWEN_REALTIME_MODEL", "fun-asr-realtime"),
            realtime_asr_ws_url,
            caption_stt_fallback_ws_url,
            caption_correction_model,
            corrector_url: endpoint("CAPTION_CORRECTOR_URL", Some("http://127.0.0.1:6007")),
            corrector_fallback_url: endpoint("CAPTION_CORRECTOR_FALLBACK_URL", None),
            ollama_url,
            ollama_model,
        })
    }
    pub fn text_enabled(&self) -> bool {
        self.ollama_url.is_some()
            || (self.minutes_url.is_some() && self.minutes_model.is_some())
            || self.minutes_fallback_api_key.is_some()
    }
    pub fn transcription_enabled(&self) -> bool {
        self.qwen_url.is_some() || self.deepseek_api_key.is_some()
    }
}
