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
    let settings = woom_config::AiConfig {
        qwen_api_key: Some("secret-key".into()),
        ..Default::default()
    };
    let cfg = Config::from_unified(settings).unwrap();
    assert!(!format!("{cfg:?}").contains("secret-key"));
    let settings = woom_config::AiConfig {
        ollama_url: Some("http://localhost:11434".into()),
        ..Default::default()
    };
    assert!(Config::from_unified(settings).is_err());
}

#[test]
fn text_overrides_do_not_change_speech_credentials() {
    let settings = woom_config::AiConfig {
        minutes_url: Some("https://text.example/v1".into()),
        minutes_model: Some("text-model".into()),
        minutes_api_key: Some("text-secret".into()),
        qwen_api_key: Some("speech-secret".into()),
        deepseek_api_key: Some("speech-fallback-secret".into()),
        minutes_fallback_api_key: Some("text-fallback-secret".into()),
        ..Default::default()
    };
    let cfg = Config::from_unified(settings).unwrap();
    assert_eq!(cfg.minutes_api_key.as_deref(), Some("text-secret"));
    assert_eq!(cfg.qwen_api_key.as_deref(), Some("speech-secret"));
    assert_eq!(
        cfg.qwen_url.as_deref(),
        Some("https://dashscope.aliyuncs.com/compatible-mode/v1")
    );
    assert_eq!(
        cfg.deepseek_api_key.as_deref(),
        Some("speech-fallback-secret")
    );
}

#[tokio::test]
async fn slow_primary_correction_leaves_time_for_fallback() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    let providers = serve(
        Router::new()
            .route(
                "/slow/transcribe",
                post(|| async {
                    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                    Json(json!({"text":"too late"}))
                }),
            )
            .route(
                "/fallback/transcribe",
                post(move || {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"text":"fallback correction"}))
                    }
                }),
            ),
    )
    .await;
    let gateway = serve(
        router(
            Engine::new(Config {
                corrector_url: Some(format!("{}/slow", providers.url)),
                corrector_fallback_url: Some(format!("{}/fallback", providers.url)),
                ..Config::default()
            }),
            TOKEN.into(),
        )
        .unwrap(),
    )
    .await;
    let client = Client::new(Config::default(), Some(&gateway.url), Some(TOKEN));
    assert_eq!(
        client.correct(AUDIO, "").await.unwrap(),
        "fallback correction"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn meeting_vocabulary_is_reused_updated_isolated_and_deleted() {
    let requests: Arc<Mutex<Vec<Value>>> = Default::default();
    let capture = requests.clone();
    let provider = serve(Router::new().route(
        "/api/v1/services/audio/asr/customization",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let capture = capture.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer speech-key");
                assert_eq!(body["model"], "speech-biasing");
                if body["input"]["action"] != "delete_vocabulary" {
                    assert_eq!(body["input"]["vocabulary"][0]["weight"], 2);
                }
                let mut requests = capture.lock().unwrap();
                let id = format!("vocabulary-{}", requests.len());
                requests.push(body);
                Json(json!({"output":{"vocabulary_id":id}}))
            }
        }),
    ))
    .await;
    let gateway = serve(
        router(
            Engine::new(Config {
                qwen_url: Some(provider.url.clone()),
                qwen_api_key: Some("speech-key".into()),
                ..Config::default()
            }),
            TOKEN.into(),
        )
        .unwrap(),
    )
    .await;
    let client = Client::new(Config::default(), Some(&gateway.url), Some(TOKEN));
    for (id, words) in [
        ("meeting-a", vec!["WOOM"]),
        ("meeting-a", vec!["WOOM"]),
        ("meeting-b", vec!["Live777"]),
        ("meeting-a", vec!["Paraformer"]),
        ("meeting-a", vec![]),
    ] {
        client
            .set_keywords(SpeechHints {
                meeting_id: id.into(),
                keywords: words.into_iter().map(str::to_string).collect(),
            })
            .await
            .unwrap();
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0]["input"]["action"], "create_vocabulary");
    assert_eq!(requests[1]["input"]["action"], "create_vocabulary");
    assert_eq!(requests[2]["input"]["action"], "update_vocabulary");
    assert_eq!(requests[2]["input"]["vocabulary_id"], "vocabulary-0");
    assert_eq!(requests[3]["input"]["action"], "delete_vocabulary");
}

#[tokio::test]
async fn vocabulary_survives_restart_reaches_qwen_ws_and_is_pruned() {
    let requests: Arc<Mutex<Vec<Value>>> = Default::default();
    let capture = requests.clone();
    let (starts, mut received) = tokio::sync::mpsc::unbounded_channel();
    let provider = serve(
        Router::new()
            .route(
                "/api/v1/services/audio/asr/customization",
                post(move |Json(body): Json<Value>| {
                    let capture = capture.clone();
                    async move {
                        capture.lock().unwrap().push(body);
                        Json(json!({"output":{"vocabulary_id":"persisted-table"}}))
                    }
                }),
            )
            .route(
                "/ws",
                get(move |ws: WebSocketUpgrade| {
                    let starts = starts.clone();
                    async move {
                        ws.on_upgrade(move |mut socket| async move {
                            let Some(Ok(Message::Text(start))) = socket.recv().await else {
                                panic!("no start")
                            };
                            starts
                                .send(serde_json::from_str::<Value>(&start).unwrap())
                                .unwrap();
                            socket
                                .send(Message::Text(
                                    json!({"header":{"event":"task-started"}})
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .unwrap();
                            while let Some(Ok(message)) = socket.recv().await {
                                if let Message::Text(stop) = message {
                                    if stop.contains("finish-task") {
                                        let _ = socket
                                            .send(Message::Text(
                                                json!({"header":{"event":"task-finished"}})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await;
                                        break;
                                    }
                                }
                            }
                        })
                    }
                }),
            ),
    )
    .await;
    let path = std::env::temp_dir().join(format!("woom-vocabulary-{}.json", uuid::Uuid::new_v4()));
    let config = Config {
        qwen_url: Some(provider.url.clone()),
        qwen_api_key: Some("speech-key".into()),
        realtime_asr_ws_url: Some(format!("{}/ws", provider.url.replace("http:", "ws:"))),
        vocabulary_file: Some(path.clone()),
        corrector_url: None,
        ..Config::default()
    };
    let hints = SpeechHints {
        meeting_id: "meeting-a".into(),
        keywords: vec!["WOOM".into()],
    };
    {
        let engine = Engine::new(config.clone());
        engine.set_keywords(hints.clone()).await.unwrap();
    }
    let engine = Engine::new(config.clone());
    // Restart must reuse the existing cloud table rather than leak another one.
    engine.set_keywords(hints).await.unwrap();
    assert_eq!(requests.lock().unwrap().len(), 1);
    let gateway = serve(router(engine.clone(), TOKEN.into()).unwrap()).await;
    for meeting in ["meeting-a", "meeting-b"] {
        let mut request = format!("{}/v1/asr", gateway.url.replace("http:", "ws:"))
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        let (mut ws, _) = connect_async(request).await.unwrap();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(json!({"type":"start","sampleRate":48000,"channels":1,"format":"ogg/opus","meetingId":meeting}).to_string().into())).await.unwrap();
        let start = tokio::time::timeout(std::time::Duration::from_secs(3), received.recv())
            .await
            .unwrap()
            .unwrap();
        let expected = if meeting == "meeting-a" {
            json!("persisted-table")
        } else {
            Value::Null
        };
        assert_eq!(start["payload"]["parameters"]["vocabulary_id"], expected);
        ws.next().await.unwrap().unwrap(); // ready
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            json!({"type":"stop"}).to_string().into(),
        ))
        .await
        .unwrap();
        ws.next().await.unwrap().unwrap(); // done
    }
    let client = Client::new(Config::default(), Some(&gateway.url), Some(TOKEN));
    client.prune_keywords(&["meeting-b".into()]).await.unwrap();
    assert_eq!(
        requests.lock().unwrap()[1]["input"]["action"],
        "delete_vocabulary"
    );
    assert!(Engine::new(config)
        .vocabulary_id("meeting-a")
        .await
        .is_none());
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn empty_transcripts_are_successful_without_fallback_but_malformed_responses_are_not() {
    for content in [
        json!(""),
        json!(" \n"),
        json!([]),
        json!([{"text":""}]),
        Value::Null,
    ] {
        let fallback_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits = fallback_hits.clone();
        let valid = !content.is_null();
        let provider = serve(
            Router::new()
                .route(
                    "/chat/completions",
                    post(move || {
                        let content = content.clone();
                        async move { Json(json!({"choices":[{"message":{"content":content}}]})) }
                    }),
                )
                .route(
                    "/tools/asr",
                    post(move || {
                        let hits = hits.clone();
                        async move {
                            hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            Json(json!({"text":"fallback speech"}))
                        }
                    }),
                ),
        )
        .await;
        let config = Config {
            qwen_url: Some(provider.url.clone()),
            deepseek_url: Some(provider.url.clone()),
            deepseek_api_key: Some("mock-key".into()),
            ..Config::default()
        };
        let gateway = serve(router(Engine::new(config.clone()), TOKEN.into()).unwrap()).await;
        let local = Client::new(config, None, None);
        let remote = Client::new(Config::default(), Some(&gateway.url), Some(TOKEN));
        for client in [local, remote] {
            assert_eq!(
                client.transcribe(AUDIO).await.unwrap(),
                if valid { "" } else { "fallback speech" }
            );
        }
        assert_eq!(
            fallback_hits.load(std::sync::atomic::Ordering::SeqCst),
            if valid { 0 } else { 2 }
        );
    }
    let provider =
        serve(Router::new().route("/tools/asr", post(|| async { Json(json!({"text":""})) }))).await;
    let engine = Engine::new(Config {
        deepseek_url: Some(provider.url.clone()),
        deepseek_api_key: Some("mock-key".into()),
        ..Config::default()
    });
    assert_eq!(engine.transcribe(AUDIO).await.unwrap(), "");
}

#[tokio::test]
async fn sentence_offsets_survive_second_pass_revisions() {
    let model = serve(Router::new().route(
        "/",
        get(|ws: WebSocketUpgrade| async {
            ws.on_upgrade(|mut socket| async move {
                socket.recv().await.unwrap().unwrap();
                socket
                    .send(Message::Text(json!({"type":"ready"}).to_string().into()))
                    .await
                    .unwrap();
                while let Some(Ok(message)) = socket.recv().await {
                    if let Message::Text(stop) = message {
                        if stop.contains("stop") {
                            for end in [200, 400] {
                                socket
                                    .send(Message::Text(
                                        json!({"type":"final","text":"sentence","endMs":end})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .unwrap();
                            }
                            socket
                                .send(Message::Text(json!({"type":"done"}).to_string().into()))
                                .await
                                .unwrap();
                            break;
                        }
                    }
                }
            })
        }),
    ))
    .await;
    let offline = serve(Router::new().route(
        "/transcribe",
        post(|| async { Json(json!({"text":"revised sentence"})) }),
    ))
    .await;
    let gateway = serve(
        router(
            Engine::new(Config {
                caption_stt_provider: CaptionSttProvider::Sherpa,
                caption_stt_fallback_ws_url: Some(model.url.replace("http:", "ws:")),
                corrector_url: Some(offline.url.clone()),
                ..Config::default()
            }),
            TOKEN.into(),
        )
        .unwrap(),
    )
    .await;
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
    ws.next().await.unwrap().unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(
        AUDIO.to_vec().into(),
    ))
    .await
    .unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        "{\"type\":\"stop\"}".into(),
    ))
    .await
    .unwrap();
    let mut originals = std::collections::HashMap::new();
    let mut revised = 0;
    while let Some(Ok(frame)) = ws.next().await {
        let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        match event["type"].as_str().unwrap() {
            "final" => {
                originals.insert(
                    event["segmentId"].as_str().unwrap().to_string(),
                    event["startMs"].as_u64().unwrap(),
                );
            }
            "revised" => {
                assert_eq!(
                    event["startMs"].as_u64(),
                    originals.get(event["segmentId"].as_str().unwrap()).copied()
                );
                revised += 1;
            }
            "done" => break,
            _ => {}
        }
    }
    let mut times = originals.values().copied().collect::<Vec<_>>();
    times.sort();
    assert_eq!(times, vec![0, 200]);
    assert_eq!(revised, 2);
}

#[tokio::test]
async fn remote_usage_preserves_context_tokens_actual_model_and_price_snapshot() {
    let upstream=serve(Router::new().route("/chat/completions",post(||async {Json(json!({"id":"provider-request","model":"actual-model","choices":[{"message":{"content":"result"}}],"usage":{"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":40}}}))}))).await;
    let path = std::env::temp_dir().join(format!("woom-usage-test-{}.json", uuid::Uuid::new_v4()));
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![woom_usage::Rate {
            id: "price-v1".into(),
            provider: "qwen".into(),
            model: "actual-model".into(),
            feature: "minutes".into(),
            metric: "input.uncached.tokens".into(),
            currency: "CNY".into(),
            unit_quantity: 1000,
            unit_cost_nanos: 1_000_000_000,
        }])
        .unwrap(),
    )
    .unwrap();
    let engine = Engine::new(Config {
        usage_database: Some(":memory:".into()),
        usage_rates_file: Some(path.to_string_lossy().into()),
        qwen_url: Some(upstream.url.clone()),
        minutes_url: Some(upstream.url.clone()),
        minutes_model: Some("requested-model".into()),
        ..Default::default()
    });
    let server = serve(router(engine, TOKEN.into()).unwrap()).await;
    let client = Client::new(Config::default(), Some(&server.url), Some(TOKEN)).scoped(
        woom_usage::Context {
            resource_id: "meeting-one".into(),
            participant_id: "speaker".into(),
            purpose: "minutes".into(),
            ..Default::default()
        },
        "minutes",
    );
    assert_eq!(client.complete("system", "user").await.unwrap(), "result");
    let page = client.usage_page(0).await.unwrap();
    assert_eq!(page.records.len(), 1);
    let r = &page.records[0];
    assert_eq!(r.context.resource_id, "meeting-one");
    assert_eq!(r.model, "actual-model");
    assert_eq!(r.provider_request_id, "provider-request");
    assert_eq!(r.measurements["input.uncached.tokens"], 60);
    assert_eq!(r.costs[0].amount_nanos, "60000000");
    assert_eq!(r.costs[0].rate.id, "price-v1");
    assert!(!serde_json::to_string(r).unwrap().contains("system"));
    assert!(client
        .usage_page(page.cursor)
        .await
        .unwrap()
        .records
        .is_empty());
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn selected_models_cross_remote_boundary_isolate_stages_and_meter_versions() {
    let upstream = serve(Router::new().route("/chat/completions", post(|Json(body): Json<Value>| async move {
        Json(json!({"model":body["model"],"choices":[{"message":{"content":body["model"]}}],"usage":{"prompt_tokens":10,"completion_tokens":2}}))
    }))).await;
    let cfg = Config {
        usage_database: Some(":memory:".into()),
        qwen_url: Some(upstream.url.clone()),
        qwen_api_key: Some("qwen-test-secret".into()),
        minutes_url: Some(upstream.url.clone()),
        minutes_model: Some("primary-model".into()),
        minutes_fallback_url: Some(upstream.url.clone()),
        minutes_fallback_model: Some("secondary-model".into()),
        minutes_fallback_api_key: Some("fallback-test-secret".into()),
        deepseek_url: Some(upstream.url.clone()),
        deepseek_api_key: Some("deepseek-test-secret".into()),
        ..Default::default()
    };
    let gateway = serve(router(Engine::new(cfg.clone()), TOKEN.into()).unwrap()).await;
    for client in [
        Client::new(cfg, None, None),
        Client::new(Config::default(), Some(&gateway.url), Some(TOKEN)),
    ] {
        let catalog = client.catalog().await.unwrap();
        let serialized = serde_json::to_string(&catalog).unwrap();
        assert!(!serialized.contains("secret"));
        assert!(!serialized.contains(&upstream.url));
        assert!(Selection {
            minutes: "arbitrary-model".into(),
            ..Default::default()
        }
        .validate(&catalog)
        .is_err());
        let selected = client
            .selected(
                Selection {
                    minutes: "secondary".into(),
                    cleanup: "primary".into(),
                    translation: "deepseek".into(),
                    transcription: "deepseek".into(),
                    ..Default::default()
                },
                7,
            )
            .unwrap();
        let context = woom_usage::Context {
            resource_id: "meeting".into(),
            purpose: "minutes".into(),
            ..Default::default()
        };
        assert_eq!(
            selected
                .scoped(context.clone(), "minutes")
                .complete("system", "user")
                .await
                .unwrap(),
            "secondary-model"
        );
        assert_eq!(
            selected
                .scoped(context.clone(), "cleanup")
                .complete("system", "user")
                .await
                .unwrap(),
            "primary-model"
        );
        assert_eq!(
            selected
                .scoped(context, "translation")
                .translate("text", "en")
                .await
                .unwrap(),
            "deepseek-chat"
        );
        // Selecting transcription must not remove Qwen speech/text configuration.
        assert_eq!(
            client
                .scoped(Default::default(), "minutes")
                .complete("system", "user")
                .await
                .unwrap(),
            "primary-model"
        );
        let page = selected.usage_page(0).await.unwrap();
        assert_eq!(
            page.records
                .iter()
                .filter(|r| r.context.purpose == "minutes:ai-v7")
                .count(),
            3
        );
        assert!(page
            .records
            .iter()
            .any(|r| r.model == "secondary-model" && r.feature == "minutes"));
        assert!(page
            .records
            .iter()
            .any(|r| r.model == "deepseek-chat" && r.feature == "translation"));
    }
    let bad = reqwest::Client::new()
        .post(format!("{}/v1/text/completions", gateway.url))
        .bearer_auth(TOKEN)
        .header(
            crate::selection::SELECTION_HEADER,
            r#"{"minutes":"unconfigured"}"#,
        )
        .json(&json!({"system":"s","user":"u"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn utterance_switch_preserves_old_session_and_disables_new_corrections() {
    use tokio_tungstenite::tungstenite::Message as Frame;
    let model = serve(Router::new().route("/", get(recognizer))).await;
    let corrector = Corrector {
        requests: Default::default(),
        text: Some("corrected".into()),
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
                usage_database: Some(":memory:".into()),
                caption_stt_fallback_ws_url: Some(model.url.replace("http:", "ws:")),
                corrector_url: Some(offline.url.clone()),
                local_asr_model: "paraformer-streaming".into(),
                ..Default::default()
            }),
            TOKEN.into(),
        )
        .unwrap(),
    )
    .await;
    let base = Client::new(Config::default(), Some(&gateway.url), Some(TOKEN));
    let context = woom_usage::Context {
        resource_id: "meeting".into(),
        purpose: "realtime_asr".into(),
        ..Default::default()
    };
    let old = base
        .selected(
            Selection {
                realtime_asr: "local".into(),
                correction: "local".into(),
                ..Default::default()
            },
            1,
        )
        .unwrap()
        .scoped(context.clone(), "realtime_asr");
    let new = base
        .selected(
            Selection {
                realtime_asr: "local".into(),
                correction: "off".into(),
                ..Default::default()
            },
            2,
        )
        .unwrap()
        .scoped(context, "realtime_asr");
    let proxy = serve(
        Router::new()
            .route(
                "/{version}",
                get(
                    |axum::extract::Path(version): axum::extract::Path<u8>,
                     State((old, new)): State<(Client, Client)>,
                     ws: WebSocketUpgrade| async move {
                        let client = if version == 1 { old } else { new };
                        ws.on_upgrade(move |socket| async move { client.serve_asr(socket).await })
                    },
                ),
            )
            .with_state((old, new)),
    )
    .await;
    let mut sockets = Vec::new();
    for version in [1, 2] {
        let (mut ws, _) = connect_async(format!("{}/{version}", proxy.url.replace("http:", "ws:")))
            .await
            .unwrap();
        ws.send(Frame::Text(
            json!({"type":"start","sampleRate":48000,"channels":1,"format":"ogg/opus"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let ready = ws.next().await.unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(ready.to_text().unwrap()).unwrap()["type"],
            "ready"
        );
        ws.send(Frame::Binary(AUDIO.to_vec().into())).await.unwrap();
        sockets.push(ws);
    }
    // Finish the new session first; the old session must retain its correction model.
    for (index, mut ws) in sockets.into_iter().enumerate().rev() {
        ws.send(Frame::Text(json!({"type":"stop"}).to_string().into()))
            .await
            .unwrap();
        let mut revised = false;
        while let Some(Ok(frame)) = ws.next().await {
            let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if event["type"] == "revised" {
                revised = true;
                assert_eq!(event["text"], "corrected");
            }
            if event["type"] == "final" {
                assert_eq!(event["deferTranslation"], index == 0);
            }
            if event["type"] == "done" {
                break;
            }
        }
        assert_eq!(revised, index == 0);
    }
    assert_eq!(corrector.requests.lock().unwrap().len(), 1);
    let page = base.usage_page(0).await.unwrap();
    assert_eq!(page.records.len(), 3);
    assert!(page.records.iter().all(|r| r.provider == "local"));
    let realtime: Vec<_> = page
        .records
        .iter()
        .filter(|record| record.feature == "realtime_asr")
        .collect();
    assert_eq!(realtime.len(), 2);
    assert!(realtime.iter().all(|record| {
        record.measurements.contains_key("caption.active.ms")
            && record.measurements["audio.submitted.ms"] > 0
            && record.measurements["audio.input.ms"] == record.measurements["audio.submitted.ms"]
            && record.ended_at_ms >= Some(record.started_at_ms)
    }));
    assert!(page
        .records
        .iter()
        .any(|r| r.context.purpose == "realtime_asr:ai-v2" && r.model == "paraformer-streaming"));
    assert!(page
        .records
        .iter()
        .any(|r| r.context.purpose == "realtime_asr:ai-v1" && r.feature == "caption_correction"));
}

#[tokio::test]
async fn explicit_text_model_does_not_silently_use_fallback() {
    let provider = serve(
        Router::new()
            .route(
                "/primary/chat/completions",
                post(|| async { StatusCode::SERVICE_UNAVAILABLE }),
            )
            .route(
                "/secondary/chat/completions",
                post(|| async { Json(json!({"choices":[{"message":{"content":"fallback"}}]})) }),
            ),
    )
    .await;
    let client = Client::new(
        Config {
            minutes_url: Some(format!("{}/primary", provider.url)),
            minutes_model: Some("primary".into()),
            minutes_fallback_url: Some(format!("{}/secondary", provider.url)),
            minutes_fallback_model: Some("secondary".into()),
            minutes_fallback_api_key: Some("test-key".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .scoped(Default::default(), "minutes");
    assert_eq!(client.complete("s", "u").await.unwrap(), "fallback");
    assert!(client
        .selected(
            Selection {
                minutes: "primary".into(),
                ..Default::default()
            },
            2
        )
        .unwrap()
        .complete("s", "u")
        .await
        .is_err());
    assert_eq!(
        client
            .selected(
                Selection {
                    minutes: "secondary".into(),
                    ..Default::default()
                },
                2
            )
            .unwrap()
            .complete("s", "u")
            .await
            .unwrap(),
        "fallback"
    );
}

#[tokio::test]
async fn transcription_model_selection_skips_the_other_provider_over_remote_http() {
    let provider = serve(Router::new()
        .route("/chat/completions", post(|| async { Json(json!({"model":"qwen-asr","choices":[{"message":{"content":"qwen transcript"}}]})) }))
        .route("/tools/asr", post(|| async { Json(json!({"text":"deepseek transcript"})) }))).await;
    let gateway = serve(
        router(
            Engine::new(Config {
                qwen_url: Some(provider.url.clone()),
                qwen_api_key: Some("qwen-test-key".into()),
                deepseek_url: Some(provider.url.clone()),
                deepseek_api_key: Some("deepseek-test-key".into()),
                ..Default::default()
            }),
            TOKEN.into(),
        )
        .unwrap(),
    )
    .await;
    let client = Client::new(Config::default(), Some(&gateway.url), Some(TOKEN));
    for (id, expected) in [
        ("qwen", "qwen transcript"),
        ("deepseek", "deepseek transcript"),
    ] {
        let selected = client
            .selected(
                Selection {
                    transcription: id.into(),
                    ..Default::default()
                },
                3,
            )
            .unwrap();
        assert_eq!(selected.transcribe(AUDIO).await.unwrap(), expected);
    }
}

#[test]
fn catalog_exposes_each_configured_ai_provider_and_validates_selections() {
    type CatalogCase = (
        &'static str,
        Config,
        &'static [(&'static str, &'static str)],
    );
    let cases: &[CatalogCase] = &[
        (
            "qwen",
            Config {
                qwen_url: Some("https://dashscope.example/v1".into()),
                qwen_api_key: Some("qwen-test-key".into()),
                minutes_url: Some("https://dashscope.example/v1".into()),
                minutes_model: Some("qwen-plus".into()),
                minutes_api_key: Some("qwen-test-key".into()),
                corrector_url: Some("qwen".into()),
                ..Config::default()
            },
            &[
                ("realtimeAsr", "qwen"),
                ("correction", "qwen"),
                ("translation", "qwen"),
                ("transcription", "qwen"),
                ("minutes", "primary"),
                ("cleanup", "primary"),
            ],
        ),
        (
            "deepseek",
            Config {
                deepseek_url: Some("https://deepseek.example/v1".into()),
                deepseek_api_key: Some("deepseek-test-key".into()),
                minutes_fallback_url: Some("https://deepseek.example/v1".into()),
                minutes_fallback_model: Some("deepseek-chat".into()),
                minutes_fallback_api_key: Some("deepseek-test-key".into()),
                ..Config::default()
            },
            &[
                ("translation", "deepseek"),
                ("transcription", "deepseek"),
                ("minutes", "secondary"),
                ("cleanup", "secondary"),
            ],
        ),
        (
            "local",
            Config {
                caption_stt_provider: CaptionSttProvider::Sherpa,
                caption_stt_fallback_ws_url: Some("ws://127.0.0.1:6006".into()),
                corrector_url: Some("http://127.0.0.1:6007".into()),
                ..Config::default()
            },
            &[("realtimeAsr", "local"), ("correction", "local")],
        ),
        (
            "ollama",
            Config {
                ollama_url: Some("http://127.0.0.1:11434".into()),
                ollama_model: Some("qwen3:8b".into()),
                ..Config::default()
            },
            &[
                ("translation", ""),
                ("minutes", "ollama"),
                ("cleanup", "ollama"),
            ],
        ),
    ];

    for (name, config, selections) in cases {
        let catalog = config.catalog();
        for &(stage, id) in *selections {
            let options = catalog
                .get(stage)
                .unwrap_or_else(|| panic!("missing {stage}"));
            assert!(
                options.iter().any(|option| option.id == id),
                "{name} catalog is missing {stage}/{id}: {options:?}"
            );
            let mut selection = Selection::default();
            match stage {
                "realtimeAsr" => selection.realtime_asr = id.into(),
                "correction" => selection.correction = id.into(),
                "translation" => selection.translation = id.into(),
                "transcription" => selection.transcription = id.into(),
                "minutes" => selection.minutes = id.into(),
                "cleanup" => selection.cleanup = id.into(),
                _ => unreachable!(),
            }
            assert!(
                selection.validate(&catalog).is_ok(),
                "invalid {name} selection"
            );
        }
        assert!(
            Selection {
                minutes: "unconfigured-model".into(),
                ..Default::default()
            }
            .validate(&catalog)
            .is_err(),
            "{name} accepted an unconfigured model"
        );
        let serialized = serde_json::to_string(&catalog).unwrap();
        assert!(!serialized.contains("test-key"));
        assert!(!serialized.contains("example"));
    }
}
