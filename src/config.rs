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
    pub agent_token: Option<String>,
    pub agent_public_url: Option<String>,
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
    WeakAgentToken,
    InvalidAgentConfig,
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
            Self::MissingSecret => write!(f, "auth.secret must be set explicitly"),
            Self::MissingDatabase => write!(f, "database.url must be set explicitly"),
            Self::WeakSecret => write!(
                f,
                "auth.secret must be at least 32 bytes and not a known default"
            ),
            Self::WeakLogReadToken => write!(f, "auth.log_read_token must be at least 32 bytes"),
            Self::WeakAgentToken => write!(f, "auth.agent_token must be at least 32 bytes"),
            Self::InvalidAgentConfig => write!(
                f,
                "api.public_url must be a valid external URL when auth.agent_token is set"
            ),
            Self::WeakCaptionToken => write!(f, "auth.caption_token must be at least 32 bytes"),
            Self::InvalidAiConfig => f.write_str("invalid AI service or provider configuration"),
            Self::WeakMinutesConfig => {
                write!(f, "ai.minutes_model must be set when ai.minutes_url is set")
            }
            Self::WeakAdminConfig => write!(
                f,
                "admin.user and admin.password must be set together and must not be blank"
            ),
            Self::InvalidOidcConfig => write!(
                f,
                "oidc.issuer, oidc.client_id, oidc.client_secret and api.public_url must all be set together with valid HTTPS URLs (HTTP allowed only for loopback)"
            ),
            Self::InvalidCaptionSttProvider => {
                write!(f, "ai.caption_stt_provider must be qwen or sherpa")
            }
            Self::MissingCaptionSttUrl => write!(
                f,
                "ai.caption_stt_fallback_ws_url is required when ai.caption_stt_provider=sherpa"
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
                "agent_token",
                &self.agent_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("agent_public_url", &self.agent_public_url)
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
    pub fn from_unified(value: woom_config::Config) -> Result<Self, ConfigError> {
        let secret = value.auth.secret;
        let known_defaults = ["woom", "secret", "changeme", "change-me", "password"];
        if secret.is_empty() {
            return Err(ConfigError::MissingSecret);
        }
        if secret.trim().is_empty()
            || secret.len() < 32
            || known_defaults
                .iter()
                .any(|value| secret.eq_ignore_ascii_case(value))
        {
            return Err(ConfigError::WeakSecret);
        }
        let database_url = value.database.url;
        if database_url.trim().is_empty() {
            return Err(ConfigError::MissingDatabase);
        }
        let optional_token = |token: String, error: ConfigError| {
            if token.is_empty() {
                Ok(None)
            } else if token.trim().is_empty() || token.len() < 32 {
                Err(error)
            } else {
                Ok(Some(token))
            }
        };
        let log_read_token =
            optional_token(value.auth.log_read_token, ConfigError::WeakLogReadToken)?;
        let agent_token = optional_token(value.auth.agent_token, ConfigError::WeakAgentToken)?;
        let agent_public_url = if agent_token.is_some() {
            let public_url =
                non_empty(value.api.public_url.clone()).ok_or(ConfigError::InvalidAgentConfig)?;
            if !is_allowed_oidc_url(&public_url, false) {
                return Err(ConfigError::InvalidAgentConfig);
            }
            Some(public_url.trim_end_matches('/').to_string())
        } else {
            None
        };
        let caption_token =
            optional_token(value.auth.caption_token, ConfigError::WeakCaptionToken)?;
        let ai = woom_ai::Config::from_unified(value.ai.clone()).map_err(|error| match error {
            woom_ai::ConfigError::WeakMinutesConfig => ConfigError::WeakMinutesConfig,
            woom_ai::ConfigError::InvalidCaptionSttProvider => {
                ConfigError::InvalidCaptionSttProvider
            }
            woom_ai::ConfigError::MissingCaptionSttUrl => ConfigError::MissingCaptionSttUrl,
            _ => ConfigError::InvalidAiConfig,
        })?;
        let ai_url = non_empty(value.ai.url).ok_or(ConfigError::InvalidAiConfig)?;
        let valid_ai_url = reqwest::Url::parse(&ai_url).ok().is_some_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        });
        if !valid_ai_url || value.ai.token.trim().len() < 32 {
            return Err(ConfigError::InvalidAiConfig);
        }
        let ai_token = Some(value.ai.token);

        let admin_user = non_empty(value.admin.user);
        let admin_password = non_empty(value.admin.password);
        if admin_user.is_some() != admin_password.is_some() {
            return Err(ConfigError::WeakAdminConfig);
        }
        let oidc_values = [
            non_empty(value.oidc.issuer),
            non_empty(value.oidc.client_id),
            non_empty(value.oidc.client_secret),
        ];
        let oidc = if oidc_values.iter().all(Option::is_none) {
            None
        } else {
            let [Some(issuer), Some(client_id), Some(client_secret)] = oidc_values else {
                return Err(ConfigError::InvalidOidcConfig);
            };
            let Some(public_url) = non_empty(value.api.public_url) else {
                return Err(ConfigError::InvalidOidcConfig);
            };
            if !is_allowed_oidc_url(&issuer, true) || !is_allowed_oidc_url(&public_url, false) {
                return Err(ConfigError::InvalidOidcConfig);
            }
            Some(OidcConfig {
                issuer,
                client_id,
                client_secret,
                public_url: public_url.trim_end_matches('/').to_string(),
            })
        };

        Ok(Self {
            secret,
            port: value.api.listen.port().to_string(),
            live777_url: value.liveman.url,
            live777_token: value.liveman.token,
            log_read_token,
            agent_token,
            agent_public_url,
            caption_token,
            ai,
            ai_url: Some(ai_url),
            ai_token,
            admin_user,
            admin_password,
            oidc,
            events_cable: value.events.cable,
            database_url,
            usage_database: ":memory:".into(),
        })
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unified() -> woom_config::Config {
        let mut config = woom_config::Config::default();
        config.auth.secret = "0123456789abcdef0123456789abcdef".into();
        config.database.url = "postgresql://localhost/woom-test".into();
        config.ai.token = "ai-token-0123456789abcdef0123456789abcdef".into();
        config
    }

    #[test]
    fn required_settings_and_tokens_are_validated() {
        let mut config = unified();
        config.auth.secret.clear();
        assert_eq!(
            Config::from_unified(config).err(),
            Some(ConfigError::MissingSecret)
        );
        let mut config = unified();
        config.database.url.clear();
        assert_eq!(
            Config::from_unified(config).err(),
            Some(ConfigError::MissingDatabase)
        );
        let mut config = unified();
        config.auth.log_read_token = "short".into();
        assert_eq!(
            Config::from_unified(config).err(),
            Some(ConfigError::WeakLogReadToken)
        );
        assert!(Config::from_unified(unified()).is_ok());
    }

    #[test]
    fn agent_api_requires_strong_token_and_public_url() {
        let mut config = unified();
        config.auth.agent_token = "short".into();
        assert_eq!(
            Config::from_unified(config).err(),
            Some(ConfigError::WeakAgentToken)
        );

        let mut config = unified();
        config.auth.agent_token = "agent-token-0123456789abcdef0123456789".into();
        assert_eq!(
            Config::from_unified(config.clone()).err(),
            Some(ConfigError::InvalidAgentConfig)
        );
        config.api.public_url = "http://localhost:4000/".into();
        let config = Config::from_unified(config).unwrap();
        assert_eq!(
            config.agent_public_url.as_deref(),
            Some("http://localhost:4000")
        );
    }

    #[test]
    fn oidc_is_all_or_nothing() {
        let mut config = unified();
        config.api.public_url = "http://localhost:4000".into();
        assert!(Config::from_unified(config).is_ok());

        let mut config = unified();
        config.oidc.issuer = "https://idp.example.com".into();
        assert_eq!(
            Config::from_unified(config).err(),
            Some(ConfigError::InvalidOidcConfig)
        );
        let mut config = unified();
        config.oidc.issuer = "http://127.0.0.1:4001".into();
        config.oidc.client_id = "woom".into();
        config.oidc.client_secret = "oidc-secret".into();
        config.api.public_url = "http://localhost:4000/".into();
        let config = Config::from_unified(config).unwrap();
        assert_eq!(
            config.oidc.as_ref().unwrap().public_url,
            "http://localhost:4000"
        );
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let mut unified = unified();
        unified.liveman.token = "upstream-secret".into();
        unified.admin.user = "admin".into();
        unified.admin.password = "admin-secret".into();
        let debug = format!("{:?}", Config::from_unified(unified).unwrap());
        assert!(!debug.contains("0123456789abcdef"));
        assert!(!debug.contains("upstream-secret"));
        assert!(!debug.contains("admin-secret"));
        assert!(debug.contains("admin"));
        assert!(debug.contains("REDACTED"));
    }
}
