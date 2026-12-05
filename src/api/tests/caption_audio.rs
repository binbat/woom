use super::*;
use axum::extract::ws::{Message as Frame, WebSocketUpgrade};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const AUDIO: &[u8] = include_bytes!("../../../tests/fixtures/audio/tone.ogg");

async fn qwen_socket(headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    assert_eq!(headers[header::AUTHORIZATION], "bearer qwen-test");
    upgrade.on_upgrade(|mut socket| async move {
        let Some(Ok(Frame::Text(start))) = socket.recv().await else { panic!("missing provider start") };
        let start: Value = serde_json::from_str(&start).unwrap();
        assert_eq!(start["payload"]["parameters"]["format"], "opus");
        assert_eq!(start["payload"]["parameters"]["sample_rate"], 48000);
        socket.send(Frame::Text(json!({"header":{"event":"task-started"}}).to_string().into())).await.unwrap();
        let mut bytes = Vec::new();
        while let Some(Ok(frame)) = socket.recv().await {
            match frame {
                Frame::Binary(data) => bytes.extend_from_slice(&data),
                Frame::Text(text) if text.contains("finish-task") => {
                    assert_eq!(bytes, AUDIO);
                    socket.send(Frame::Text(json!({"header":{"event":"result-generated"},"payload":{"output":{"sentence":{"text":"recognized","sentence_end":true}}}}).to_string().into())).await.unwrap();
                    socket.send(Frame::Text(json!({"header":{"event":"task-finished"}}).to_string().into())).await.unwrap();
                    break;
                }
                _ => {}
            }
        }
    })
}

async fn sherpa_socket(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|mut socket| async move {
        let Some(Ok(Frame::Text(start))) = socket.recv().await else {
            panic!("missing adapter start")
        };
        let start: Value = serde_json::from_str(&start).unwrap();
        assert_eq!(start["format"], "ogg/opus");
        assert_eq!(start["sampleRate"], 48000);
        socket
            .send(Frame::Text(json!({"type":"ready"}).to_string().into()))
            .await
            .unwrap();
        let Some(Ok(Frame::Binary(bytes))) = socket.recv().await else {
            panic!("missing Ogg audio")
        };
        assert_eq!(bytes.as_ref(), AUDIO);
        let Some(Ok(Frame::Text(stop))) = socket.recv().await else {
            panic!("missing adapter stop")
        };
        assert!(stop.contains("stop"));
        socket
            .send(Frame::Text(
                json!({"type":"final","text":"recognized locally"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        socket
            .send(Frame::Text(json!({"type":"done"}).to_string().into()))
            .await
            .unwrap();
    })
}

#[tokio::test]
async fn streaming_gateway_preserves_ogg_for_qwen_and_sherpa() {
    use woom_ai::CaptionSttProvider;
    for (qwen, provider, remote) in [
        (true, CaptionSttProvider::Qwen, false),
        (false, CaptionSttProvider::Qwen, false),
        (true, CaptionSttProvider::Sherpa, false),
        (true, CaptionSttProvider::Qwen, true),
        (true, CaptionSttProvider::Sherpa, true),
    ] {
        let upstream = serve(
            Router::new()
                .route("/qwen", get(qwen_socket))
                .route("/sherpa", get(sherpa_socket)),
        )
        .await;
        let mut cfg = test_config("http://127.0.0.1:9");
        cfg.caption_token = Some(TEST_CAPTION_TOKEN.to_string());
        cfg.ai.minutes_api_key = qwen.then(|| "qwen-test".to_string());
        cfg.ai.caption_stt_provider = provider;
        cfg.ai.realtime_asr_ws_url = Some(upstream.origin.replace("http://", "ws://") + "/qwen");
        cfg.ai.caption_stt_fallback_ws_url =
            Some(upstream.origin.replace("http://", "ws://") + "/sherpa");
        let _ai = if remote {
            let token = "independent-ai-token-0123456789abcdef";
            let ai =
                serve(woom_ai::router(woom_ai::Engine::new(cfg.ai.clone()), token.into()).unwrap())
                    .await;
            cfg.ai_url = Some(ai.origin.clone());
            cfg.ai_token = Some(token.into());
            cfg.ai = woom_ai::Config::default();
            Some(ai)
        } else {
            None
        };
        let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
        let server = serve(router(state)).await;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = (server.origin.replace("http://", "ws://") + "/caption/asr")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {TEST_CAPTION_TOKEN}").parse().unwrap(),
        );
        let (mut ws, _) = connect_async(request).await.unwrap();
        ws.send(Message::Text(
            json!({"type":"start","sampleRate":48000,"channels":1,"format":"ogg/opus"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let ready = ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&ready).unwrap()["type"],
            "ready"
        );
        ws.send(Message::Binary(AUDIO.to_vec().into()))
            .await
            .unwrap();
        ws.send(Message::Text("{\"type\":\"stop\"}".into()))
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["type"], "final");
        assert_eq!(
            result["text"],
            if qwen && provider == CaptionSttProvider::Qwen {
                "recognized"
            } else {
                "recognized locally"
            }
        );
        assert!(result["segmentId"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        assert_eq!(result["deferTranslation"], false);
        let done = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&done).unwrap()["type"],
            "done"
        );
    }
}

#[tokio::test]
async fn hosted_correction_receives_ogg_and_rejects_pcm() {
    let (upstream, mock) = minutes::spawn_minutes_upstream(StatusCode::OK).await;
    let mut cfg = test_config("http://127.0.0.1:9");
    cfg.caption_token = Some(TEST_CAPTION_TOKEN.to_string());
    cfg.ai.minutes_url = Some(format!("{}/v1", upstream.origin));
    cfg.ai.minutes_api_key = Some("qwen-test".to_string());
    cfg.ai.corrector_url = Some("qwen".into());
    let server = serve(router(AppState::new(
        Arc::new(Store::memory()),
        crate::events::new_bus(),
        cfg,
    )))
    .await;
    let client = reqwest::Client::new();
    let mut body = 0u32.to_le_bytes().to_vec();
    body.extend_from_slice(AUDIO);
    let response = client
        .post(format!("{}/caption/ai/correct", server.origin))
        .bearer_auth(TEST_CAPTION_TOKEN)
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    {
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests[0].0, "Bearer qwen-test");
        let data = requests[0].1["messages"][0]["content"][0]["input_audio"]["data"]
            .as_str()
            .unwrap();
        let audio = base64::engine::general_purpose::STANDARD
            .decode(data.strip_prefix("data:audio/ogg;base64,").unwrap())
            .unwrap();
        assert_eq!(audio, AUDIO);
    }
    let response = client
        .post(format!("{}/caption/ai/correct", server.origin))
        .bearer_auth(TEST_CAPTION_TOKEN)
        .body(vec![0; 100])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
