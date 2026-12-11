use super::*;

#[tokio::test]
async fn model_catalog_exposes_all_configured_ai_options_without_secrets() {
    let mut cfg = test_config("http://127.0.0.1:9");
    cfg.ai = woom_ai::Config {
        qwen_url: Some("https://dashscope.example/v1".into()),
        qwen_api_key: Some("qwen-catalog-secret".into()),
        minutes_url: Some("https://dashscope.example/v1".into()),
        minutes_model: Some("qwen-plus".into()),
        minutes_api_key: Some("qwen-catalog-secret".into()),
        deepseek_url: Some("https://deepseek.example/v1".into()),
        deepseek_api_key: Some("deepseek-catalog-secret".into()),
        minutes_fallback_url: Some("https://deepseek.example/v1".into()),
        minutes_fallback_model: Some("deepseek-chat".into()),
        minutes_fallback_api_key: Some("deepseek-catalog-secret".into()),
        caption_stt_provider: woom_ai::CaptionSttProvider::Sherpa,
        caption_stt_fallback_ws_url: Some("ws://127.0.0.1:6006".into()),
        corrector_url: Some("qwen".into()),
        corrector_fallback_url: Some("http://127.0.0.1:6007".into()),
        ollama_url: Some("http://127.0.0.1:11434".into()),
        ollama_model: Some("qwen3:8b".into()),
        ..woom_ai::Config::default()
    };
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let server = serve(router(state)).await;
    let http = reqwest::Client::new();
    let owner = new_user(&http, &server).await;
    let response = bearer(http.get(format!("{}/ai/models", server.origin)), &owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    let catalog: Value = response.json().await.unwrap();

    for (stage, id) in [
        ("realtimeAsr", "local"),
        ("realtimeAsr", "qwen"),
        ("correction", "local"),
        ("correction", "qwen"),
        ("translation", "deepseek"),
        ("translation", "qwen"),
        ("transcription", "deepseek"),
        ("transcription", "qwen"),
        ("minutes", "primary"),
        ("minutes", "secondary"),
        ("minutes", "ollama"),
        ("cleanup", "primary"),
        ("cleanup", "secondary"),
        ("cleanup", "ollama"),
    ] {
        assert!(
            catalog[stage]
                .as_array()
                .unwrap()
                .iter()
                .any(|option| option["id"] == id),
            "catalog omitted {stage}/{id}: {catalog}"
        );
    }
    let serialized = serde_json::to_string(&catalog).unwrap();
    assert!(!serialized.contains("catalog-secret"));
    assert!(!serialized.contains("dashscope.example"));
    assert!(!serialized.contains("deepseek.example"));
}

#[tokio::test]
async fn ai_models_validate_creation_enforce_owner_and_archive_versions() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let http = reqwest::Client::new();
    let owner = new_user(&http, &server).await;
    let guest = new_user(&http, &server).await;
    assert_eq!(
        http.get(format!("{}/ai/models", server.origin))
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::UNAUTHORIZED
    );
    let catalog = bearer(http.get(format!("{}/ai/models", server.origin)), &owner)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(catalog.contains("off"));
    assert!(!catalog.contains("api_key"));
    for bad in [
        json!({"ai":{"realtimeAsr":"https://arbitrary.example"}}),
        json!({"ai":{"correction":"qwen"}}),
        json!({"ai":{"url":"http://localhost"}}),
    ] {
        assert!(
            bearer(http.post(format!("{}/room/", server.origin)), &owner)
                .json(&bad)
                .send()
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
    }
    let created = bearer(http.post(format!("{}/room/", server.origin)), &owner)
        .json(&json!({"ai":{"correction":"off"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), ReqwestStatus::OK);
    let room = created.json::<Value>().await.unwrap()["roomId"]
        .as_str()
        .unwrap()
        .to_string();
    join(&http, &server, &room, &owner).await;
    join(&http, &server, &room, &guest).await;
    let original = state
        .store
        .room_state(&room)
        .await
        .unwrap()
        .meeting
        .unwrap();
    assert_eq!(original.ai.correction, "off");
    assert_eq!(original.ai_version, 1);
    let url = format!("{}/room/{room}/ai", server.origin);
    let change = json!({"meetingNo":original.meeting_no,"version":1,"ai":{}});
    assert_eq!(
        bearer(http.patch(&url), &guest)
            .json(&change)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::FORBIDDEN
    );
    assert_eq!(
        bearer(http.patch(&url), &owner)
            .json(&change)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::NO_CONTENT
    );
    assert_eq!(
        bearer(http.patch(&url), &owner)
            .json(&change)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::CONFLICT
    );
    let snapshot = state.store.snapshot(&room).await.unwrap();
    assert_eq!(snapshot.ai_version, 2);
    assert_eq!(snapshot.ai.correction, "");
    state.store.end(&room, &owner.stream_id).await.unwrap();
    let record = state
        .store
        .record_by_meeting_no(&original.meeting_no)
        .await
        .unwrap();
    assert_eq!(record.ai_version, 2);
    assert_eq!(record.ai_history.len(), 2);
    assert_eq!(record.ai_history[0].ai.correction, "off");
    join(&http, &server, &room, &owner).await;
    let late = json!({"meetingNo":original.meeting_no,"version":2,"ai":{"correction":"off"}});
    assert_eq!(
        bearer(http.patch(&url), &owner)
            .json(&late)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::NOT_FOUND
    );
    let next = state
        .store
        .room_state(&room)
        .await
        .unwrap()
        .meeting
        .unwrap();
    assert_ne!(next.meeting_no, original.meeting_no);
    assert_eq!(next.ai_version, 1);
    assert_eq!(next.ai, record.ai);
}
