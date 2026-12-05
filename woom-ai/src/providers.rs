use crate::Config;
use base64::Engine as _;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;
pub(crate) const CORRECTION_TIMEOUT: Duration = Duration::from_secs(8);
const CORRECTION_ATTEMPT: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct Engine {
    pub cfg: Config,
    pub http: reqwest::Client,
    pub(crate) vocabulary_updates: Arc<tokio::sync::Mutex<()>>,
    pub(crate) vocabularies: crate::keywords::Vocabularies,
    pub(crate) correction_capacity: Arc<Semaphore>,
}
impl Engine {
    pub fn new(cfg: Config) -> Self {
        let vocabularies = crate::keywords::load(cfg.vocabulary_file.as_deref());
        Self {
            cfg,
            http: reqwest::Client::new(),
            vocabularies: Arc::new(tokio::sync::Mutex::new(vocabularies)),
            vocabulary_updates: Default::default(),
            correction_capacity: Arc::new(Semaphore::new(2)),
        }
    }
    pub async fn complete(&self, system: &str, user: &str) -> Result<String, String> {
        if let (Some(url), Some(model)) = (&self.cfg.ollama_url, &self.cfg.ollama_model) {
            match self.ollama(url, model, system, user).await {
                Ok(s) => return Ok(s),
                Err(_) => tracing::warn!("Ollama unavailable; trying configured text provider"),
            }
        }
        let primary = match &self.cfg.minutes_url {
            Some(url) => {
                self.chat(
                    url,
                    self.cfg.minutes_model.as_deref().unwrap_or("qwen-plus"),
                    self.cfg.minutes_api_key.as_deref(),
                    system,
                    user,
                )
                .await
            }
            _ => Err("text generation is not configured".to_string()),
        };
        match primary {
            Ok(s) => Ok(s),
            Err(e) => match (
                &self.cfg.minutes_fallback_url,
                &self.cfg.minutes_fallback_model,
                &self.cfg.minutes_fallback_api_key,
            ) {
                (Some(url), Some(model), Some(key)) => {
                    tracing::warn!("primary text provider failed; trying fallback");
                    self.chat(url, model, Some(key), system, user).await
                }
                _ => Err(e),
            },
        }
    }
    async fn chat(
        &self,
        url: &str,
        model: &str,
        key: Option<&str>,
        system: &str,
        user: &str,
    ) -> Result<String, String> {
        let mut request=self.http.post(format!("{}/chat/completions",url.trim_end_matches('/')))
            .timeout(Duration::from_secs(60)).json(&json!({"model":model,"messages":[{"role":"system","content":system},{"role":"user","content":user}],"stream":false}));
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        let response = request
            .send()
            .await
            .map_err(|_| "text provider request failed")?;
        if !response.status().is_success() {
            return Err("text provider returned an error".into());
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "invalid text provider response")?;
        nonempty(response_text(&body))
    }
    async fn ollama(
        &self,
        url: &str,
        model: &str,
        system: &str,
        user: &str,
    ) -> Result<String, String> {
        let response=self.http.post(format!("{}/api/chat",url.trim_end_matches('/')))
            .timeout(Duration::from_secs(60)).json(&json!({"model":model,"messages":[{"role":"system","content":system},{"role":"user","content":user}],"stream":false}))
            .send().await.map_err(|_| "Ollama request failed")?;
        if !response.status().is_success() {
            return Err("Ollama returned an error".into());
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "invalid Ollama response")?;
        nonempty(
            body["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        )
    }
    pub async fn translate(&self, text: &str, language: &str) -> Result<String, String> {
        let mut cfg = self.cfg.clone();
        cfg.minutes_url = cfg.qwen_url.clone();
        cfg.minutes_api_key = cfg.qwen_api_key.clone();
        cfg.minutes_model = Some(cfg.translation_model.clone());
        cfg.minutes_fallback_url = cfg.deepseek_url.clone();
        cfg.minutes_fallback_api_key = cfg.deepseek_api_key.clone();
        cfg.minutes_fallback_model = Some("deepseek-chat".into());
        Engine { cfg, ..self.clone() }.complete(&format!("Translate this meeting caption into {language}. Preserve names and meaning. Return only the translation."),text).await
    }
    pub async fn correct(&self, ogg: &[u8], context: &str) -> Result<String, String> {
        tokio::time::timeout(CORRECTION_TIMEOUT, self.correct_bounded(ogg, context))
            .await
            .map_err(|_| "correction deadline exceeded".to_string())?
    }
    async fn correct_bounded(&self, ogg: &[u8], context: &str) -> Result<String, String> {
        woom_audio::validate_ogg(ogg, 30).map_err(|e| e.to_string())?;
        let _permit =
            tokio::time::timeout(Duration::from_secs(1), self.correction_capacity.acquire())
                .await
                .map_err(|_| "correction queue busy")?
                .map_err(|_| "correction service stopped")?;
        let Some(url) = self.cfg.corrector_url.as_deref() else {
            return Ok(String::new());
        };
        match self.correct_at(url, ogg, context).await {
            Ok(s) => Ok(s),
            Err(e) => match self.cfg.corrector_fallback_url.as_deref() {
                Some(url) => self.correct_at(url, ogg, context).await,
                None => Err(e),
            },
        }
    }
    async fn correct_at(&self, url: &str, ogg: &[u8], context: &str) -> Result<String, String> {
        tokio::time::timeout(CORRECTION_ATTEMPT, self.correct_request(url, ogg, context))
            .await
            .map_err(|_| "correction provider timed out".to_string())?
    }
    async fn correct_request(
        &self,
        url: &str,
        ogg: &[u8],
        context: &str,
    ) -> Result<String, String> {
        if url == "qwen" {
            return correct_cloud_audio(self, ogg, context).await;
        }
        let endpoint = if url.ends_with("/transcribe") {
            url.to_string()
        } else {
            format!("{}/transcribe", url.trim_end_matches('/'))
        };
        let mut body = Vec::with_capacity(4 + context.len() + ogg.len());
        body.extend_from_slice(&(context.len() as u32).to_le_bytes());
        body.extend_from_slice(context.as_bytes());
        body.extend_from_slice(ogg);
        let response = self
            .http
            .post(endpoint)
            .timeout(Duration::from_secs(8))
            .header("content-type", "application/octet-stream")
            .body(body)
            .send()
            .await
            .map_err(|_| "correction provider request failed")?;
        if !response.status().is_success() {
            return Err("correction provider returned an error".into());
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "invalid correction response")?;
        nonempty(body["text"].as_str().unwrap_or_default().to_string())
    }
    pub async fn transcribe(&self, ogg: &[u8]) -> Result<String, String> {
        self.transcribe_with_context(ogg, "").await
    }
    pub async fn transcribe_with_context(
        &self,
        ogg: &[u8],
        context: &str,
    ) -> Result<String, String> {
        transcribe_audio_chunk(self, ogg, context).await
    }
}
fn nonempty(text: String) -> Result<String, String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        Err("provider returned no text".into())
    } else {
        Ok(text)
    }
}
pub async fn correct_cloud_audio(
    state: &Engine,
    ogg: &[u8],
    context: &str,
) -> Result<String, String> {
    woom_audio::validate_ogg(ogg, 30).map_err(|error| error.to_string())?;
    let (Some(url), Some(key)) = (
        state.cfg.qwen_url.as_deref(),
        state.cfg.qwen_api_key.as_deref(),
    ) else {
        return Err("Qwen caption correction is not configured".into());
    };
    let audio = base64::engine::general_purpose::STANDARD.encode(ogg);
    let mut messages = Vec::new();
    if !context.trim().is_empty() {
        messages.push(json!({"role":"system","content":format!("Use this recent transcript context to resolve names and wording while transcribing the audio. Do not repeat this context. Context:\n{}", context)}));
    }
    messages.push(json!({"role":"user","content":[{"type":"input_audio","input_audio":{"data":format!("data:audio/ogg;base64,{audio}")}}]}));
    let body = json!({
        "model": state.cfg.caption_correction_model,
        "messages": messages,
        "stream": false,
        "asr_options": {"enable_itn": false}
    });
    let response = state
        .http
        .post(format!("{}/chat/completions", url.trim_end_matches('/')))
        .timeout(std::time::Duration::from_secs(90))
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
        .map_err(|_| "Qwen caption correction request failed".to_string())?;
    if !response.status().is_success() {
        tracing::warn!("Qwen caption correction returned {}", response.status());
        return Err("Qwen caption correction failed".into());
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "Qwen correction response was invalid".to_string())?;
    let text = response_text(&payload).trim().to_string();
    if text.is_empty() {
        Err("Qwen returned no corrected caption".into())
    } else {
        Ok(text)
    }
}

fn response_text(payload: &Value) -> String {
    let content = &payload["choices"][0]["message"]["content"];
    content.as_str().map(str::to_string).unwrap_or_else(|| {
        content
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<String>()
            })
            .unwrap_or_default()
    })
}

const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(120);
async fn transcribe_audio_chunk(
    state: &Engine,
    ogg: &[u8],
    context: &str,
) -> Result<String, String> {
    woom_audio::validate_ogg(ogg, 120).map_err(|error| error.to_string())?;
    let mut primary_error = None;
    if let (Some(url), Some(model)) = (
        state.cfg.qwen_url.as_deref(),
        Some(state.cfg.asr_model.as_str()),
    ) {
        match call_qwen_asr(state, url, model, ogg, context).await {
            Ok(text) => return Ok(text),
            Err(error) => primary_error = Some(error),
        }
    }
    if let (Some(url), Some(key)) = (
        state.cfg.deepseek_url.as_deref(),
        state.cfg.deepseek_api_key.as_deref(),
    ) {
        tracing::warn!("primary post-meeting ASR failed; trying DeepSeek fallback");
        return call_deepseek_asr(state, url, key, ogg).await;
    }
    Err(primary_error.unwrap_or_else(|| "post-meeting ASR is not configured".into()))
}

async fn call_qwen_asr(
    state: &Engine,
    base_url: &str,
    model: &str,
    ogg: &[u8],
    context: &str,
) -> Result<String, String> {
    let audio = base64::engine::general_purpose::STANDARD.encode(ogg);
    let mut body = json!({
        "model": model,
        "messages": [{
            "role": "user",
            "content": [{
                "type": "input_audio",
                "input_audio": { "data": format!("data:audio/ogg;base64,{audio}") }
            }]
        }],
        "stream": false
    });
    if !context.is_empty() {
        body["messages"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"role":"system","content":context}));
    }
    let mut request = state
        .http
        .post(format!(
            "{}/chat/completions",
            base_url.trim_end_matches('/')
        ))
        .timeout(TRANSCRIBE_TIMEOUT)
        .json(&body);
    if let Some(key) = state.cfg.qwen_api_key.as_deref() {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Qwen audio transcription request failed".to_string())?;
    if !response.status().is_success() {
        tracing::warn!("Qwen audio transcription returned {}", response.status());
        return Err("Qwen audio transcription failed".into());
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "Qwen audio transcription response was invalid".to_string())?;
    transcription_response_text(&payload).ok_or_else(|| "Qwen returned no transcript".into())
}

async fn call_deepseek_asr(
    state: &Engine,
    base_url: &str,
    api_key: &str,
    ogg: &[u8],
) -> Result<String, String> {
    let boundary = format!("woom-{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::with_capacity(ogg.len() + 512);
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.ogg\"\r\nContent-Type: audio/ogg\r\n\r\n").as_bytes());
    body.extend_from_slice(ogg);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = state
        .http
        .post(format!("{}/tools/asr", base_url.trim_end_matches('/')))
        .timeout(TRANSCRIBE_TIMEOUT)
        .bearer_auth(api_key)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|_| "DeepSeek audio transcription request failed".to_string())?;
    if !response.status().is_success() {
        tracing::warn!(
            "DeepSeek audio transcription returned {}",
            response.status()
        );
        return Err("DeepSeek audio transcription failed".into());
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "DeepSeek audio transcription response was invalid".to_string())?;
    transcription_response_text(&payload).ok_or_else(|| "DeepSeek returned no transcript".into())
}

fn transcription_response_text(payload: &Value) -> Option<String> {
    if let Some(text) = payload["text"].as_str() {
        return Some(text.trim().to_string());
    }
    let content = &payload["choices"].as_array()?.first()?["message"]["content"];
    let text = if let Some(text) = content.as_str() {
        text.to_string()
    } else {
        let parts = content.as_array()?;
        if !parts.is_empty() && !parts.iter().any(|part| part["text"].is_string()) {
            return None;
        }
        parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect()
    };
    let text = text.trim().to_string();
    // A well-formed empty transcript means no speech, not a provider failure.
    Some(text)
}
