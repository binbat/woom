use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub log: LogConfig,
    pub api: ApiConfig,
    pub worker: WorkerConfig,
    pub database: DatabaseConfig,
    pub liveman: LivemanConfig,
    pub auth: AuthConfig,
    pub admin: AdminConfig,
    pub oidc: OidcConfig,
    pub events: EventsConfig,
    pub ai: AiConfig,
    pub caption: CaptionConfig,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("log", &self.log.level)
            .field("api", &self.api.listen)
            .field("worker", &self.worker.listen)
            .field("database", &"[CONFIGURED]")
            .field("liveman", &self.liveman.url)
            .field("ai", &self.ai.url)
            .field("caption_enabled", &self.caption.enabled)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    pub level: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".into(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiConfig {
    pub listen: SocketAddr,
    pub public_url: String,
    pub instance_id: String,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:4000".parse().expect("default API listen address"),
            public_url: String::new(),
            instance_id: String::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    pub listen: SocketAddr,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:4002"
                .parse()
                .expect("default worker listen address"),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseConfig {
    pub url: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LivemanConfig {
    pub url: String,
    pub token: String,
    /// Id from liveman's `[usage.turns]`; enables meeting-scoped TURN credentials.
    pub turn_provider_id: Option<String>,
}

impl Default for LivemanConfig {
    fn default() -> Self {
        Self {
            url: "http://localhost:7777".into(),
            token: String::new(),
            turn_provider_id: None,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub secret: String,
    pub caption_token: String,
    pub log_read_token: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdminConfig {
    pub user: String,
    pub password: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventsConfig {
    pub cable: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptionSttProvider {
    #[default]
    Qwen,
    Sherpa,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiConfig {
    pub url: String,
    pub listen: SocketAddr,
    pub token: String,
    pub local_asr_model: String,
    pub local_correction_model: String,
    pub usage_rates_file: Option<PathBuf>,
    pub qwen_url: Option<String>,
    pub qwen_api_key: Option<String>,
    pub deepseek_url: Option<String>,
    pub deepseek_api_key: Option<String>,
    pub translation_model: String,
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
    pub streaming: StreamingConfig,
    pub correction: CorrectionConfig,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            url: "http://127.0.0.1:6005".into(),
            listen: "127.0.0.1:6005".parse().expect("default AI listen address"),
            token: String::new(),
            local_asr_model: "local-streaming-asr".into(),
            local_correction_model: "paraformer-zh".into(),
            usage_rates_file: None,
            qwen_url: None,
            qwen_api_key: None,
            deepseek_url: Some("https://api.deepseek.com/v1".into()),
            deepseek_api_key: None,
            translation_model: "qwen-plus".into(),
            minutes_url: None,
            minutes_model: None,
            minutes_api_key: None,
            asr_model: "qwen3-asr-flash".into(),
            minutes_fallback_url: Some("https://api.deepseek.com/v1".into()),
            minutes_fallback_model: Some("deepseek-chat".into()),
            minutes_fallback_api_key: None,
            caption_stt_provider: CaptionSttProvider::Qwen,
            realtime_asr_model: "fun-asr-realtime".into(),
            realtime_asr_ws_url: None,
            caption_stt_fallback_ws_url: None,
            caption_correction_model: "qwen3-asr-flash".into(),
            corrector_url: Some("http://127.0.0.1:6007".into()),
            corrector_fallback_url: None,
            ollama_url: None,
            ollama_model: None,
            streaming: StreamingConfig::default(),
            correction: CorrectionConfig::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamingConfig {
    pub listen: SocketAddr,
    pub model_dir: PathBuf,
    pub tokens: Option<PathBuf>,
    pub encoder: Option<PathBuf>,
    pub decoder: Option<PathBuf>,
    pub joiner: Option<PathBuf>,
    pub int8: bool,
    pub num_threads: usize,
    pub max_connections: usize,
    pub rule1_min_trailing_silence: f32,
    pub rule2_min_trailing_silence: f32,
    pub rule3_min_utterance_length: f32,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:6006"
                .parse()
                .expect("default streaming listen address"),
            model_dir: "./sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20".into(),
            tokens: None,
            encoder: None,
            decoder: None,
            joiner: None,
            int8: true,
            num_threads: 2,
            max_connections: 8,
            rule1_min_trailing_silence: 0.8,
            rule2_min_trailing_silence: 0.25,
            rule3_min_utterance_length: 20.0,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CorrectionConfig {
    pub listen: SocketAddr,
    pub model_dir: PathBuf,
    pub model_path: Option<PathBuf>,
    pub tokens_path: Option<PathBuf>,
    pub num_threads: usize,
    pub max_concurrent: usize,
}

impl Default for CorrectionConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:6007"
                .parse()
                .expect("default correction listen address"),
            model_dir: "/opt/sherpa-onnx-paraformer-zh-2024-03-09".into(),
            model_path: None,
            tokens_path: None,
            num_threads: 1,
            max_concurrent: 1,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptionConfig {
    pub enabled: bool,
    pub woom_url: String,
    pub max_streams: usize,
    pub poll_interval_secs: u64,
    pub min_interval_ms: u64,
    pub vad: VadConfig,
}

impl Default for CaptionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            woom_url: String::new(),
            max_streams: 128,
            poll_interval_secs: 3,
            min_interval_ms: 300,
            vad: VadConfig::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VadConfig {
    pub enabled: bool,
    pub pre_roll_ms: u64,
    pub silence_ms: u64,
    pub min_speech_ms: u64,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            pre_roll_ms: 300,
            silence_ms: 800,
            min_speech_ms: 64,
        }
    }
}
