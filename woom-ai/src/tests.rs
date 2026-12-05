use super::*;
use axum::{
    extract::{ws::Message, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
const TOKEN: &str = "ai-test-token-0123456789abcdef0123456789";
const AUDIO: &[u8] = include_bytes!("../../tests/fixtures/audio/tone.ogg");
struct Server {
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn serve(app: Router) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    Server {
        url: format!("http://{address}"),
        task: tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    }
}
#[tokio::test]
async fn gateway_requires_auth_and_ollama_works_through_remote_client() {
    let upstream=serve(Router::new().route("/api/chat",post(|Json(body):Json<Value>|async move{
        assert_eq!(body["model"],"local-meeting-model");assert_eq!(body["stream"],false);
        Json(json!({"message":{"content":format!("generated: {}",body["messages"][1]["content"].as_str().unwrap())}}))
    }))).await;
    let config = Config {
        ollama_url: Some(upstream.url.clone()),
        ollama_model: Some("local-meeting-model".into()),
        ..Config::default()
    };
    let server = serve(router(Engine::new(config), TOKEN.into()).unwrap()).await;
    let http = reqwest::Client::new();
    assert_eq!(
        http.get(format!("{}/health", server.url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.get(format!("{}/v1/capabilities", server.url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let client = Client::new(Config::default(), Some(&server.url), Some(TOKEN));
    assert_eq!(
        client
            .complete("minutes", "meeting transcript")
            .await
            .unwrap(),
        "generated: meeting transcript"
    );
    assert_eq!(
        client.translate("字幕", "en").await.unwrap(),
        "generated: 字幕"
    );
    let bad = Client::new(Config::default(), Some(&server.url), Some("wrong"));
    assert!(bad.complete("minutes", "meeting transcript").await.is_err());
}
#[tokio::test]
async fn ollama_failure_falls_back_to_configured_cloud_text_provider() {
    let fallback = serve(Router::new().route(
        "/chat/completions",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer fallback-key");
            assert_eq!(body["model"], "fallback-model");
            Json(json!({"choices":[{"message":{"content":"fallback result"}}]}))
        }),
    ))
    .await;
    let engine = Engine::new(Config {
        ollama_url: Some("http://127.0.0.1:9".into()),
        ollama_model: Some("local".into()),
        minutes_url: Some(fallback.url.clone()),
        minutes_model: Some("fallback-model".into()),
        minutes_api_key: Some("fallback-key".into()),
        ..Config::default()
    });
    assert_eq!(
        engine.complete("minutes", "transcript").await.unwrap(),
        "fallback result"
    );
}
#[derive(Clone)]
struct Corrector {
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
    text: Option<String>,
}
async fn correction(
    State(s): State<Corrector>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let length = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
    let audio = &body[4 + length..];
    woom_audio::validate_ogg(audio, 30).unwrap();
    s.requests.lock().unwrap().push(audio.to_vec());
    match s.text {
        Some(text) => Json(json!({"text":text})).into_response(),
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
async fn recognizer(ws: WebSocketUpgrade) -> axum::response::Response {
    ws.on_upgrade(|mut socket| async move {
        let Some(Ok(Message::Text(_))) = socket.recv().await else {
            panic!("no start")
        };
        socket
            .send(Message::Text(json!({"type":"ready"}).to_string().into()))
            .await
            .unwrap();
        let mut audio = Vec::new();
        while let Some(Ok(message)) = socket.recv().await {
            match message {
                Message::Binary(bytes) => audio.extend_from_slice(&bytes),
                Message::Text(stop) if stop.contains("stop") => {
                    assert_eq!(audio, AUDIO);
                    for event in [
                        json!({"type":"partial","text":"stream"}),
                        json!({"type":"final","text":"streamed"}),
                        json!({"type":"done"}),
                    ] {
                        socket
                            .send(Message::Text(event.to_string().into()))
                            .await
                            .unwrap();
                    }
                    break;
                }
                _ => {}
            }
        }
    })
}
#[tokio::test]
async fn streaming_revisions_reuse_ids_and_release_translation_on_unchanged_empty_or_failed_correction(
) {
    for corrected in [Some("corrected"), Some("streamed"), Some(" "), None] {
        let model = serve(Router::new().route("/", get(recognizer))).await;
        let corrector = Corrector {
            requests: Default::default(),
            text: corrected.map(str::to_string),
        };
        let offline = serve(
            Router::new()
                .route("/transcribe", post(correction))
                .with_state(corrector.clone()),
        )
        .await;
        let config = Config {
            caption_stt_provider: CaptionSttProvider::Sherpa,
            caption_stt_fallback_ws_url: Some(model.url.replace("http:", "ws:")),
            corrector_url: Some(offline.url.clone()),
            ..Config::default()
        };
        let gateway = serve(router(Engine::new(config), TOKEN.into()).unwrap()).await;
        let mut request = format!("{}/v1/asr", gateway.url.replace("http:", "ws:"))
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        let (mut ws, _) = connect_async(request).await.unwrap();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            json!({"type":"start","sampleRate":48000,"channels":1,"format":"ogg/opus"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(ws.next().await.unwrap().unwrap().to_text().unwrap())
                .unwrap()["type"],
            "ready"
        );
        ws.send(tokio_tungstenite::tungstenite::Message::Binary(
            AUDIO.to_vec().into(),
        ))
        .await
        .unwrap();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            json!({"type":"stop"}).to_string().into(),
        ))
        .await
        .unwrap();
        let mut events = Vec::new();
        while let Some(Ok(frame)) = ws.next().await {
            let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            let done = event["type"] == "done";
            events.push(event);
            if done {
                break;
            }
        }
        let final_event = events.iter().find(|e| e["type"] == "final").unwrap();
        let revised = events.iter().find(|e| e["type"] == "revised").unwrap();
        assert_eq!(final_event["deferTranslation"], true);
        assert_eq!(revised["segmentId"], final_event["segmentId"]);
        assert_eq!(
            revised["text"],
            corrected
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("streamed")
        );
        assert_eq!(revised["deferTranslation"], false);
        assert_eq!(corrector.requests.lock().unwrap().len(), 1);
    }
}
#[tokio::test]
async fn public_audio_api_uses_multipart_and_rejects_invalid_audio() {
    let corrector = Corrector {
        requests: Default::default(),
        text: Some("recognized".into()),
    };
    let offline = serve(
        Router::new()
            .route("/transcribe", post(correction))
            .with_state(corrector.clone()),
    )
    .await;
    let gateway = serve(
        router(
            Engine::new(Config {
                corrector_url: Some(offline.url.clone()),
                ..Config::default()
            }),
            TOKEN.into(),
        )
        .unwrap(),
    )
    .await;
    let client = Client::new(Config::default(), Some(&gateway.url), Some(TOKEN));
    assert_eq!(client.correct(AUDIO, "术语").await.unwrap(), "recognized");
    assert!(client.correct(b"not ogg", "").await.is_err());
    assert_eq!(corrector.requests.lock().unwrap().len(), 1);
}
#[test]
fn secrets_are_redacted_and_ollama_config_is_validated() {
    let cfg = Config::from_lookup(|k| match k {
        "QWEN_API_KEY" => Some("secret-key".into()),
        _ => None,
    })
    .unwrap();
    assert!(!format!("{cfg:?}").contains("secret-key"));
    assert!(
        Config::from_lookup(|k| (k == "OLLAMA_URL").then(|| "http://localhost:11434".into()))
            .is_err()
    );
}
