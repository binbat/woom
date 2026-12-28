use super::*;

fn agent(request: RequestBuilder) -> RequestBuilder {
    request.bearer_auth(TEST_AGENT_TOKEN)
}

#[test]
fn agent_user_tokens_remain_valid_with_oidc_enabled() {
    let mut cfg = test_config("http://127.0.0.1:9");
    cfg.oidc = Some(crate::config::OidcConfig {
        issuer: "https://idp.example.com".into(),
        client_id: "woom".into(),
        client_secret: "secret".into(),
        public_url: "https://woom.example.com".into(),
    });
    let token = encode_agent_user_token(TEST_SECRET, "agent-user", 3600);
    let claims = decode_token(TEST_SECRET, &token.unwrap()).unwrap();
    assert!(valid_user_claims(&cfg, &claims));
    assert!(claims.agent);
}

async fn create_agent_room(client: &reqwest::Client, server: &TestServer) -> String {
    let response = agent(client.post(format!("{}/api/rooms", server.origin)))
        .json(&json!({"topic": "Agent meeting", "password": "secret"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), ReqwestStatus::CREATED);
    response.json::<Value>().await.unwrap()["roomId"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn start_agent_meeting(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
) -> Value {
    let response = agent(client.post(format!("{}/api/rooms/{room_id}/meetings", server.origin)))
        .json(&json!({"name": "Owner bot", "audio": true, "video": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), ReqwestStatus::CREATED);
    response.json().await.unwrap()
}

async fn end_agent_meeting(client: &reqwest::Client, server: &TestServer, meeting_id: &str) {
    let response = agent(client.post(format!("{}/api/meetings/{meeting_id}/end", server.origin)))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), ReqwestStatus::NO_CONTENT);
}

#[tokio::test]
async fn agent_manages_meetings_and_whip_publishers() {
    let upstream = serve(
        Router::new()
            .route("/whip/{uuid}", any(session_upstream))
            .route("/session/{*rest}", any(session_upstream)),
    )
    .await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();

    let unauthorized = client
        .post(format!("{}/api/rooms", server.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), ReqwestStatus::UNAUTHORIZED);
    assert_eq!(
        unauthorized.json::<Value>().await.unwrap()["error"]["code"],
        "invalid_agent_token"
    );

    let room_id = create_agent_room(&client, &server).await;
    let owner = start_agent_meeting(&client, &server, &room_id).await;
    let meeting_id = owner["meetingId"].as_str().unwrap();
    assert_eq!(owner["roomId"], room_id);
    assert!(owner["durationSecs"].is_null());
    assert!(owner["endedAt"].is_null());
    assert_eq!(
        owner["publisher"]["whipUrl"],
        format!(
            "http://agent.test/whip/{}",
            owner["publisher"]["streamId"].as_str().unwrap()
        )
    );

    let duplicate = agent(client.post(format!("{}/api/rooms/{room_id}/meetings", server.origin)))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), ReqwestStatus::CONFLICT);
    assert_eq!(
        duplicate.json::<Value>().await.unwrap()["error"]["code"],
        "meeting_already_active"
    );

    let guest = agent(client.post(format!(
        "{}/api/meetings/{meeting_id}/publishers",
        server.origin
    )))
    .json(&json!({"name": "Guest bot", "password": "secret"}))
    .send()
    .await
    .unwrap();
    assert_eq!(guest.status(), ReqwestStatus::CREATED);
    let guest = guest.json::<Value>().await.unwrap();
    let stream_id = guest["publisher"]["streamId"].as_str().unwrap();
    let token = guest["publisher"]["token"].as_str().unwrap();
    assert_ne!(stream_id, owner["publisher"]["streamId"]);

    let heartbeat = client
        .post(format!(
            "{}/api/meetings/{meeting_id}/publishers/{stream_id}/heartbeat",
            server.origin
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(heartbeat.status(), ReqwestStatus::NO_CONTENT);
    let presence = state
        .store
        .room_state(&room_id)
        .await
        .unwrap()
        .streams
        .get(stream_id)
        .unwrap()
        .clone();
    assert_eq!(presence.state, "connected");
    let foreign_heartbeat = client
        .post(format!(
            "{}/api/meetings/{meeting_id}/publishers/{stream_id}/heartbeat",
            server.origin
        ))
        .bearer_auth(owner["publisher"]["token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(foreign_heartbeat.status(), ReqwestStatus::FORBIDDEN);

    let whip = client
        .post(format!("{}/whip/{stream_id}", server.origin))
        .bearer_auth(token)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(whip.status(), ReqwestStatus::CREATED);
    assert_eq!(
        whip.json::<Value>().await.unwrap()["authorization"],
        "Bearer upstream-token"
    );

    let left = client
        .delete(format!(
            "{}/api/meetings/{meeting_id}/publishers/{stream_id}",
            server.origin
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    assert!(state.store.is_active(&room_id, "agent").await);

    end_agent_meeting(&client, &server, meeting_id).await;
    end_agent_meeting(&client, &server, meeting_id).await;
    let record = state.store.record_by_meeting_no(meeting_id).await.unwrap();
    assert!(record.duration_secs >= 0);
    let serialized = serde_json::to_value(record).unwrap();
    assert!(serialized["durationSecs"].is_number());
    assert!(serialized.get("endedAt").is_none());
}

struct AgentSseReader {
    response: reqwest::Response,
    buffer: String,
}

#[derive(Debug)]
struct AgentSseFrame {
    id: String,
    kind: String,
    data: Value,
}

impl AgentSseReader {
    async fn connect(client: &reqwest::Client, url: String) -> Self {
        Self::connect_with_cursor(client, url, None).await
    }

    async fn connect_with_cursor(
        client: &reqwest::Client,
        url: String,
        cursor: Option<&str>,
    ) -> Self {
        let mut request = agent(client.get(url));
        if let Some(cursor) = cursor {
            request = request.header("last-event-id", cursor);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), ReqwestStatus::OK);
        Self {
            response,
            buffer: String::new(),
        }
    }

    async fn next(&mut self) -> AgentSseFrame {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block = self.buffer.drain(..end + 2).collect::<String>();
                let mut id = String::new();
                let mut kind = String::new();
                let data = block
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() {
                    continue;
                }
                for line in block.lines() {
                    if let Some(value) = line.strip_prefix("id:") {
                        id = value.trim().to_string();
                    } else if let Some(value) = line.strip_prefix("event:") {
                        kind = value.trim().to_string();
                    }
                }
                return AgentSseFrame {
                    id,
                    kind,
                    data: serde_json::from_str(&data).unwrap(),
                };
            }
            let chunk = tokio::time::timeout(Duration::from_secs(10), self.response.chunk())
                .await
                .unwrap()
                .unwrap()
                .expect("Agent SSE closed unexpectedly");
            self.buffer.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }
}

fn assert_started(frame: &AgentSseFrame, room_id: &str) -> String {
    assert_eq!(frame.kind, "meeting.started");
    assert_eq!(frame.data["roomId"], room_id);
    assert!(frame.data["meetingId"].is_string());
    assert!(frame.data["startedAt"].is_number());
    assert!(frame.data.get("durationSecs").is_none());
    assert!(frame.data.get("type").is_none());
    frame.data["meetingId"].as_str().unwrap().to_string()
}

fn assert_ended(frame: &AgentSseFrame, meeting_id: &str) {
    assert_eq!(frame.kind, "meeting.ended");
    assert_eq!(frame.data["meetingId"], meeting_id);
    assert!(frame.data["startedAt"].is_number());
    assert!(frame.data["durationSecs"].is_number());
    assert!(frame.data.get("endedAt").is_none());
    assert!(frame.data.get("type").is_none());
    assert!(frame.data.get("reason").is_none());
}

#[tokio::test]
async fn agent_sse_streams_room_and_global_lifecycles() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let room_id = create_agent_room(&client, &server).await;
    let other_room = create_agent_room(&client, &server).await;
    let mut room_events = AgentSseReader::connect(
        &client,
        format!("{}/api/rooms/{room_id}/events", server.origin),
    )
    .await;
    let mut global_events =
        AgentSseReader::connect(&client, format!("{}/api/meetings/events", server.origin)).await;

    let first = start_agent_meeting(&client, &server, &room_id).await;
    let first_id = first["meetingId"].as_str().unwrap();
    assert_eq!(
        assert_started(&room_events.next().await, &room_id),
        first_id
    );
    assert_eq!(
        assert_started(&global_events.next().await, &room_id),
        first_id
    );
    end_agent_meeting(&client, &server, first_id).await;
    assert_ended(&room_events.next().await, first_id);
    assert_ended(&global_events.next().await, first_id);

    let other = start_agent_meeting(&client, &server, &other_room).await;
    let other_id = other["meetingId"].as_str().unwrap();
    assert_eq!(
        assert_started(&global_events.next().await, &other_room),
        other_id
    );
    let second = start_agent_meeting(&client, &server, &room_id).await;
    let second_id = second["meetingId"].as_str().unwrap();
    assert_eq!(
        assert_started(&room_events.next().await, &room_id),
        second_id
    );
    assert_eq!(
        assert_started(&global_events.next().await, &room_id),
        second_id
    );
}

#[tokio::test]
#[ignore = "requires WOOM_TEST_DATABASE_URL"]
async fn postgres_agent_sse_crosses_replicas_and_replays_cursor() {
    let database_url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
    let cfg = test_config("http://127.0.0.1:9");
    let first_state = AppState::new(
        Arc::new(Store::connect(&database_url).await.unwrap()),
        crate::events::new_bus(),
        cfg.clone(),
    );
    let second_state = AppState::new(
        Arc::new(Store::connect(&database_url).await.unwrap()),
        crate::events::new_bus(),
        cfg,
    );
    let first = serve(router(first_state)).await;
    let second = serve(router(second_state.clone())).await;
    let mut outbox = crate::outbox::spawn(second_state, false);
    let client = reqwest::Client::new();
    let room_id = create_agent_room(&client, &first).await;
    let mut live = AgentSseReader::connect(
        &client,
        format!("{}/api/rooms/{room_id}/events", second.origin),
    )
    .await;

    let started = start_agent_meeting(&client, &first, &room_id).await;
    let meeting_id = started["meetingId"].as_str().unwrap();
    let started_frame = live.next().await;
    assert_eq!(assert_started(&started_frame, &room_id), meeting_id);
    end_agent_meeting(&client, &first, meeting_id).await;

    let mut replay = AgentSseReader::connect_with_cursor(
        &client,
        format!("{}/api/rooms/{room_id}/events", second.origin),
        Some(&started_frame.id),
    )
    .await;
    assert_ended(&replay.next().await, meeting_id);
    let mut global_replay = AgentSseReader::connect_with_cursor(
        &client,
        format!("{}/api/meetings/events", second.origin),
        Some(&started_frame.id),
    )
    .await;
    assert_ended(&global_replay.next().await, meeting_id);
    if let Some(task) = outbox.take() {
        task.abort();
    }
}
