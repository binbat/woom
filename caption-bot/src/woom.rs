//! WOOM HTTP client for the caption contract.
//!
//! Both endpoints are guarded by a static bearer token (the WOOM server's
//! `CAPTION_TOKEN`):
//!
//! - `GET {WOOM_URL}/caption/streams` lists rooms with ongoing meetings and
//!   the participants currently publishing audio. A speaker's `userId` is the
//!   Live777 stream id they publish WHIP under.
//! - `POST {WOOM_URL}/room/{roomId}/caption` submits a caption segment
//!   (`201 Created`). Posts sharing an `id` revise the same segment
//!   client-side: partials of one utterance share an id, the final commits it.

use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct WoomClient {
    http: reqwest::Client,
    /// Base URL without a trailing slash, e.g. `http://localhost:4000`.
    base_url: String,
    caption_token: String,
}

/// Local HTTP service used to revise finalized Zipformer segments.
#[derive(Clone)]
pub struct CaptionCorrector {
    http: reqwest::Client,
    url: String,
    fallback_url: Option<String>,
}

#[derive(Clone)]
pub struct CaptionTranslator {
    http: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    fallback: Option<TranslationProvider>,
}

#[derive(Clone)]
struct TranslationProvider {
    endpoint: String,
    api_key: String,
    model: String,
}

#[derive(Debug, Deserialize)]
struct CorrectedTranscript {
    text: String,
}

#[derive(Debug, Deserialize)]
struct ChatCompletion {
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatMessage,
}

#[derive(Debug, Deserialize)]
struct ChatMessage {
    content: Value,
}

impl CaptionTranslator {
    pub fn new(
        base_url: &str,
        api_key: &str,
        model: &str,
        fallback: Option<(&str, &str, &str)>,
    ) -> Result<Self> {
        anyhow::ensure!(
            base_url.starts_with("http://") || base_url.starts_with("https://"),
            "QWEN_API_BASE_URL must be an http:// or https:// URL"
        );
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(30))
            .build()
            .context("build caption translation HTTP client")?;
        let fallback = fallback
            .map(|(url, key, model)| {
                anyhow::ensure!(
                    url.starts_with("http://") || url.starts_with("https://"),
                    "caption translation fallback URL must use http:// or https://"
                );
                Ok(TranslationProvider {
                    endpoint: format!("{}/chat/completions", url.trim_end_matches('/')),
                    api_key: key.to_string(),
                    model: model.to_string(),
                })
            })
            .transpose()?;
        Ok(Self {
            http,
            endpoint: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            api_key: api_key.to_string(),
            model: model.to_string(),
            fallback,
        })
    }

    pub async fn translate(&self, text: &str, language: &str) -> Result<String> {
        match self
            .translate_at(&self.endpoint, &self.api_key, &self.model, text, language)
            .await
        {
            Ok(value) => Ok(value),
            Err(primary_error) => {
                let Some(fallback) = self.fallback.as_ref() else {
                    return Err(primary_error);
                };
                tracing::warn!("primary live translation provider failed; trying fallback");
                self.translate_at(
                    &fallback.endpoint,
                    &fallback.api_key,
                    &fallback.model,
                    text,
                    language,
                )
                .await
            }
        }
    }

    async fn translate_at(
        &self,
        endpoint: &str,
        api_key: &str,
        model: &str,
        text: &str,
        language: &str,
    ) -> Result<String> {
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(api_key)
            .json(&json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": format!(
                        "Translate the meeting caption into {}. Preserve names and meaning. Return only the translation.",
                        translation_language_name(language)
                    )},
                    { "role": "user", "content": text }
                ],
                "stream": false,
            }))
            .send()
            .await
            .context("send caption translation request")?;
        if !response.status().is_success() {
            return Err(response_error("POST", endpoint, response).await);
        }
        let completion: ChatCompletion = response
            .json()
            .await
            .context("parse caption translation response")?;
        let content = completion
            .choices
            .first()
            .map(|choice| &choice.message.content)
            .ok_or_else(|| anyhow!("translation response has no choices"))?;
        let translated = match content {
            Value::String(value) => value.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<String>(),
            _ => String::new(),
        };
        let translated = translated.trim().to_string();
        anyhow::ensure!(!translated.is_empty(), "translation response was empty");
        Ok(translated)
    }
}

fn translation_language_name(language: &str) -> &str {
    match language {
        "en" => "English",
        "zh-CN" => "Simplified Chinese",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        _ => language,
    }
}

impl CaptionCorrector {
    pub fn new(base_url: &str, fallback_base_url: Option<&str>) -> Result<Self> {
        anyhow::ensure!(
            base_url.starts_with("http://") || base_url.starts_with("https://"),
            "CAPTION_CORRECTOR_URL must be an http:// or https:// URL"
        );
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(90))
            .build()
            .context("build caption corrector HTTP client")?;
        Ok(Self {
            http,
            url: format!("{}/transcribe", base_url.trim_end_matches('/')),
            fallback_url: fallback_base_url
                .map(|url| format!("{}/transcribe", url.trim_end_matches('/'))),
        })
    }

    /// Re-recognize one finalized 16 kHz mono PCM segment without blocking the
    /// live Zipformer audio path.
    pub async fn transcribe(&self, pcm: Vec<u8>, context: &str) -> Result<String> {
        let body = correction_request_body(&pcm, context)?;
        let transcript = match self.transcribe_at(&self.url, body.clone()).await {
            Ok(transcript) => transcript,
            Err(primary_error) => {
                let Some(fallback_url) = self.fallback_url.as_deref() else {
                    return Err(primary_error);
                };
                tracing::warn!("primary caption correction provider failed; trying fallback");
                self.transcribe_at(fallback_url, body).await?
            }
        };
        Ok(transcript.text.trim().to_string())
    }

    async fn transcribe_at(&self, url: &str, body: Vec<u8>) -> Result<CorrectedTranscript> {
        let response = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        if !response.status().is_success() {
            return Err(response_error("POST", url, response).await);
        }
        response
            .json()
            .await
            .with_context(|| format!("parse {url} response body"))
    }
}

fn correction_request_body(pcm: &[u8], context: &str) -> Result<Vec<u8>> {
    let context_bytes = context.as_bytes();
    let context_len =
        u32::try_from(context_bytes.len()).context("caption context exceeds supported length")?;
    let mut body = Vec::with_capacity(4 + context_bytes.len() + pcm.len());
    body.extend_from_slice(&context_len.to_le_bytes());
    body.extend_from_slice(context_bytes);
    body.extend_from_slice(pcm);
    Ok(body)
}

/// Top-level payload of `GET /caption/streams`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct CaptionStreams {
    #[serde(default)]
    pub rooms: Vec<RoomSpeakers>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RoomSpeakers {
    pub room_id: String,
    #[serde(default)]
    pub speakers: Vec<SpeakerInfo>,
    #[serde(default)]
    pub translation_languages: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerInfo {
    pub user_id: String,
    #[serde(default)]
    pub name: String,
}

/// Body of `POST /room/{roomId}/caption`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaptionSegment {
    pub id: String,
    pub user_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub translations: std::collections::HashMap<String, String>,
    pub is_final: bool,
}

impl WoomClient {
    pub fn new(base_url: &str, caption_token: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("build WOOM HTTP client")?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            caption_token: caption_token.to_string(),
        })
    }

    /// Fetch the rooms/speakers currently eligible for captioning.
    ///
    /// Any failure (network, non-200, malformed body) is retryable: the
    /// caller is expected to log and try again on the next poll.
    pub async fn caption_streams(&self) -> Result<Vec<RoomSpeakers>> {
        let url = format!("{}/caption/streams", self.base_url);
        let response = self
            .http
            .get(&url)
            .bearer_auth(&self.caption_token)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        if response.status() != StatusCode::OK {
            return Err(response_error("GET", &url, response).await);
        }
        let streams: CaptionStreams = response
            .json()
            .await
            .with_context(|| format!("parse {url} response body"))?;
        Ok(streams.rooms)
    }

    /// Post one caption segment; expects `201 Created`.
    ///
    /// Failures are logged-and-dropped by the caller: captions are ephemeral
    /// and retrying a stale partial would look worse than skipping it.
    pub async fn post_caption(&self, room_id: &str, segment: &CaptionSegment) -> Result<()> {
        let url = format!("{}/room/{}/caption", self.base_url, room_id);
        let response = self
            .http
            .post(&url)
            .bearer_auth(&self.caption_token)
            .json(segment)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        if response.status() != StatusCode::CREATED {
            return Err(response_error("POST", &url, response).await);
        }
        Ok(())
    }
}

/// Error body snippets are bounded so a misbehaving endpoint cannot flood the logs.
async fn response_error(method: &str, url: &str, response: reqwest::Response) -> anyhow::Error {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let snippet: String = body.chars().take(256).collect();
    anyhow!("{method} {url} -> {status}: {snippet}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn correction_request_body_prefixes_utf8_context() {
        let body = correction_request_body(&[1, 2], "上下文").unwrap();
        let context_len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
        assert_eq!(&body[4..4 + context_len], "上下文".as_bytes());
        assert_eq!(&body[4 + context_len..], &[1, 2]);
    }

    #[tokio::test]
    async fn caption_translation_uses_the_configured_fallback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let count = stream.read(&mut buffer).await.unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                    let Some(headers_end) =
                        request.windows(4).position(|window| window == b"\r\n\r\n")
                    else {
                        continue;
                    };
                    let headers = String::from_utf8_lossy(&request[..headers_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= headers_end + 4 + content_length {
                        break;
                    }
                }
                let response = if index == 0 {
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else {
                    let body = r#"{"choices":[{"message":{"content":"Bonjour"}}]}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let origin = format!("http://{address}");
        let primary = format!("{origin}/qwen");
        let fallback = format!("{origin}/deepseek");
        let translator = CaptionTranslator::new(
            &primary,
            "qwen-key",
            "qwen-plus",
            Some((&fallback, "deepseek-key", "deepseek-chat")),
        )
        .unwrap();

        assert_eq!(translator.translate("你好", "fr").await.unwrap(), "Bonjour");
        task.abort();
    }

    #[test]
    fn parses_caption_streams_contract_example() {
        let body = r#"{"rooms":[{"roomId":"123-456-789","speakers":[{"userId":"<uuid>","name":"Alice"}],"translationLanguages":["en","zh-CN"]}]}"#;
        let streams: CaptionStreams = serde_json::from_str(body).unwrap();
        assert_eq!(streams.rooms.len(), 1);
        assert_eq!(streams.rooms[0].room_id, "123-456-789");
        assert_eq!(streams.rooms[0].translation_languages, ["en", "zh-CN"]);
        assert_eq!(
            streams.rooms[0].speakers,
            vec![SpeakerInfo {
                user_id: "<uuid>".to_string(),
                name: "Alice".to_string(),
            }]
        );
    }

    #[test]
    fn parses_empty_rooms_and_missing_speakers() {
        let streams: CaptionStreams = serde_json::from_str(r#"{"rooms":[]}"#).unwrap();
        assert!(streams.rooms.is_empty());
        let streams: CaptionStreams =
            serde_json::from_str(r#"{"rooms":[{"roomId":"r1"}]}"#).unwrap();
        assert!(streams.rooms[0].speakers.is_empty());
        assert!(streams.rooms[0].translation_languages.is_empty());
    }

    #[test]
    fn caption_segment_serializes_to_contract_json() {
        let segment = CaptionSegment {
            id: "segment-id".to_string(),
            user_id: "user-1".to_string(),
            text: "hello".to_string(),
            translations: std::collections::HashMap::new(),
            is_final: true,
        };
        let json = serde_json::to_value(&segment).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": "segment-id",
                "userId": "user-1",
                "text": "hello",
                "isFinal": true,
            })
        );
    }

    #[test]
    fn base_url_trailing_slash_is_stripped() {
        let client = WoomClient::new("http://localhost:4000/", "token").unwrap();
        assert_eq!(client.base_url, "http://localhost:4000");
    }
}
