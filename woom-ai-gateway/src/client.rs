use crate::Engine;
use crate::{
    service::{TextRequest, TranslationRequest},
    Config,
};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use std::time::Duration;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message as Frame},
};

/// Production clients always use the independent AI gateway. Tests may use a
/// bundled in-memory Engine to exercise domain behavior without a network.
#[derive(Clone)]
pub struct Client {
    selection: crate::Selection,
    config_version: u64,
    usage_context: woom_usage::Context,
    usage_feature: String,
    backend: Backend,
    http: reqwest::Client,
}
#[derive(Clone)]
enum Backend {
    Bundled(Box<Engine>),
    Remote { url: String, token: String },
}
impl Client {
    pub fn new(config: Config, url: Option<&str>, token: Option<&str>) -> Self {
        let backend = match url {
            Some(url) => Backend::Remote {
                url: url.trim_end_matches('/').to_string(),
                token: token.unwrap_or_default().to_string(),
            },
            None => Backend::Bundled(Box::new(Engine::new(config))),
        };
        Self {
            selection: Default::default(),
            config_version: 0,
            usage_context: Default::default(),
            usage_feature: "text".into(),
            backend,
            http: reqwest::Client::new(),
        }
    }
    pub async fn catalog(&self) -> Result<crate::Catalog, String> {
        match &self.backend {
            Backend::Bundled(e) => Ok(e.cfg.catalog()),
            Backend::Remote { url, token } => {
                let response: Value = self
                    .http
                    .get(format!("{url}/v1/capabilities"))
                    .bearer_auth(token)
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await
                    .map_err(|_| "AI catalog unavailable")?
                    .error_for_status()
                    .map_err(|_| "AI catalog unavailable")?
                    .json()
                    .await
                    .map_err(|_| "invalid AI catalog")?;
                serde_json::from_value(response["models"].clone())
                    .map_err(|_| "invalid AI catalog".into())
            }
        }
    }
    pub async fn text_enabled(&self) -> bool {
        if let Backend::Bundled(engine) = &self.backend {
            return engine.cfg.text_enabled();
        }
        let Backend::Remote { url, token } = &self.backend else {
            unreachable!()
        };
        let Ok(response) = self
            .http
            .get(format!("{url}/v1/capabilities"))
            .bearer_auth(token)
            .timeout(Duration::from_secs(10))
            .send()
            .await
        else {
            return false;
        };
        let Ok(response) = response.error_for_status() else {
            return false;
        };
        let Ok(capabilities) = response.json::<Value>().await else {
            return false;
        };
        capabilities["text"].as_bool().unwrap_or(false)
    }
    /// The caller validates remote selections against the service catalog.
    /// The service validates again before starting any provider request.
    pub fn selected(&self, selection: crate::Selection, version: u64) -> Result<Self, String> {
        let backend = match &self.backend {
            Backend::Bundled(e) => {
                Backend::Bundled(Box::new(e.selected(selection.clone(), version)?))
            }
            other => other.clone(),
        };
        // Fields are spelled out: `..self.clone()` would clone the backend (and
        // with it the whole Engine config) a second time on every call.
        Ok(Self {
            backend,
            selection,
            config_version: version,
            usage_context: self.usage_context.clone(),
            usage_feature: self.usage_feature.clone(),
            http: self.http.clone(),
        })
    }
    pub fn scoped(&self, context: woom_usage::Context, feature: &str) -> Self {
        let backend = match &self.backend {
            Backend::Bundled(e) => Backend::Bundled(Box::new(e.scoped(context.clone(), feature))),
            other => other.clone(),
        };
        Self {
            backend,
            selection: self.selection.clone(),
            config_version: self.config_version,
            usage_context: context,
            usage_feature: feature.into(),
            http: self.http.clone(),
        }
    }
    /// Correlation headers for every gateway call: the service rejects unknown
    /// selections and attributes the attempt to this meeting/model version.
    fn context_headers(&self) -> [(&'static str, String); 4] {
        [
            (
                woom_usage::CONTEXT_HEADER,
                serde_json::to_string(&self.usage_context).unwrap_or_default(),
            ),
            ("x-woom-ai-feature", self.usage_feature.clone()),
            (
                crate::selection::SELECTION_HEADER,
                serde_json::to_string(&self.selection).unwrap_or_default(),
            ),
            (
                crate::selection::VERSION_HEADER,
                self.config_version.to_string(),
            ),
        ]
    }
    pub async fn usage_page(&self, cursor: u64) -> Result<woom_usage::Page, String> {
        match &self.backend {
            Backend::Bundled(e) => match &e.usage {
                Some(m) => {
                    let mut page = m
                        .journal
                        .page(cursor, None, 256)
                        .await
                        .map_err(|_| "AI usage store unavailable".to_string())?;
                    if !m.healthy() {
                        page.warnings.push("ai_usage_persistence_failed".into());
                    }
                    Ok(page)
                }
                None => Err("disabled".into()),
            },
            Backend::Remote { url, token } => {
                let response = self
                    .http
                    .get(format!("{url}/v1/usage"))
                    .bearer_auth(token)
                    .query(&[("cursor", cursor)])
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await
                    .map_err(|_| "AI usage unavailable")?;
                // "Not configured" and "wrong token" must stay distinguishable
                // so neither reads as an outage.
                match response.status() {
                    reqwest::StatusCode::NOT_FOUND => return Err("disabled".into()),
                    reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
                        return Err("unauthorized".into())
                    }
                    _ => {}
                }
                response
                    .error_for_status()
                    .map_err(|_| "AI usage unavailable")?
                    .json()
                    .await
                    .map_err(|_| "invalid AI usage response".into())
            }
        }
    }
    async fn json(&self, path: &str, body: &impl serde::Serialize) -> Result<String, String> {
        let Backend::Remote { url, token } = &self.backend else {
            unreachable!()
        };
        let mut request = self
            .http
            .post(format!("{url}{path}"))
            .bearer_auth(token)
            .timeout(Duration::from_secs(185));
        for (name, value) in self.context_headers() {
            request = request.header(name, value);
        }
        let response = request
            .json(body)
            .send()
            .await
            .map_err(|_| "AI service unavailable")?;
        Self::response(response).await
    }
    async fn response(response: reqwest::Response) -> Result<String, String> {
        if !response.status().is_success() {
            let message = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|body| body["error"].as_str().map(str::to_string));
            return Err(message.unwrap_or_else(|| "AI service request failed".into()));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "invalid AI service response")?;
        body["text"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "AI service response has no text".into())
    }
    pub async fn complete(&self, system: &str, user: &str) -> Result<String, String> {
        match &self.backend {
            Backend::Bundled(e) => e.complete(system, user).await,
            _ => {
                self.json(
                    "/v1/text/completions",
                    &TextRequest {
                        system: system.into(),
                        user: user.into(),
                    },
                )
                .await
            }
        }
    }
    pub async fn translate(&self, text: &str, language: &str) -> Result<String, String> {
        match &self.backend {
            Backend::Bundled(e) => e.translate(text, language).await,
            _ => {
                self.json(
                    "/v1/translations",
                    &TranslationRequest {
                        text: text.into(),
                        language: language.into(),
                    },
                )
                .await
            }
        }
    }
    async fn audio(&self, path: &str, ogg: &[u8], context: &str) -> Result<String, String> {
        let Backend::Remote { url, token } = &self.backend else {
            unreachable!()
        };
        let form = Form::new()
            .part(
                "file",
                Part::bytes(ogg.to_vec())
                    .file_name("audio.ogg")
                    .mime_str("audio/ogg")
                    .map_err(|_| "invalid audio format")?,
            )
            .text("context", context.to_string());
        let mut request = self
            .http
            .post(format!("{url}{path}"))
            .bearer_auth(token)
            .timeout(if path.ends_with("/corrections") {
                Duration::from_secs(10)
            } else {
                Duration::from_secs(245)
            });
        for (name, value) in self.context_headers() {
            request = request.header(name, value);
        }
        let response = request
            .multipart(form)
            .send()
            .await
            .map_err(|_| "AI service unavailable")?;
        Self::response(response).await
    }
    pub async fn correct(&self, ogg: &[u8], context: &str) -> Result<String, String> {
        match &self.backend {
            Backend::Bundled(e) => e.correct(ogg, context).await,
            _ => self.audio("/v1/audio/corrections", ogg, context).await,
        }
    }
    pub async fn transcribe(&self, ogg: &[u8]) -> Result<String, String> {
        self.transcribe_with_context(ogg, "").await
    }
    pub async fn transcribe_with_context(
        &self,
        ogg: &[u8],
        context: &str,
    ) -> Result<String, String> {
        match &self.backend {
            Backend::Bundled(e) => e.transcribe_with_context(ogg, context).await,
            _ => self.audio("/v1/audio/transcriptions", ogg, context).await,
        }
    }
    pub async fn prune_keywords(&self, active: &[String]) -> Result<(), String> {
        match &self.backend {
            Backend::Bundled(e) => e.prune_keywords(active).await,
            _ => self
                .json("/v1/asr/keywords/prune", &active)
                .await
                .map(|_| ()),
        }
    }
    pub async fn set_keywords(&self, hints: crate::SpeechHints) -> Result<(), String> {
        match &self.backend {
            Backend::Bundled(e) => e.set_keywords(hints).await,
            _ => self.json("/v1/asr/keywords", &hints).await.map(|_| ()),
        }
    }
    pub async fn serve_asr(&self, client: WebSocket) {
        self.serve_asr_with_hints(client, crate::SpeechHints::default())
            .await;
    }
    pub async fn serve_asr_with_hints(&self, mut client: WebSocket, hints: crate::SpeechHints) {
        if let Backend::Bundled(engine) = &self.backend {
            crate::stream::serve_asr_with_hints(client, engine.as_ref().clone(), Some(hints)).await;
            return;
        }
        let Backend::Remote { url, token } = &self.backend else {
            unreachable!()
        };
        let Ok(mut url) = reqwest::Url::parse(&format!("{url}/v1/asr")) else {
            return;
        };
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        if url.set_scheme(scheme).is_err() {
            return;
        }
        let Ok(mut request) = url.as_str().into_client_request() else {
            return;
        };
        let Ok(header) = format!("Bearer {token}").parse() else {
            return;
        };
        request.headers_mut().insert("authorization", header);
        for (name, value) in self.context_headers() {
            let (Ok(name), Ok(value)) = (
                name.parse::<tokio_tungstenite::tungstenite::http::HeaderName>(),
                value.parse::<tokio_tungstenite::tungstenite::http::HeaderValue>(),
            ) else {
                continue;
            };
            request.headers_mut().insert(name, value);
        }
        let connection =
            tokio::time::timeout(Duration::from_secs(15), connect_async(request)).await;
        let Ok(Ok((mut upstream, _))) = connection else {
            let _ = client
                .send(Message::Text(
                    r#"{"type":"error","message":"AI service unavailable"}"#.into(),
                ))
                .await;
            return;
        };
        loop {
            tokio::select! {
                message=client.recv()=>match message{
                    Some(Ok(Message::Text(s)))=>{
                        let mut value = serde_json::from_str::<Value>(&s).unwrap_or(Value::Null);
                        if value["type"] == "start" && !hints.meeting_id.is_empty() {
                            value["meetingId"] = hints.meeting_id.clone().into();
                            value["keywords"] = serde_json::json!(hints.keywords);
                        }
                        if upstream.send(Frame::Text(value.to_string().into())).await.is_err(){break}
                    },
                    Some(Ok(Message::Binary(b)))=>if upstream.send(Frame::Binary(b)).await.is_err(){break},
                    Some(Ok(Message::Ping(b)))=>{let _=client.send(Message::Pong(b)).await;},
                    Some(Ok(Message::Pong(_)))=>{},
                    _=>break,
                },
                message=upstream.next()=>match message{
                    Some(Ok(Frame::Text(s)))=>if client.send(Message::Text(s.to_string().into())).await.is_err(){break},
                    Some(Ok(Frame::Binary(b)))=>if client.send(Message::Binary(b)).await.is_err(){break},
                    Some(Ok(Frame::Ping(b)))=>{let _=upstream.send(Frame::Pong(b)).await;},
                    Some(Ok(Frame::Pong(_)))=>{},
                    _=>break,
                }
            }
        }
        let _ = upstream.close(None).await;
    }
}
