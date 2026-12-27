use std::fmt;

pub use woom_config::CaptionSttProvider;

#[derive(Clone)]
pub struct Config {
    pub local_asr_model: String,
    pub local_correction_model: String,
    pub usage_database: Option<String>,
    pub usage_rates_file: Option<String>,
    pub qwen_url: Option<String>,
    pub qwen_api_key: Option<String>,
    pub deepseek_url: Option<String>,
    pub deepseek_api_key: Option<String>,
    pub translation_model: String,
    pub vocabulary_file: Option<std::path::PathBuf>,
    pub minutes_url: Option<String>,
    pub minutes_model: Option<String>,
    pub minutes_api_key: Option<String>,
    pub asr_model: String,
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
    pub streaming: woom_config::StreamingConfig,
    pub correction: woom_config::CorrectionConfig,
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
            Self::WeakMinutesConfig => "ai.minutes_model must be set when ai.minutes_url is set",
            Self::InvalidCaptionSttProvider => "ai.caption_stt_provider must be qwen or sherpa",
            Self::MissingCaptionSttUrl => {
                "ai.caption_stt_fallback_ws_url is required for local ASR"
            }
            Self::InvalidOllamaConfig => "ai.ollama_url and ai.ollama_model must be set together",
        })
    }
}

impl std::error::Error for ConfigError {}

impl Default for Config {
    fn default() -> Self {
        Self::from_unified(woom_config::AiConfig::default()).expect("default AI configuration")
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
    pub fn from_unified(value: woom_config::AiConfig) -> Result<Self, ConfigError> {
        let qwen_api_key = non_empty(value.qwen_api_key);
        let qwen_url = endpoint(value.qwen_url).or_else(|| {
            qwen_api_key
                .as_ref()
                .map(|_| "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string())
        });
        let qwen_enabled = qwen_url.is_some();
        let minutes_url = endpoint(value.minutes_url).or_else(|| qwen_url.clone());
        let minutes_model = non_empty(value.minutes_model)
            .or_else(|| qwen_enabled.then(|| "qwen-plus".to_string()));
        if minutes_url.is_some() && minutes_model.is_none() {
            return Err(ConfigError::WeakMinutesConfig);
        }
        let deepseek_url = endpoint(value.deepseek_url);
        let deepseek_api_key = non_empty(value.deepseek_api_key);
        let ollama_url = endpoint(value.ollama_url);
        let ollama_model = non_empty(value.ollama_model);
        if ollama_url.is_some() != ollama_model.is_some() {
            return Err(ConfigError::InvalidOllamaConfig);
        }
        let caption_stt_fallback_ws_url = non_empty(value.caption_stt_fallback_ws_url);
        if value.caption_stt_provider == CaptionSttProvider::Sherpa
            && caption_stt_fallback_ws_url.is_none()
        {
            return Err(ConfigError::MissingCaptionSttUrl);
        }
        Ok(Self {
            local_asr_model: value.local_asr_model,
            local_correction_model: value.local_correction_model,
            usage_database: None,
            usage_rates_file: value
                .usage_rates_file
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| path.display().to_string()),
            qwen_url: qwen_url.clone(),
            qwen_api_key: qwen_api_key.clone(),
            deepseek_url: deepseek_url.clone(),
            deepseek_api_key: deepseek_api_key.clone(),
            translation_model: value.translation_model,
            vocabulary_file: None,
            minutes_url,
            minutes_model,
            minutes_api_key: non_empty(value.minutes_api_key).or(qwen_api_key),
            asr_model: value.asr_model,
            minutes_fallback_url: endpoint(value.minutes_fallback_url).or(deepseek_url),
            minutes_fallback_model: non_empty(value.minutes_fallback_model)
                .or_else(|| Some("deepseek-chat".into())),
            minutes_fallback_api_key: non_empty(value.minutes_fallback_api_key)
                .or(deepseek_api_key),
            caption_stt_provider: value.caption_stt_provider,
            realtime_asr_model: value.realtime_asr_model,
            realtime_asr_ws_url: non_empty(value.realtime_asr_ws_url),
            caption_stt_fallback_ws_url,
            caption_correction_model: value.caption_correction_model,
            corrector_url: endpoint(value.corrector_url),
            corrector_fallback_url: endpoint(value.corrector_fallback_url),
            ollama_url,
            ollama_model,
            streaming: value.streaming,
            correction: value.correction,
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

fn non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

fn endpoint(value: Option<String>) -> Option<String> {
    non_empty(value).and_then(|value| {
        if value.eq_ignore_ascii_case("off") {
            None
        } else {
            Some(value.trim_end_matches('/').to_string())
        }
    })
}
