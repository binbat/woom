//! Caption-time AI providers. Cloud credentials stay in the WOOM process;
//! caption-bot only transports Ogg/Opus audio and caption text.

use axum::{
    extract::{
        ws::{Message as ClientFrame, WebSocket, WebSocketUpgrade},
        State,
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::header, Message as ProviderFrame},
};

use crate::api::AppState;

pub async fn stream_asr(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Some(response) = crate::api::caption_token_error(&state, &headers) {
        return response;
    }
    upgrade
        .max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| serve_asr(socket, state))
        .into_response()
}

async fn serve_asr(mut client: WebSocket, state: AppState) {
    let Some(Ok(ClientFrame::Text(start))) = client.recv().await else {
        return;
    };
    let Ok(options) = serde_json::from_str::<Value>(&start) else {
        let _ = client
            .send(ClientFrame::Text(
                json!({"type":"error","message":"invalid start message"})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };
    if options["type"] != "start"
        || options["sampleRate"] != 48000
        || options["channels"] != 1
        || options["format"] != "ogg/opus"
    {
        let _ = client
            .send(ClientFrame::Text(
                json!({"type":"error","message":"need Ogg/Opus 48 kHz mono"})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    }
    let qwen = open_qwen_stream(&state).await;
    let (mut provider, qwen_task_id, qwen_mode) = match qwen {
        Ok((provider, task_id)) => (provider, Some(task_id), true),
        Err(error) => {
            tracing::warn!("Qwen realtime unavailable; trying sherpa fallback: {error}");
            let Some(url) = state.cfg.caption_stt_fallback_ws_url.as_deref() else {
                let _ = client
                    .send(ClientFrame::Text(
                        json!({"type":"error","message":"ASR provider unavailable"})
                            .to_string()
                            .into(),
                    ))
                    .await;
                return;
            };
            match connect_async(url).await {
                Ok((mut provider, _)) => {
                    if provider
                        .send(ProviderFrame::Text(start.to_string().into()))
                        .await
                        .is_err()
                    {
                        let _ = client
                            .send(ClientFrame::Text(
                                json!({"type":"error","message":"ASR fallback unavailable"})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        return;
                    }
                    match tokio::time::timeout(std::time::Duration::from_secs(10), provider.next())
                        .await
                    {
                        Ok(Some(Ok(ProviderFrame::Text(ready))))
                            if serde_json::from_str::<Value>(&ready)
                                .ok()
                                .is_some_and(|v| v["type"] == "ready") =>
                        {
                            (provider, None, false)
                        }
                        _ => {
                            let _ = client
                                .send(ClientFrame::Text(
                                    json!({"type":"error","message":"ASR fallback unavailable"})
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            return;
                        }
                    }
                }
                Err(_) => {
                    let _ = client
                        .send(ClientFrame::Text(
                            json!({"type":"error","message":"ASR provider unavailable"})
                                .to_string()
                                .into(),
                        ))
                        .await;
                    return;
                }
            }
        }
    };
    if client
        .send(ClientFrame::Text(
            json!({"type":"ready"}).to_string().into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let mut current_text = String::new();
    loop {
        tokio::select! {
            incoming = client.recv() => {
                match incoming {
                    Some(Ok(ClientFrame::Binary(bytes))) => {
                        let frame = ProviderFrame::Binary(bytes);
                        if provider.send(frame).await.is_err() { break; }
                    }
                    Some(Ok(ClientFrame::Text(text))) => {
                        if serde_json::from_str::<Value>(&text).ok().is_some_and(|v| v["type"] == "stop") {
                            if qwen_mode {
                                let task_id = qwen_task_id.as_deref().unwrap_or_default();
                                let _ = provider.send(ProviderFrame::Text(json!({"header":{"action":"finish-task","task_id":task_id,"streaming":"duplex"},"payload":{"input":{}}}).to_string().into())).await;
                            } else {
                                let _ = provider.send(ProviderFrame::Text(text.to_string().into())).await;
                            }
                            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                                loop {
                                    let Some(Ok(frame)) = provider.next().await else { break };
                                    let ProviderFrame::Text(frame) = frame else { continue };
                                    let Ok(event) = serde_json::from_str::<Value>(&frame) else { continue };
                                    if !qwen_mode {
                                        match event["type"].as_str().unwrap_or_default() {
                                            "done" => break,
                                            "partial" => current_text = event["text"].as_str().unwrap_or_default().to_string(),
                                            "final" => current_text.clear(),
                                            _ => {}
                                        }
                                        if client.send(ClientFrame::Text(frame.to_string().into())).await.is_err() { break; }
                                        continue;
                                    }
                                    let name = event["header"]["event"].as_str().unwrap_or_default();
                                    if name == "task-finished" || name == "task-failed" { break; }
                                    if name != "result-generated" { continue; }
                                    let sentence = &event["payload"]["output"]["sentence"];
                                    if sentence["heartbeat"] == true { continue; }
                                    let text = sentence["text"].as_str().unwrap_or_default().trim();
                                    if text.is_empty() { continue; }
                                    current_text = text.to_string();
                                    let kind = if sentence["sentence_end"] == true { "final" } else { "partial" };
                                    if client.send(ClientFrame::Text(json!({"type":kind,"text":text}).to_string().into())).await.is_err() { break; }
                                    if kind == "final" { current_text.clear(); }
                                }
                            }).await;
                            if !current_text.is_empty() {
                                let _ = client.send(ClientFrame::Text(json!({"type":"final","text":current_text}).to_string().into())).await;
                            }
                            let _ = client.send(ClientFrame::Text(json!({"type":"done"}).to_string().into())).await;
                            break;
                        }
                    }
                    Some(Ok(ClientFrame::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
            response = provider.next() => {
                match response {
                    Some(Ok(ProviderFrame::Text(text))) if qwen_mode => {
                        let Ok(event) = serde_json::from_str::<Value>(&text) else { continue };
                        let name = event["header"]["event"].as_str().unwrap_or_default();
                        if name == "task-failed" { break; }
                        if name == "task-finished" {
                            if !current_text.is_empty() {
                                let _ = client.send(ClientFrame::Text(json!({"type":"final","text":current_text}).to_string().into())).await;
                                current_text.clear();
                            }
                            break;
                        }
                        if name != "result-generated" { continue; }
                        let sentence = &event["payload"]["output"]["sentence"];
                        if sentence["heartbeat"] == true { continue; }
                        let text = sentence["text"].as_str().unwrap_or_default().trim();
                        if text.is_empty() { continue; }
                        current_text = text.to_string();
                        let kind = if sentence["sentence_end"] == true { "final" } else { "partial" };
                        if client.send(ClientFrame::Text(json!({"type":kind,"text":text}).to_string().into())).await.is_err() { break; }
                        if kind == "final" { current_text.clear(); }
                    }
                    Some(Ok(ProviderFrame::Text(text))) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            match value["type"].as_str().unwrap_or_default() {
                                "partial" => current_text = value["text"].as_str().unwrap_or_default().to_string(),
                                "final" => current_text.clear(),
                                _ => {}
                            }
                        }
                        if client.send(ClientFrame::Text(text.to_string().into())).await.is_err() { break; }
                    }
                    Some(Ok(ProviderFrame::Binary(bytes))) => {
                        if client.send(ClientFrame::Binary(bytes)).await.is_err() { break; }
                    }
                    Some(Ok(ProviderFrame::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    let _ = provider.close(None).await;
}

async fn open_qwen_stream(
    state: &AppState,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        String,
    ),
    String,
> {
    let key = state
        .cfg
        .minutes_api_key
        .as_deref()
        .ok_or("QWEN_API_KEY is not configured")?;
    let url = state.cfg.realtime_asr_ws_url.clone().unwrap_or_else(|| {
        if let Some(base) = state.cfg.minutes_url.as_deref() {
            if let Ok(parsed) = reqwest::Url::parse(base) {
                if let Some(host) = parsed.host_str() {
                    return format!("wss://{host}/api-ws/v1/inference");
                }
            }
        }
        "wss://dashscope.aliyuncs.com/api-ws/v1/inference".to_string()
    });
    let mut request = url
        .into_client_request()
        .map_err(|_| "invalid Qwen realtime URL")?;
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("bearer {key}")
            .parse()
            .map_err(|_| "invalid Qwen API key header")?,
    );
    let (mut ws, _) = connect_async(request)
        .await
        .map_err(|_| "connect Qwen realtime websocket")?;
    let task_id = uuid::Uuid::new_v4().simple().to_string();
    ws.send(ProviderFrame::Text(json!({
        "header":{"action":"run-task","task_id":task_id,"streaming":"duplex"},
        "payload":{"task_group":"audio","task":"asr","function":"recognition","model":state.cfg.realtime_asr_model,
        "parameters":{"sample_rate":48000,"format":"opus"},"input":{}}
    }).to_string().into())).await.map_err(|_| "start Qwen realtime task")?;
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(15), ws.next())
            .await
            .map_err(|_| "Qwen realtime task start timed out")?
            .ok_or("Qwen realtime connection closed")?
            .map_err(|_| "Qwen realtime task failed to start")?;
        if let ProviderFrame::Text(text) = frame {
            let event: Value =
                serde_json::from_str(&text).map_err(|_| "invalid Qwen realtime event")?;
            match event["header"]["event"].as_str().unwrap_or_default() {
                "task-started" => return Ok((ws, task_id)),
                "task-failed" => return Err("Qwen realtime task failed to start".into()),
                _ => {}
            }
        }
    }
}

pub async fn translate(state: &AppState, text: &str, language: &str) -> Result<String, String> {
    let (Some(url), Some(key)) = (
        state.cfg.minutes_url.as_deref(),
        state.cfg.minutes_api_key.as_deref(),
    ) else {
        return Err("Qwen translation is not configured".into());
    };
    let model = state.cfg.minutes_model.as_deref().unwrap_or("qwen-plus");
    let primary = chat_completion(state, url, key, model, text, language).await;
    match primary {
        Ok(text) => Ok(text),
        Err(error) => {
            let (Some(fallback_url), Some(fallback_key)) = (
                state.cfg.minutes_fallback_url.as_deref(),
                state.cfg.minutes_fallback_api_key.as_deref(),
            ) else {
                return Err(error);
            };
            tracing::warn!("primary live translation provider failed; trying fallback");
            chat_completion(
                state,
                fallback_url,
                fallback_key,
                state
                    .cfg
                    .minutes_fallback_model
                    .as_deref()
                    .unwrap_or("deepseek-chat"),
                text,
                language,
            )
            .await
        }
    }
}

async fn chat_completion(
    state: &AppState,
    base_url: &str,
    key: &str,
    model: &str,
    text: &str,
    language: &str,
) -> Result<String, String> {
    let response = state.http
        .post(format!("{}/chat/completions", base_url.trim_end_matches('/')))
        .timeout(std::time::Duration::from_secs(30))
        .bearer_auth(key)
        .json(&json!({
            "model": model,
            "messages": [
                {"role":"system","content":format!("Translate this meeting caption into {language}. Preserve names and meaning. Return only the translation.")},
                {"role":"user","content":text}
            ],
            "stream": false
        }))
        .send().await.map_err(|_| "translation provider request failed".to_string())?;
    if !response.status().is_success() {
        tracing::warn!(
            "caption translation provider returned {}",
            response.status()
        );
        return Err("translation provider returned an error".into());
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "translation response was invalid".to_string())?;
    let content = response_text(&body).trim().to_string();
    if content.is_empty() {
        Err("translation response contained no text".into())
    } else {
        Ok(content)
    }
}

pub async fn correct_audio(state: &AppState, ogg: &[u8], context: &str) -> Result<String, String> {
    woom_audio::validate_ogg(ogg, 30).map_err(|error| error.to_string())?;
    let (Some(url), Some(key)) = (
        state.cfg.minutes_url.as_deref(),
        state.cfg.minutes_api_key.as_deref(),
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
