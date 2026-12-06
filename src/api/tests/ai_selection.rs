use super::*;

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
