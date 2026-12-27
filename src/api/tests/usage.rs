use super::*;
#[tokio::test]
async fn meeting_usage_is_owner_scoped_exact_and_isolated_by_meeting() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let member = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;
    join(&client, &server, &room, &owner).await;
    join(&client, &server, &room, &member).await;
    let no = state
        .store
        .room_state(&room)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;
    let mut media = woom_usage::Record {
        id: "usage-media".into(),
        revision: 1,
        context: crate::usage::context(&no, &member.stream_id, "camera"),
        category: "media".into(),
        feature: "media".into(),
        provider: "live777".into(),
        completeness: "complete".into(),
        observed_at_ms: 100,
        ..Default::default()
    };
    media
        .measurements
        .insert("sfu.transport.ingress.bytes".into(), 500);
    media
        .measurements
        .insert("sfu.transport.egress.bytes".into(), 1_000);
    let mut turn = woom_usage::Record {
        id: "usage-turn".into(),
        revision: 1,
        context: crate::usage::context(&no, &member.stream_id, "camera"),
        category: "turn".into(),
        feature: "turn".into(),
        completeness: "complete".into(),
        ..Default::default()
    };
    turn.measurements
        .insert("turn.client.ingress.bytes".into(), 40);
    turn.measurements
        .insert("turn.client.egress.bytes".into(), 60);
    let mut text = woom_usage::Record {
        id: "usage-text".into(),
        revision: 1,
        context: crate::usage::context(&no, "", "minutes"),
        category: "ai".into(),
        feature: "minutes".into(),
        completeness: "complete".into(),
        ..Default::default()
    };
    text.measurements.insert("input.tokens".into(), 120);
    text.measurements.insert("output.tokens".into(), 80);
    text.measurements.insert("input.cached.tokens".into(), 40);
    text.measurements.insert("input.uncached.tokens".into(), 80);
    text.measurements.insert("input.audio.tokens".into(), 999);
    let mut captions = woom_usage::Record {
        id: "usage-captions".into(),
        revision: 1,
        context: crate::usage::context(&no, &member.stream_id, "realtime_asr"),
        category: "ai".into(),
        feature: "realtime_asr".into(),
        status: "completed".into(),
        completeness: "complete".into(),
        ..Default::default()
    };
    captions
        .measurements
        .insert("caption.active.ms".into(), 5_250);
    captions.measurements.insert("audio.input.ms".into(), 5_000);
    captions
        .measurements
        .insert("audio.submitted.ms".into(), 5_100);
    let mut correction = woom_usage::Record {
        id: "usage-correction".into(),
        revision: 1,
        context: crate::usage::context(&no, &member.stream_id, "caption_correction"),
        category: "ai".into(),
        feature: "caption_correction".into(),
        completeness: "complete".into(),
        ..Default::default()
    };
    correction
        .measurements
        .insert("audio.input.ms".into(), 2_250);
    correction
        .measurements
        .insert("audio.submitted.ms".into(), 2_300);
    let records = vec![media.clone(), turn, text, captions, correction];
    state.usage.import(records.clone(), None).await.unwrap();
    state.usage.import(records, None).await.unwrap();
    let url = format!("{}/room/{room}/meetings/{no}/usage", server.origin);
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        ReqwestStatus::UNAUTHORIZED
    );
    assert_eq!(
        bearer(client.get(&url), &member)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::FORBIDDEN
    );
    let report: Value = bearer(client.get(&url), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["meetingNo"], no);
    assert_eq!(report["recordCount"], 5);
    assert_eq!(report["traffic"]["ingressBytes"], "500");
    assert_eq!(report["traffic"]["egressBytes"], "1000");
    assert_eq!(report["traffic"]["totalBytes"], "1500");
    assert_eq!(report["traffic"]["turnClientIngressBytes"], "40");
    assert_eq!(report["traffic"]["turnClientEgressBytes"], "60");
    assert_eq!(report["tokens"]["input"], "120");
    assert_eq!(report["tokens"]["output"], "80");
    assert_eq!(report["tokens"]["total"], "200");
    assert_eq!(report["tokens"]["cachedInput"], "40");
    assert_eq!(report["realtimeCaptions"]["activeMs"], "5250");
    assert_eq!(report["realtimeCaptions"]["sessions"], 1);
    assert_eq!(report["asr"]["processedAudioMs"], "7250");
    assert_eq!(report["asr"]["submittedAudioMs"], "7400");
    assert_eq!(report["observedAtMs"], 100);
    assert_eq!(report["recordsTruncated"], false);
    assert!(report.get("standardCostNanos").is_none());

    media.revision = 2;
    media
        .measurements
        .insert("sfu.transport.egress.bytes".into(), 1_250);
    state.usage.import(vec![media], None).await.unwrap();
    let report: Value = bearer(client.get(&url), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["recordCount"], 5);
    assert_eq!(report["traffic"]["totalBytes"], "1750");

    state.store.end(&room, &owner.stream_id).await.unwrap();
    let report: Value = bearer(client.get(&url), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["traffic"]["totalBytes"], "1750");
    join(&client, &server, &room, &owner).await;
    let next = state
        .store
        .room_state(&room)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;
    let report: Value = bearer(
        client.get(format!(
            "{}/room/{room}/meetings/{next}/usage",
            server.origin
        )),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(report["meetingNo"], next);
    assert_eq!(report["recordCount"], 0);
    assert_eq!(report["traffic"]["totalBytes"], "0");
    assert_eq!(report["tokens"]["total"], "0");
}

#[tokio::test]
async fn scoped_turn_credentials_use_server_derived_context() {
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Value::Null));
    let captured = seen.clone();
    let upstream = serve(Router::new().route(
        "/api/usage/turn/credentials",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                *captured.lock().unwrap() = body;
                Json(json!({
                    "scopeId": "scope-1",
                    "iceServers": [{
                        "urls": ["turn:turn.example.com"],
                        "username": "u",
                        "credential": "p"
                    }]
                }))
            }
        }),
    ))
    .await;
    let cfg = Config {
        turn_provider_id: Some("coturn".into()),
        ..test_config(&upstream.origin)
    };
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let links = crate::usage::scoped_turn_links(&state, "meeting-1", "user-1", "camera")
        .await
        .expect("scoped credentials");
    assert_eq!(
        links,
        ["<turn:turn.example.com>; rel=\"ice-server\"; username=\"u\"; credential=\"p\""]
    );
    let body = seen.lock().unwrap().clone();
    assert_eq!(body["context"]["resourceId"], "meeting-1");
    assert_eq!(body["context"]["participantId"], "user-1");
    assert_eq!(body["context"]["purpose"], "camera");
    assert_eq!(body["providerId"], "coturn");
    assert!(state
        .usage
        .states("turn-attribution:")
        .await
        .unwrap()
        .is_empty());
    // Without a configured provider the upstream is never contacted.
    let (_, unscoped) = spawn_app(&upstream.origin).await;
    assert!(
        crate::usage::scoped_turn_links(&unscoped, "meeting-1", "user-1", "camera")
            .await
            .is_none()
    );
    assert!(unscoped
        .usage
        .states("turn-attribution:")
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn turn_attribution_failures_are_reported_by_browsers_and_caption_workers() {
    let upstream = serve(Router::new().route(
        "/api/usage/turn/credentials",
        post(|| async { ReqwestStatus::SERVICE_UNAVAILABLE }),
    ))
    .await;
    let cfg = Config {
        turn_provider_id: Some("coturn".into()),
        caption_token: Some(TEST_CAPTION_TOKEN.into()),
        ..test_config(&upstream.origin)
    };
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let server = serve(router(state.clone())).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;
    join(&client, &server, &room, &owner).await;
    let first = state
        .store
        .room_state(&room)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;
    assert!(
        crate::usage::scoped_turn_links(&state, &first, &owner.stream_id, "camera")
            .await
            .is_none()
    );
    let usage_url =
        |meeting: &str| format!("{}/room/{room}/meetings/{meeting}/usage", server.origin);
    let report: Value = bearer(client.get(usage_url(&first)), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["turnAttributionIncomplete"], true);

    state.store.end(&room, &owner.stream_id).await.unwrap();
    join(&client, &server, &room, &owner).await;
    let second = state
        .store
        .room_state(&room)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;
    let report: Value = bearer(client.get(usage_url(&second)), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["turnAttributionIncomplete"], false);
    let attribution_url = format!("{}/room/{room}/caption/turn-attribution", server.origin);
    let denied = client
        .post(&attribution_url)
        .json(&json!({"meetingNo": &second}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), ReqwestStatus::UNAUTHORIZED);
    let wrong_meeting = client
        .post(&attribution_url)
        .bearer_auth(TEST_CAPTION_TOKEN)
        .json(&json!({"meetingNo": first}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_meeting.status(), ReqwestStatus::NOT_FOUND);
    let reported = client
        .post(&attribution_url)
        .bearer_auth(TEST_CAPTION_TOKEN)
        .json(&json!({"meetingNo": &second}))
        .send()
        .await
        .unwrap();
    assert_eq!(reported.status(), ReqwestStatus::NO_CONTENT);
    let report: Value = bearer(client.get(usage_url(&second)), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["turnAttributionIncomplete"], true);
}
