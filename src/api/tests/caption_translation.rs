use super::*;

#[tokio::test]
async fn translation_waits_for_correction_even_when_text_is_unchanged() {
    for corrected in ["修订后的字幕", "原始字幕"] {
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let upstream = serve(Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let requests = requests.clone();
                async move {
                    let text = body["messages"][1]["content"].as_str().unwrap();
                    requests.send(text.to_string()).unwrap();
                    Json(json!({"choices": [{"message": {"content": format!("translated: {text}")}}]}))
                }
            }),
        ))
        .await;
        let mut cfg = test_config("http://127.0.0.1:9");
        cfg.caption_token = Some(TEST_CAPTION_TOKEN.to_string());
        cfg.ai.qwen_url = Some(upstream.origin.clone());
        cfg.ai.qwen_api_key = Some("translation-test-key".to_string());
        let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
        let server = serve(router(state.clone())).await;
        let client = reqwest::Client::new();
        let owner = new_user(&client, &server).await;
        let room_id = new_room(&client, &server, &owner).await;
        join(&client, &server, &room_id, &owner).await;
        assert_eq!(
            bearer(
                client.patch(format!(
                    "{}/room/{room_id}/caption-translation",
                    server.origin
                )),
                &owner,
            )
            .json(&json!({"enabled": true, "language": "en"}))
            .send()
            .await
            .unwrap()
            .status(),
            ReqwestStatus::NO_CONTENT
        );
        let mut events = state.bus.subscribe(&room_id);
        let initial = post_caption(
            &client,
            &server,
            &room_id,
            json!({
                "id": "corrected-segment", "userId": owner.stream_id,
                "text": "原始字幕", "isFinal": true, "deferTranslation": true,
            }),
        )
        .await;
        assert_eq!(initial.status(), ReqwestStatus::CREATED);
        assert_eq!(initial.json::<Value>().await.unwrap()["isFinal"], true);
        let event = events.recv().await.unwrap();
        let payload: Value = serde_json::from_str(&event.payload_json()).unwrap();
        assert_eq!(payload["caption"]["text"], "原始字幕");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), received.recv())
                .await
                .is_err()
        );

        // Prefix corrections remain partial and must not trigger translation.
        assert_eq!(
            post_caption(
                &client,
                &server,
                &room_id,
                json!({"id": "corrected-segment", "userId": owner.stream_id,
                    "text": corrected, "isFinal": false}),
            )
            .await
            .status(),
            ReqwestStatus::CREATED
        );
        assert_eq!(
            post_caption(
                &client,
                &server,
                &room_id,
                json!({"id": "corrected-segment", "userId": owner.stream_id,
                    "text": corrected, "isFinal": true, "deferTranslation": false}),
            )
            .await
            .status(),
            ReqwestStatus::CREATED
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), received.recv())
                .await
                .unwrap()
                .unwrap(),
            corrected
        );
        let translation = format!("translated: {corrected}");
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = events.recv().await.unwrap();
                let payload: Value = serde_json::from_str(&event.payload_json()).unwrap();
                if payload["caption"]["translations"]["en"] == translation {
                    assert_eq!(payload["caption"]["text"], corrected);
                    assert_eq!(payload["caption"]["id"], "corrected-segment");
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert!(received.try_recv().is_err());
    }
}

#[tokio::test]
async fn translations_publish_each_language_without_waiting_for_other_languages() {
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let upstream = serve(Router::new().route("/chat/completions", post(move |Json(body): Json<Value>| {
        let gate = gate.clone();
        async move {
            let slow = body["messages"][0]["content"].as_str().unwrap().contains("zh-CN");
            if slow { gate.notified().await; }
            Json(json!({"choices":[{"message":{"content":if slow { "慢译文" } else { "fast translation" }}}]}))
        }
    }))).await;
    let mut cfg = test_config("http://127.0.0.1:9");
    cfg.caption_token = Some(TEST_CAPTION_TOKEN.into());
    cfg.ai.qwen_url = Some(upstream.origin.clone());
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let server = serve(router(state.clone())).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;
    join(&client, &server, &room, &owner).await;
    join(&client, &server, &room, &guest).await;
    for (user, language) in [(&owner, "en"), (&guest, "zh-CN")] {
        assert_eq!(
            bearer(
                client.patch(format!("{}/room/{room}/caption-translation", server.origin)),
                user
            )
            .json(&json!({"enabled":true,"language":language}))
            .send()
            .await
            .unwrap()
            .status(),
            ReqwestStatus::NO_CONTENT
        );
    }
    let mut events = state.bus.subscribe(&room);
    let response = post_caption(
        &client,
        &server,
        &room,
        json!({"id":"parallel","userId":owner.stream_id,"text":"source","isFinal":true}),
    )
    .await;
    assert_eq!(response.status(), ReqwestStatus::CREATED);
    let original = response.json::<Value>().await.unwrap();
    let fast = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.unwrap();
            let body: Value = serde_json::from_str(&event.payload_json()).unwrap();
            if body["caption"]["translations"]["en"] == "fast translation" {
                break body["caption"].clone();
            }
        }
    })
    .await
    .expect("fast language must publish while the other request is blocked");
    assert!(fast["translations"]["zh-CN"].is_null());
    assert!(fast["translationTs"]["en"].as_i64().unwrap() >= original["ts"].as_i64().unwrap());
    release.notify_one();
    let slow = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.unwrap();
            let body: Value = serde_json::from_str(&event.payload_json()).unwrap();
            if body["caption"]["translations"]["zh-CN"] == "慢译文" {
                break body["caption"].clone();
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(slow["translations"]["en"], "fast translation");
    assert_eq!(slow["translationTs"]["en"], fast["translationTs"]["en"]);
    assert_eq!(slow["ts"], original["ts"]);
}
