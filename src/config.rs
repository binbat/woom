use std::fmt;
use std::net::IpAddr;

#[derive(Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub public_url: String,
}

impl fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcConfig")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .field("public_url", &self.public_url)
            .finish()
    }
}

pub(crate) fn is_allowed_oidc_url(raw: &str, allow_path: bool) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    if !allow_path && parsed.path() != "/" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match parsed.scheme() {
        "https" => true,
        "http" => is_loopback,
        _ => false,
    }
}

#[derive(Clone)]
pub struct Config {
    pub secret: String,
    pub port: String,
    pub live777_url: String,
    pub live777_token: String,
    pub log_read_token: Option<String>,
    pub caption_token: Option<String>,
    pub ai: woom_ai::Config,
    pub ai_url: Option<String>,
    pub ai_token: Option<String>,
    pub admin_user: Option<String>,
    pub admin_password: Option<String>,
    pub oidc: Option<OidcConfig>,
    pub events_cable: bool,
    pub database_url: String,
    pub usage_database: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    MissingSecret,
    MissingDatabase,
    WeakSecret,
    WeakLogReadToken,
    WeakCaptionToken,
    WeakMinutesConfig,
    InvalidAiConfig,
    WeakAdminConfig,
    InvalidOidcConfig,
    InvalidCaptionSttProvider,
    MissingCaptionSttUrl,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSecret => write!(f, "SECRET must be set explicitly"),
            Self::MissingDatabase => write!(f, "DATABASE_URL must be set explicitly"),
            Self::WeakSecret => write!(
                f,
                "SECRET must be at least 32 bytes and not a known default"
            ),
            Self::WeakLogReadToken => write!(f, "LOG_READ_TOKEN must be at least 32 bytes"),
            Self::WeakCaptionToken => write!(f, "CAPTION_TOKEN must be at least 32 bytes"),
            Self::InvalidAiConfig => f.write_str("invalid AI service or provider configuration"),
            Self::WeakMinutesConfig => {
                write!(f, "MINUTES_MODEL must be set when MINUTES_URL is set")
            }
            Self::WeakAdminConfig => write!(
                f,
                "ADMIN_USER and ADMIN_PASSWORD must be set together and must not be blank"
            ),
            Self::InvalidOidcConfig => write!(
                f,
                "WOOM_OIDC_ISSUER, WOOM_OIDC_CLIENT_ID, WOOM_OIDC_CLIENT_SECRET, and WOOM_PUBLIC_URL must all be set together with valid HTTPS URLs (HTTP allowed only for loopback)"
            ),
            Self::InvalidCaptionSttProvider => {
                write!(f, "CAPTION_STT_PROVIDER must be qwen or sherpa")
            }
            Self::MissingCaptionSttUrl => write!(
                f,
                "CAPTION_STT_FALLBACK_WS_URL is required when CAPTION_STT_PROVIDER=sherpa"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("secret", &"[REDACTED]")
            .field("port", &self.port)
            .field("live777_url", &self.live777_url)
            .field("live777_token", &"[REDACTED]")
            .field(
                "log_read_token",
                &self.log_read_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "caption_token",
                &self.caption_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("ai", &self.ai)
            .field("ai_url", &self.ai_url.as_ref().map(|_| "[CONFIGURED]"))
            .field("ai_token", &self.ai_token.as_ref().map(|_| "[REDACTED]"))
            .field("admin_user", &self.admin_user)
            .field(
                "admin_password",
                &self.admin_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("oidc", &self.oidc)
            .field("events_cable", &self.events_cable)
            .field("database_url", &"[CONFIGURED]")
            .finish()
    }
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub(crate) fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let secret = lookup("SECRET").ok_or(ConfigError::MissingSecret)?;
        let known_defaults = ["woom", "secret", "changeme", "change-me", "password"];
        if secret.trim().is_empty()
            || secret.len() < 32
            || known_defaults
                .iter()
                .any(|value| secret.eq_ignore_ascii_case(value))
        {
            return Err(ConfigError::WeakSecret);
        }

        let log_read_token = match lookup("LOG_READ_TOKEN") {
            Some(token) if token.is_empty() => None,
            Some(token) if token.trim().is_empty() || token.len() < 32 => {
                return Err(ConfigError::WeakLogReadToken)
            }
            Some(token) => Some(token),
            None => None,
        };
        let caption_token = match lookup("CAPTION_TOKEN") {
            Some(token) if token.is_empty() => None,
            Some(token) if token.trim().is_empty() || token.len() < 32 => {
                return Err(ConfigError::WeakCaptionToken)
            }
            Some(token) => Some(token),
            None => None,
        };
        let mut ai = woom_ai::Config::from_lookup(&lookup).map_err(|e| match e {
            woom_ai::ConfigError::WeakMinutesConfig => ConfigError::WeakMinutesConfig,
            woom_ai::ConfigError::InvalidCaptionSttProvider => {
                ConfigError::InvalidCaptionSttProvider
            }
            woom_ai::ConfigError::MissingCaptionSttUrl => ConfigError::MissingCaptionSttUrl,
            _ => ConfigError::InvalidAiConfig,
        })?;
        let ai_url = lookup("WOOM_AI_GATEWAY_URL").filter(|s| !s.trim().is_empty());
        let ai_token = lookup("WOOM_AI_GATEWAY_TOKEN")
            .filter(|s| !s.is_empty())
            .or_else(|| caption_token.clone());
        if let Some(url) = &ai_url {
            let valid = reqwest::Url::parse(url).ok().is_some_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
            });
            if !valid
                || ai_token
                    .as_ref()
                    .is_none_or(|s| s.trim().is_empty() || s.len() < 32)
            {
                return Err(ConfigError::InvalidAiConfig);
            }
        }
        let admin_user = match lookup("ADMIN_USER") {
            Some(user) if user.is_empty() => None,
            Some(user) if user.trim().is_empty() => return Err(ConfigError::WeakAdminConfig),
            Some(user) => Some(user),
            None => None,
        };
        let admin_password = match lookup("ADMIN_PASSWORD") {
            Some(password) if password.is_empty() => None,
            Some(password) if password.trim().is_empty() => {
                return Err(ConfigError::WeakAdminConfig)
            }
            Some(password) => Some(password),
            None => None,
        };
        if admin_user.is_some() != admin_password.is_some() {
            return Err(ConfigError::WeakAdminConfig);
        }
        let oidc_field = |key: &str| match lookup(key) {
            Some(value) if value.is_empty() => Ok(None),
            Some(value) if value.trim().is_empty() => Err(ConfigError::InvalidOidcConfig),
            Some(value) => Ok(Some(value.trim().to_string())),
            None => Ok(None),
        };
        let oidc = match (
            oidc_field("WOOM_OIDC_ISSUER")?,
            oidc_field("WOOM_OIDC_CLIENT_ID")?,
            oidc_field("WOOM_OIDC_CLIENT_SECRET")?,
            oidc_field("WOOM_PUBLIC_URL")?,
        ) {
            (None, None, None, None) => None,
            (Some(issuer), Some(client_id), Some(client_secret), Some(public_url)) => {
                if !is_allowed_oidc_url(&issuer, true) || !is_allowed_oidc_url(&public_url, false) {
                    return Err(ConfigError::InvalidOidcConfig);
                }
                Some(OidcConfig {
                    issuer,
                    client_id,
                    client_secret,
                    public_url: public_url.trim_end_matches('/').to_string(),
                })
            }
            _ => return Err(ConfigError::InvalidOidcConfig),
        };
        let events_cable = lookup("EVENTS_CABLE").is_some_and(|value| {
            !value.is_empty()
                && !value.eq_ignore_ascii_case("0")
                && !value.eq_ignore_ascii_case("false")
        });
        let env = |key: &str, default: &str| lookup(key).unwrap_or_else(|| default.to_string());
        let usage_database = lookup("WOOM_USAGE_DATABASE")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| ":memory:".into());
        if ai_url.is_none() && ai.usage_database.is_none() {
            ai.usage_database = Some(usage_database.clone());
        }
        let database_url = lookup("DATABASE_URL")
            .filter(|value| !value.trim().is_empty())
            .ok_or(ConfigError::MissingDatabase)?;
        Ok(Self {
            usage_database,
            database_url,
            secret,
            port: env("PORT", "4000"),
            live777_url: lookup("LIVEMAN_URL")
                .unwrap_or_else(|| env("LIVE777_URL", "http://localhost:7777")),
            live777_token: lookup("LIVEMAN_TOKEN").unwrap_or_else(|| env("LIVE777_TOKEN", "")),
            log_read_token,
            caption_token,
            ai,
            ai_url,
            ai_token,
            admin_user,
            admin_password,
            oidc,
            events_cable,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn config(values: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut values = values
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>();
        values
            .entry("DATABASE_URL".to_string())
            .or_insert_with(|| "postgresql://localhost/woom-test".to_string());
        Config::from_lookup(move |key| values.get(key).cloned())
    }

    #[test]
    fn secret_is_explicit_and_validated() {
        assert_eq!(config(&[]).err(), Some(ConfigError::MissingSecret));
        assert_eq!(
            config(&[("SECRET", "woom")]).err(),
            Some(ConfigError::WeakSecret)
        );
        assert_eq!(
            config(&[("SECRET", "short")]).err(),
            Some(ConfigError::WeakSecret)
        );
        assert!(config(&[("SECRET", "0123456789abcdef0123456789abcdef")]).is_ok());
    }

    #[test]
    fn database_is_explicit_and_validated() {
        let values = HashMap::from([(
            "SECRET".to_string(),
            "0123456789abcdef0123456789abcdef".to_string(),
        )]);
        let missing = Config::from_lookup(|key| values.get(key).cloned());
        assert_eq!(missing.err(), Some(ConfigError::MissingDatabase));
        let blank = Config::from_lookup(|key| match key {
            "SECRET" => Some("0123456789abcdef0123456789abcdef".to_string()),
            "DATABASE_URL" => Some(String::new()),
            _ => None,
        });
        assert_eq!(blank.err(), Some(ConfigError::MissingDatabase));
    }

    #[test]
    fn log_read_token_is_optional_and_validated() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        assert_eq!(
            config(&[secret, ("LOG_READ_TOKEN", "short")]).err(),
            Some(ConfigError::WeakLogReadToken)
        );
        assert_eq!(
            config(&[secret, ("LOG_READ_TOKEN", "")])
                .unwrap()
                .log_read_token,
            None
        );
        let token = "log-read-secret-0123456789abcdef0123456789";
        assert_eq!(
            config(&[secret, ("LOG_READ_TOKEN", token)])
                .unwrap()
                .log_read_token
                .as_deref(),
            Some(token)
        );
    }

    #[test]
    fn caption_token_is_optional_and_validated() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        assert_eq!(
            config(&[secret, ("CAPTION_TOKEN", "short")]).err(),
            Some(ConfigError::WeakCaptionToken)
        );
        assert_eq!(
            config(&[secret, ("CAPTION_TOKEN", "")])
                .unwrap()
                .caption_token,
            None
        );
        let token = "caption-token-0123456789abcdef0123456789";
        assert_eq!(
            config(&[secret, ("CAPTION_TOKEN", token)])
                .unwrap()
                .caption_token
                .as_deref(),
            Some(token)
        );
    }

    #[test]
    fn minutes_config_is_optional_and_requires_a_model() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        let cfg = config(&[secret]).unwrap();
        assert_eq!(cfg.ai.minutes_url, None);
        assert_eq!(cfg.ai.minutes_model, None);
        assert_eq!(cfg.ai.minutes_api_key, None);

        let cfg = config(&[secret, ("MINUTES_URL", ""), ("MINUTES_MODEL", "ignored")]).unwrap();
        assert_eq!(cfg.ai.minutes_url, None);
        assert_eq!(cfg.ai.minutes_model, Some("ignored".to_string()));
        let cfg = config(&[secret, ("MINUTES_URL", "  ")]).unwrap();
        assert_eq!(cfg.ai.minutes_url, None);

        assert_eq!(
            config(&[secret, ("MINUTES_URL", "http://localhost:11434/v1")]).err(),
            Some(ConfigError::WeakMinutesConfig)
        );
        assert_eq!(
            config(&[
                secret,
                ("MINUTES_URL", "http://localhost:11434/v1"),
                ("MINUTES_MODEL", "  ")
            ])
            .err(),
            Some(ConfigError::WeakMinutesConfig)
        );

        let cfg = config(&[
            secret,
            ("MINUTES_URL", "http://localhost:11434/v1"),
            ("MINUTES_MODEL", "qwen3"),
        ])
        .unwrap();
        assert_eq!(
            cfg.ai.minutes_url.as_deref(),
            Some("http://localhost:11434/v1")
        );
        assert_eq!(cfg.ai.minutes_model.as_deref(), Some("qwen3"));
        assert_eq!(cfg.ai.minutes_api_key, None);
        let cfg = config(&[
            secret,
            ("MINUTES_URL", "http://localhost:11434/v1"),
            ("MINUTES_MODEL", "qwen3"),
            ("MINUTES_API_KEY", "minutes-key"),
        ])
        .unwrap();
        assert_eq!(cfg.ai.minutes_api_key.as_deref(), Some("minutes-key"));
        let cfg = config(&[
            secret,
            ("MINUTES_URL", "http://localhost:11434/v1"),
            ("MINUTES_MODEL", "qwen3"),
            ("MINUTES_API_KEY", ""),
        ])
        .unwrap();
        assert_eq!(cfg.ai.minutes_api_key, None);
    }

    #[test]
    fn qwen_and_deepseek_meeting_ai_providers_are_configured_independently() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        let cfg = config(&[
            secret,
            ("QWEN_API_KEY", "qwen-test-key"),
            ("DEEPSEEK_API_KEY", "deepseek-test-key"),
        ])
        .unwrap();
        assert_eq!(
            cfg.ai.minutes_url.as_deref(),
            Some("https://dashscope.aliyuncs.com/compatible-mode/v1")
        );
        assert_eq!(cfg.ai.minutes_model.as_deref(), Some("qwen-plus"));
        assert_eq!(cfg.ai.minutes_api_key.as_deref(), Some("qwen-test-key"));
        assert_eq!(
            cfg.ai.minutes_fallback_url.as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert_eq!(
            cfg.ai.minutes_fallback_model.as_deref(),
            Some("deepseek-chat")
        );
        assert_eq!(
            cfg.ai.minutes_fallback_api_key.as_deref(),
            Some("deepseek-test-key")
        );
    }

    #[test]
    fn local_caption_asr_can_be_selected_without_disabling_cloud_text_tasks() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        assert_eq!(
            config(&[secret]).unwrap().ai.caption_stt_provider,
            woom_ai::CaptionSttProvider::Qwen
        );
        assert_eq!(
            config(&[secret, ("CAPTION_STT_PROVIDER", "unknown")]).err(),
            Some(ConfigError::InvalidCaptionSttProvider)
        );
        assert_eq!(
            config(&[secret, ("CAPTION_STT_PROVIDER", "sherpa")]).err(),
            Some(ConfigError::MissingCaptionSttUrl)
        );
        let cfg = config(&[
            secret,
            ("CAPTION_STT_PROVIDER", "sherpa"),
            ("CAPTION_STT_FALLBACK_WS_URL", "ws://127.0.0.1:6006"),
            ("QWEN_API_KEY", "qwen-test-key"),
        ])
        .unwrap();
        assert_eq!(
            cfg.ai.caption_stt_provider,
            woom_ai::CaptionSttProvider::Sherpa
        );
        assert_eq!(cfg.ai.minutes_api_key.as_deref(), Some("qwen-test-key"));
        assert_eq!(cfg.ai.minutes_model.as_deref(), Some("qwen-plus"));
    }

    #[test]
    fn admin_credentials_are_optional_and_paired() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        let cfg = config(&[secret]).unwrap();
        assert_eq!(cfg.admin_user, None);
        assert_eq!(cfg.admin_password, None);

        // Empty strings mean unset.
        let cfg = config(&[secret, ("ADMIN_USER", ""), ("ADMIN_PASSWORD", "")]).unwrap();
        assert_eq!(cfg.admin_user, None);
        assert_eq!(cfg.admin_password, None);

        // Both must be set together.
        assert_eq!(
            config(&[secret, ("ADMIN_USER", "admin")]).err(),
            Some(ConfigError::WeakAdminConfig)
        );
        assert_eq!(
            config(&[secret, ("ADMIN_PASSWORD", "0123456789abcdef")]).err(),
            Some(ConfigError::WeakAdminConfig)
        );

        // Blank user or password are rejected.
        for (user, password) in [("  ", "0123456789abcdef"), ("admin", "   ")] {
            assert_eq!(
                config(&[secret, ("ADMIN_USER", user), ("ADMIN_PASSWORD", password)]).err(),
                Some(ConfigError::WeakAdminConfig)
            );
        }

        let short =
            config(&[secret, ("ADMIN_USER", "admin"), ("ADMIN_PASSWORD", "short")]).unwrap();
        assert_eq!(short.admin_password.as_deref(), Some("short"));

        let cfg = config(&[
            secret,
            ("ADMIN_USER", "admin"),
            ("ADMIN_PASSWORD", "0123456789abcdef"),
        ])
        .unwrap();
        assert_eq!(cfg.admin_user.as_deref(), Some("admin"));
        assert_eq!(cfg.admin_password.as_deref(), Some("0123456789abcdef"));
    }

    #[test]
    fn events_cable_is_an_opt_in_boolean() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        assert!(!config(&[secret]).unwrap().events_cable);
        for disabled in ["", "0", "false", "FALSE", "False"] {
            assert!(
                !config(&[secret, ("EVENTS_CABLE", disabled)])
                    .unwrap()
                    .events_cable
            );
        }
        for enabled in ["1", "true", "yes", "on"] {
            assert!(
                config(&[secret, ("EVENTS_CABLE", enabled)])
                    .unwrap()
                    .events_cable
            );
        }
    }

    #[test]
    fn defaults_and_debug_output_are_safe() {
        let cfg = config(&[
            ("SECRET", "0123456789abcdef0123456789abcdef"),
            ("LIVE777_TOKEN", "upstream-secret"),
            (
                "LOG_READ_TOKEN",
                "log-read-secret-0123456789abcdef0123456789",
            ),
            ("CAPTION_TOKEN", "caption-secret-0123456789abcdef0123456789"),
            ("MINUTES_URL", "http://localhost:11434/v1"),
            ("MINUTES_MODEL", "qwen3"),
            ("MINUTES_API_KEY", "minutes-secret-key"),
            ("ADMIN_USER", "admin"),
            ("ADMIN_PASSWORD", "admin-secret-password"),
        ])
        .unwrap();
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("0123456789abcdef"));
        assert!(!debug.contains("upstream-secret"));
        assert!(!debug.contains("log-read-secret"));
        assert!(!debug.contains("caption-secret"));
        assert!(!debug.contains("minutes-secret-key"));
        assert!(!debug.contains("admin-secret-password"));
        assert!(debug.contains("admin"));
        assert!(debug.contains("qwen3"));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn oidc_config_is_optional_all_or_nothing_and_redacted() {
        let secret = ("SECRET", "0123456789abcdef0123456789abcdef");
        assert!(config(&[secret]).unwrap().oidc.is_none());

        assert_eq!(
            config(&[secret, ("WOOM_OIDC_ISSUER", "https://idp.example.com")]).err(),
            Some(ConfigError::InvalidOidcConfig)
        );
        assert_eq!(
            config(&[
                secret,
                ("WOOM_OIDC_ISSUER", "http://idp.example.com"),
                ("WOOM_OIDC_CLIENT_ID", "woom"),
                ("WOOM_OIDC_CLIENT_SECRET", "oidc-secret"),
                ("WOOM_PUBLIC_URL", "https://meet.example.com"),
            ])
            .err(),
            Some(ConfigError::InvalidOidcConfig)
        );
        assert_eq!(
            config(&[
                secret,
                ("WOOM_OIDC_ISSUER", "https://idp.example.com"),
                ("WOOM_OIDC_CLIENT_ID", "woom"),
                ("WOOM_OIDC_CLIENT_SECRET", "oidc-secret"),
                ("WOOM_PUBLIC_URL", "https://meet.example.com/subpath"),
            ])
            .err(),
            Some(ConfigError::InvalidOidcConfig)
        );
        assert_eq!(
            config(&[
                secret,
                ("WOOM_OIDC_ISSUER", "https://idp.example.com"),
                ("WOOM_OIDC_CLIENT_ID", "   "),
                ("WOOM_OIDC_CLIENT_SECRET", "oidc-secret"),
                ("WOOM_PUBLIC_URL", "https://meet.example.com"),
            ])
            .err(),
            Some(ConfigError::InvalidOidcConfig)
        );

        let local = config(&[
            secret,
            ("WOOM_OIDC_ISSUER", "http://127.0.0.1:4001"),
            ("WOOM_OIDC_CLIENT_ID", "woom"),
            ("WOOM_OIDC_CLIENT_SECRET", "oidc-local-secret"),
            ("WOOM_PUBLIC_URL", "http://localhost:4000/"),
        ])
        .unwrap();
        let oidc = local.oidc.as_ref().unwrap();
        assert_eq!(oidc.public_url, "http://localhost:4000");
        let debug = format!("{local:?}");
        assert!(!debug.contains("oidc-local-secret"));
        assert!(debug.contains("http://localhost:4000"));
        assert!(debug.contains("REDACTED"));
    }
}
