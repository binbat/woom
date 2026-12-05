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
        cfg.ai.minutes_url = Some(upstream.origin.clone());
        cfg.ai.minutes_api_key = Some("translation-test-key".to_string());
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
