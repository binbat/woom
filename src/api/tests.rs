use axum::{extract::OriginalUri, http::HeaderValue};
use reqwest::{RequestBuilder, StatusCode as ReqwestStatus};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

use super::*;
use crate::model::{Message, ParticipantStream};

mod admin;
mod agent;
mod ai_selection;
mod cable;
mod caption_audio;
mod caption_translation;
mod cluster;
mod logging;
mod minutes;
mod oidc;
mod recording;
mod revocation;
mod usage;

const TEST_SECRET: &str = "test-secret-0123456789abcdef0123456789";
const TEST_LOG_READ_TOKEN: &str = "log-read-token-0123456789abcdef0123456789";
const TEST_CAPTION_TOKEN: &str = "caption-token-0123456789abcdef0123456789";
const TEST_AGENT_TOKEN: &str = "agent-token-0123456789abcdef0123456789";

struct TestServer {
    origin: String,
    task: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(app: Router) -> TestServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    TestServer {
        origin: format!("http://{address}"),
        task,
    }
}

fn test_config(live777_url: &str) -> Config {
    Config {
        secret: TEST_SECRET.to_string(),
        port: "0".to_string(),
        live777_url: live777_url.to_string(),
        live777_token: "upstream-token".to_string(),
        log_read_token: None,
        agent_token: Some(TEST_AGENT_TOKEN.into()),
        agent_public_url: Some("http://agent.test".into()),
        caption_token: None,
        ai: woom_ai::Config {
            minutes_url: None,
            minutes_model: None,
            minutes_api_key: None,
            asr_model: "qwen3-asr-flash".to_string(),
            minutes_fallback_url: None,
            minutes_fallback_model: None,
            minutes_fallback_api_key: None,
            caption_stt_provider: woom_ai::CaptionSttProvider::Qwen,
            realtime_asr_model: "fun-asr-realtime".to_string(),
            realtime_asr_ws_url: None,
            caption_stt_fallback_ws_url: None,
            caption_correction_model: "qwen3-asr-flash".to_string(),
            corrector_url: None,
            ..woom_ai::Config::default()
        },
        ai_url: None,
        ai_token: None,
        admin_user: None,
        admin_password: None,
        oidc: None,
        events_cable: false,
        database_url: "postgresql://localhost/woom-test".into(),
        usage_database: ":memory:".into(),
    }
}

async fn spawn_app_with_tokens(
    live777_url: &str,
    log_read_token: Option<&str>,
    caption_token: Option<&str>,
) -> (TestServer, AppState) {
    let cfg = Config {
        log_read_token: log_read_token.map(str::to_string),
        caption_token: caption_token.map(str::to_string),
        ..test_config(live777_url)
    };
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let server = serve(router(state.clone())).await;
    (server, state)
}

async fn spawn_app(live777_url: &str) -> (TestServer, AppState) {
    spawn_app_with_tokens(
        live777_url,
        Some(TEST_LOG_READ_TOKEN),
        Some(TEST_CAPTION_TOKEN),
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestUser {
    stream_id: String,
    token: String,
}

fn bearer(request: RequestBuilder, user: &TestUser) -> RequestBuilder {
    request.bearer_auth(&user.token)
}

async fn new_user(client: &reqwest::Client, server: &TestServer) -> TestUser {
    client
        .post(format!("{}/user/", server.origin))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn new_room(client: &reqwest::Client, server: &TestServer, owner: &TestUser) -> String {
    let response = bearer(client.post(format!("{}/room/", server.origin)), owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    response.json::<Value>().await.unwrap()["roomId"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn join(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    user: &TestUser,
) -> String {
    let response = bearer(
        client.post(format!("{}/room/{room_id}/join", server.origin)),
        user,
    )
    .json(&json!({ "name": "test-user" }))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    response.json::<Value>().await.unwrap()["streamId"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn join_screen(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    user: &TestUser,
    stream_id: &str,
) -> String {
    let response = bearer(
        client.post(format!("{}/room/{room_id}/screen", server.origin)),
        user,
    )
    .json(&json!({ "streamId": stream_id }))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    response.json::<Value>().await.unwrap()["streamId"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn response_text(response: reqwest::Response) -> String {
    response.text().await.unwrap()
}

#[tokio::test]
async fn screen_stream_registration_is_scoped_idempotent_and_leaves_primary_active() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    let guest_stream = join(&client, &server, &room_id, &guest).await;

    let foreign = bearer(
        client.post(format!("{}/room/{room_id}/screen", server.origin)),
        &guest,
    )
    .json(&json!({ "streamId": owner_stream }))
    .send()
    .await
    .unwrap();
    assert_eq!(foreign.status(), ReqwestStatus::FORBIDDEN);

    let screen_stream = join_screen(&client, &server, &room_id, &guest, &guest_stream).await;
    assert_eq!(screen_stream, format!("{guest_stream}-screen"));
    assert_eq!(
        join_screen(&client, &server, &room_id, &guest, &guest_stream).await,
        screen_stream
    );
    let snapshot = state.store.snapshot(&room_id).await.unwrap();
    let participant = snapshot
        .participants
        .iter()
        .find(|participant| participant.user_id == guest.stream_id)
        .unwrap();
    assert_eq!(
        participant.streams,
        vec![
            ParticipantStream::camera(guest_stream.clone()),
            ParticipantStream::screen(screen_stream.clone())
        ]
    );

    let presence = bearer(
        client.patch(format!("{}/room/{room_id}/presence", server.origin)),
        &guest,
    )
    .json(&json!({
        "streamId": screen_stream,
        "name": "Guest",
        "state": "connected",
        "audio": false,
        "video": true,
        "screen": true
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(presence.status(), ReqwestStatus::NO_CONTENT);

    let left_screen = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &guest,
    )
    .json(&json!({ "streamId": screen_stream }))
    .send()
    .await
    .unwrap();
    assert_eq!(left_screen.status(), ReqwestStatus::NO_CONTENT);
    let snapshot = state.store.snapshot(&room_id).await.unwrap();
    assert!(snapshot.meeting_no.is_some());
    assert!(!snapshot.streams.contains_key(&screen_stream));
    let participant = snapshot
        .participants
        .iter()
        .find(|participant| participant.user_id == guest.stream_id)
        .unwrap();
    assert_eq!(participant.leave_at, None);
    assert_eq!(
        participant.streams,
        vec![ParticipantStream::camera(guest_stream.clone())]
    );

    let appointed = bearer(
        client.patch(format!("{}/room/{room_id}", server.origin)),
        &owner,
    )
    .json(&json!({ "presenter": owner.stream_id }))
    .send()
    .await
    .unwrap();
    assert_eq!(appointed.status(), ReqwestStatus::OK);
    let revoked = bearer(
        client.post(format!("{}/room/{room_id}/screen", server.origin)),
        &guest,
    )
    .json(&json!({ "streamId": guest_stream }))
    .send()
    .await
    .unwrap();
    assert_eq!(revoked.status(), ReqwestStatus::FORBIDDEN);
    join_screen(&client, &server, &room_id, &owner, &owner_stream).await;
}

#[tokio::test]
async fn presence_snapshot_includes_avatar() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let stream_id = join(&client, &server, &room_id, &owner).await;
    let avatar = "https://cdn.example.com/avatars/alice.png";

    let response = bearer(
        client.patch(format!("{}/room/{room_id}/presence", server.origin)),
        &owner,
    )
    .json(&json!({
        "name": "Alice",
        "avatar": avatar,
        "state": "connected",
        "audio": true
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::NO_CONTENT);

    let snapshot = serde_json::to_value(state.store.snapshot(&room_id).await.unwrap()).unwrap();
    assert_eq!(snapshot["streams"][stream_id.as_str()]["avatar"], avatar);
}

#[tokio::test]
async fn active_membership_passwords_and_lobby_redaction_are_enforced() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let outsider = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;

    let response = bearer(
        client.patch(format!("{}/room/{room_id}", server.origin)),
        &owner,
    )
    .json(&json!({ "password": "room-password" }))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    assert!(!response_text(response).await.contains("room-password"));
    join(&client, &server, &room_id, &owner).await;

    let presence = bearer(
        client.patch(format!("{}/room/{room_id}/presence", server.origin)),
        &outsider,
    )
    .json(&Presence::default())
    .send()
    .await
    .unwrap();
    assert_eq!(presence.status(), ReqwestStatus::FORBIDDEN);
    let message = bearer(
        client.post(format!("{}/room/{room_id}/message", server.origin)),
        &outsider,
    )
    .json(&json!({ "content": "not allowed" }))
    .send()
    .await
    .unwrap();
    assert_eq!(message.status(), ReqwestStatus::FORBIDDEN);
    let ticket = bearer(
        client.post(format!("{}/room/{room_id}/events/ticket", server.origin)),
        &outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ticket.status(), ReqwestStatus::FORBIDDEN);
    let events = bearer(
        client.get(format!("{}/room/{room_id}/events", server.origin)),
        &outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(events.status(), ReqwestStatus::FORBIDDEN);
    let lobby = bearer(
        client.get(format!("{}/room/{room_id}", server.origin)),
        &outsider,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(lobby["meeting"], Value::Null);
    assert!(lobby["participants"].as_array().unwrap().is_empty());
    assert!(lobby.get("streamId").is_none());
    assert!(lobby.get("streams").is_none());
    let locked_join = bearer(
        client.post(format!("{}/room/{room_id}/join", server.origin)),
        &outsider,
    )
    .json(&json!({ "name": "outsider" }))
    .send()
    .await
    .unwrap();
    assert_eq!(locked_join.status(), ReqwestStatus::FORBIDDEN);

    let guest_join = bearer(
        client.post(format!("{}/room/{room_id}/join", server.origin)),
        &guest,
    )
    .json(&json!({ "name": "guest", "password": "room-password" }))
    .send()
    .await
    .unwrap();
    assert_eq!(guest_join.status(), ReqwestStatus::OK);
    let guest_join = guest_join.json::<Value>().await.unwrap();
    assert!(guest_join["meetingNo"].is_string());
    assert_eq!(guest_join["userId"], guest.stream_id);

    let changed_lock = bearer(
        client.patch(format!("{}/room/{room_id}", server.origin)),
        &owner,
    )
    .json(&json!({ "locked": true, "password": "new-password" }))
    .send()
    .await
    .unwrap();
    assert_eq!(changed_lock.status(), ReqwestStatus::OK);
    let active_rejoin = bearer(
        client.post(format!("{}/room/{room_id}/join", server.origin)),
        &guest,
    )
    .json(&json!({ "name": "guest" }))
    .send()
    .await
    .unwrap();
    assert_eq!(active_rejoin.status(), ReqwestStatus::OK);

    let guest_presence = bearer(
        client.patch(format!("{}/room/{room_id}/presence", server.origin)),
        &guest,
    )
    .json(&json!({ "name": "guest", "state": "connected", "audio": true }))
    .send()
    .await
    .unwrap();
    assert_eq!(guest_presence.status(), ReqwestStatus::NO_CONTENT);

    let foreign_whip = bearer(
        client.post(format!("{}/whip/{}", server.origin, guest.stream_id)),
        &outsider,
    )
    .body("sdp")
    .send()
    .await
    .unwrap();
    assert_eq!(foreign_whip.status(), ReqwestStatus::FORBIDDEN);
    let foreign_whep = bearer(
        client.get(format!("{}/whep/{}", server.origin, owner.stream_id)),
        &outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(foreign_whep.status(), ReqwestStatus::FORBIDDEN);

    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &guest,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    let rejected_presence = bearer(
        client.patch(format!("{}/room/{room_id}/presence", server.origin)),
        &guest,
    )
    .json(&Presence::default())
    .send()
    .await
    .unwrap();
    assert_eq!(rejected_presence.status(), ReqwestStatus::FORBIDDEN);
    let rejected_whip = bearer(
        client.post(format!("{}/whip/{}", server.origin, guest.stream_id)),
        &guest,
    )
    .body("sdp")
    .send()
    .await
    .unwrap();
    assert_eq!(rejected_whip.status(), ReqwestStatus::FORBIDDEN);

    let room = bearer(
        client.get(format!("{}/room/{room_id}", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert!(room["meeting"].is_object());
    assert!(room["participants"].is_array());
    assert!(room.get("streamId").is_none());
    assert!(room.get("streams").is_none());
    assert!(room.get("password").is_none());

    let old_post = bearer(
        client.post(format!("{}/room/{room_id}/stream", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(old_post.status(), ReqwestStatus::NOT_FOUND);
    let old_patch = bearer(
        client.patch(format!(
            "{}/room/{room_id}/stream/{}",
            server.origin, owner.stream_id
        )),
        &owner,
    )
    .json(&Presence::default())
    .send()
    .await
    .unwrap();
    assert_eq!(old_patch.status(), ReqwestStatus::NOT_FOUND);
    let old_delete = bearer(
        client.delete(format!(
            "{}/room/{room_id}/stream/{}",
            server.origin, owner.stream_id
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(old_delete.status(), ReqwestStatus::NOT_FOUND);

    let old_query = client
        .get(format!(
            "{}/room/{room_id}/events?token={}",
            server.origin, owner.token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(old_query.status(), ReqwestStatus::UNAUTHORIZED);
    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let after_end = bearer(
        client.post(format!("{}/whip/{}", server.origin, owner.stream_id)),
        &owner,
    )
    .body("sdp")
    .send()
    .await
    .unwrap();
    assert_eq!(after_end.status(), ReqwestStatus::FORBIDDEN);
}

async fn upstream(headers: HeaderMap, OriginalUri(uri): OriginalUri) -> Response {
    let value = |name: header::HeaderName| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let location =
        HeaderValue::from_str(&format!("http://upstream.invalid{}", uri.path())).unwrap();
    let mut response = (
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(json!({
            "authorization": value(header::AUTHORIZATION),
            "ifMatch": value(header::IF_MATCH),
            "endToEnd": value(header::HeaderName::from_static("x-end-to-end")),
        })),
    )
        .into_response();
    response.headers_mut().append(
        header::LINK,
        HeaderValue::from_static("<stun:stun.example.com>; rel=\"ice-server\""),
    );
    response.headers_mut().append(
        header::LINK,
        HeaderValue::from_static(
            "<turn:turn.example.com>; rel=\"ice-server\"; username=\"u\"; credential=\"p\"",
        ),
    );
    response
}

#[tokio::test]
async fn media_proxy_authorizes_nested_routes_and_preserves_headers() {
    let upstream_router = Router::new()
        .route("/whip/{uuid}/{*rest}", any(upstream))
        .route("/whep/{uuid}", any(upstream));
    let upstream = serve(upstream_router).await;
    let (server, _state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    let guest_stream = join(&client, &server, &room_id, &guest).await;

    let response = bearer(
        client.post(format!("{}/whip/{}/session", server.origin, owner_stream)),
        &owner,
    )
    .header(header::IF_MATCH.as_str(), "\"etag\"")
    .header("x-end-to-end", "preserved")
    .body("sdp")
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::CREATED);
    let links: Vec<_> = response
        .headers()
        .get_all(header::LINK)
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect();
    assert_eq!(
        links,
        [
            "<stun:stun.example.com>; rel=\"ice-server\"",
            "<turn:turn.example.com>; rel=\"ice-server\"; username=\"u\"; credential=\"p\""
        ]
    );
    assert_eq!(
        response.headers()[header::LOCATION.as_str()],
        format!("/whip/{}/session", owner_stream)
    );
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["authorization"], "Bearer upstream-token");
    assert_eq!(body["ifMatch"], "\"etag\"");
    assert_eq!(body["endToEnd"], "preserved");

    let outsider = new_user(&client, &server).await;
    let other_room = new_room(&client, &server, &outsider).await;
    join(&client, &server, &other_room, &outsider).await;
    let different_meeting = bearer(
        client.get(format!("{}/whep/{}", server.origin, owner_stream)),
        &outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(different_meeting.status(), ReqwestStatus::FORBIDDEN);
    let shared = bearer(
        client.get(format!("{}/whep/{}", server.origin, owner_stream)),
        &guest,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(shared.status(), ReqwestStatus::CREATED);
    let kicked = bearer(
        client.delete(format!(
            "{}/room/{room_id}/participant/{}",
            server.origin, guest.stream_id
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(kicked.status(), ReqwestStatus::NO_CONTENT);
    let after_kick = bearer(
        client.get(format!("{}/whep/{}", server.origin, owner_stream)),
        &guest,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(after_kick.status(), ReqwestStatus::FORBIDDEN);
    let missing_auth = client
        .post(format!("{}/whip/{}", server.origin, owner_stream))
        .body("sdp")
        .send()
        .await
        .unwrap();
    assert_eq!(missing_auth.status(), ReqwestStatus::UNAUTHORIZED);
    let _ = guest_stream;
}

async fn session_upstream(headers: HeaderMap, OriginalUri(uri): OriginalUri) -> Response {
    let location = match uri.path() {
        path if path.starts_with("/whip/") => {
            "http://upstream.invalid/session/whip-session?resource=whip".to_string()
        }
        path if path.starts_with("/whep/") => "/session/whep-session?resource=whep".to_string(),
        path => format!("http://upstream.invalid{path}"),
    };
    (
        StatusCode::CREATED,
        [(header::LOCATION, HeaderValue::from_str(&location).unwrap())],
        Json(json!({
            "authorization": headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or(""),
            "resource": uri.path_and_query().map(|value| value.as_str()).unwrap_or(""),
        })),
    )
        .into_response()
}

#[tokio::test]
#[ignore = "requires WOOM_TEST_DATABASE_URL"]
async fn postgres_apis_share_http_sessions_and_room_events() {
    let database_url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
    let upstream = serve(
        Router::new()
            .route("/whip/{uuid}", any(session_upstream))
            .route("/whep/{uuid}", any(session_upstream))
            .route("/session/{*rest}", any(session_upstream)),
    )
    .await;
    let cfg = test_config(&upstream.origin);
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
    let first = serve(router(first_state.clone())).await;
    let second = serve(router(second_state.clone())).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &first).await;
    let room_id = new_room(&client, &first, &owner).await;
    let owner_stream = join(&client, &second, &room_id, &owner).await;
    let initial = bearer(
        client.post(format!("{}/whip/{owner_stream}", first.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(initial.status(), ReqwestStatus::CREATED);
    initial.json::<Value>().await.unwrap();
    let updated = bearer(
        client.patch(format!(
            "{}/session/whip-session?resource=whip",
            second.origin
        )),
        &owner,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(updated.status(), ReqwestStatus::CREATED);

    let mut events = second_state.bus.subscribe(&room_id);
    crate::outbox::spawn(second_state.clone(), false);
    let message = bearer(
        client.post(format!("{}/room/{room_id}/message", first.origin)),
        &owner,
    )
    .json(&json!({"content": "cross-instance"}))
    .send()
    .await
    .unwrap();
    assert_eq!(message.status(), ReqwestStatus::CREATED);
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        event.payload,
        crate::events::EventPayload::Message(message)
            if message.message.content == "cross-instance"
    ));
}

#[tokio::test]
async fn media_sessions_preserve_location_and_enforce_binding_and_membership() {
    let upstream_router = Router::new()
        .route("/whip/{uuid}", any(session_upstream))
        .route("/whep/{uuid}", any(session_upstream))
        .route("/session/{*rest}", any(session_upstream));
    let upstream = serve(upstream_router).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let outsider = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    join(&client, &server, &room_id, &guest).await;
    let other_room = new_room(&client, &server, &outsider).await;
    join(&client, &server, &other_room, &outsider).await;

    let initial = bearer(
        client.post(format!("{}/whip/{}", server.origin, owner_stream)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(initial.status(), ReqwestStatus::CREATED);
    assert_eq!(
        initial.headers()[header::LOCATION.as_str()],
        "/session/whip-session?resource=whip"
    );
    initial.json::<Value>().await.unwrap();
    let attribution = state
        .usage
        .states("media-session:whip-session")
        .await
        .unwrap();
    assert_eq!(attribution.len(), 1);
    let attribution: woom_usage::Context = serde_json::from_str(&attribution[0].1).unwrap();
    assert_eq!(
        attribution.resource_id,
        state
            .store
            .room_state(&room_id)
            .await
            .unwrap()
            .meeting
            .unwrap()
            .meeting_no
    );
    assert_eq!(attribution.participant_id, owner.stream_id);
    assert_eq!(attribution.purpose, "camera");

    for user in [&guest, &outsider] {
        let rejected = bearer(
            client.patch(format!(
                "{}/session/whip-session?resource=whip",
                server.origin
            )),
            user,
        )
        .body("update")
        .send()
        .await
        .unwrap();
        assert_eq!(rejected.status(), ReqwestStatus::FORBIDDEN);
    }
    let anonymous = client
        .patch(format!(
            "{}/session/whip-session?resource=whip",
            server.origin
        ))
        .body("update")
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), ReqwestStatus::UNAUTHORIZED);
    let changed_query = bearer(
        client.patch(format!(
            "{}/session/whip-session?resource=other",
            server.origin
        )),
        &owner,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(changed_query.status(), ReqwestStatus::CREATED);
    assert_eq!(
        changed_query.json::<Value>().await.unwrap()["resource"],
        "/session/whip-session?resource=other"
    );

    let valid = bearer(
        client.patch(format!(
            "{}/session/whip-session?resource=whip",
            server.origin
        )),
        &owner,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(valid.status(), ReqwestStatus::CREATED);
    let valid = valid.json::<Value>().await.unwrap();
    assert_eq!(valid["authorization"], "Bearer upstream-token");
    assert_eq!(valid["resource"], "/session/whip-session?resource=whip");

    let deleted = bearer(
        client.delete(format!(
            "{}/session/whip-session?resource=whip",
            server.origin
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(deleted.status(), ReqwestStatus::CREATED);
    deleted.json::<Value>().await.unwrap();
    let after_delete = bearer(
        client.patch(format!(
            "{}/session/whip-session?resource=whip",
            server.origin
        )),
        &owner,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(after_delete.status(), ReqwestStatus::FORBIDDEN);

    let initial = bearer(
        client.post(format!("{}/whep/{}", server.origin, owner_stream)),
        &guest,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(initial.status(), ReqwestStatus::CREATED);
    assert_eq!(
        initial.headers()[header::LOCATION.as_str()],
        "/session/whep-session?resource=whep"
    );
    initial.json::<Value>().await.unwrap();
    let valid = bearer(
        client.patch(format!(
            "{}/session/whep-session?resource=whep",
            server.origin
        )),
        &guest,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(valid.status(), ReqwestStatus::CREATED);
    let other_user = bearer(
        client.patch(format!(
            "{}/session/whep-session?resource=whep",
            server.origin
        )),
        &owner,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(other_user.status(), ReqwestStatus::FORBIDDEN);

    let kicked = bearer(
        client.delete(format!(
            "{}/room/{room_id}/participant/{}",
            server.origin, guest.stream_id
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(kicked.status(), ReqwestStatus::NO_CONTENT);
    let after_kick = bearer(
        client.patch(format!(
            "{}/session/whep-session?resource=whep",
            server.origin
        )),
        &guest,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(after_kick.status(), ReqwestStatus::FORBIDDEN);
    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let after_end = bearer(
        client.patch(format!(
            "{}/session/whip-session?resource=whip",
            server.origin
        )),
        &owner,
    )
    .body("update")
    .send()
    .await
    .unwrap();
    assert_eq!(after_end.status(), ReqwestStatus::FORBIDDEN);
}

#[tokio::test]
async fn proxy_response_body_errors_are_bad_gateway() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = listener.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort")
            .await
            .unwrap();
    });
    let (server, _state) = spawn_app(&format!("http://{upstream_address}")).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    let response = bearer(
        client.post(format!("{}/whip/{}", server.origin, owner_stream)),
        &owner,
    )
    .body("sdp")
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::BAD_GATEWAY);
    upstream_task.await.unwrap();
}

struct SseReader {
    response: reqwest::Response,
    buffer: String,
}

impl SseReader {
    fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            buffer: String::new(),
        }
    }

    async fn next_event(&mut self) -> Result<Option<Value>, Box<dyn std::error::Error>> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block = self.buffer.drain(..end + 2).collect::<String>();
                let data = block
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() {
                    continue;
                }
                return Ok(Some(serde_json::from_str(&data)?));
            }
            let chunk =
                tokio::time::timeout(Duration::from_secs(5), self.response.chunk()).await??;
            let Some(chunk) = chunk else {
                return Ok(None);
            };
            self.buffer.push_str(std::str::from_utf8(&chunk)?);
        }
    }
}

#[tokio::test]
async fn sse_uses_tickets_revisions_lag_recovery_and_final_close() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let other_room = new_room(&client, &server, &owner).await;
    join(&client, &server, &room_id, &owner).await;
    join(&client, &server, &room_id, &guest).await;

    let ticket = bearer(
        client.post(format!("{}/room/{room_id}/events/ticket", server.origin)),
        &guest,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let ticket_value = ticket["ticket"].as_str().unwrap();
    assert!(ticket["expiresAt"].as_i64().unwrap() > crate::store::now_secs());
    let wrong_room = client
        .get(format!(
            "{}/room/{other_room}/events?ticket={ticket_value}",
            server.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_room.status(), ReqwestStatus::UNAUTHORIZED);

    let response = client
        .get(format!(
            "{}/room/{room_id}/events?ticket={ticket_value}",
            server.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    let mut events = SseReader::new(response);
    let initial = events.next_event().await.unwrap().unwrap();
    assert_eq!(initial["type"], "snapshot");
    let initial_revision = initial["revision"].as_u64().unwrap();

    let duplicate = state.store.snapshot(&room_id).await.unwrap();
    state.bus.publish(RoomEvent::snapshot(&room_id, duplicate));
    let message = bearer(
        client.post(format!("{}/room/{room_id}/message", server.origin)),
        &owner,
    )
    .json(&json!({ "content": "hello" }))
    .send()
    .await
    .unwrap();
    assert_eq!(message.status(), ReqwestStatus::CREATED);
    let message = events.next_event().await.unwrap().unwrap();
    assert_eq!(message["type"], "message");
    let revision = message["revision"].as_u64().unwrap();
    assert!(revision > initial_revision);

    let kicked = bearer(
        client.delete(format!(
            "{}/room/{room_id}/participant/{}",
            server.origin, guest.stream_id
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(kicked.status(), ReqwestStatus::NO_CONTENT);
    let final_snapshot = events.next_event().await.unwrap().unwrap();
    assert_eq!(final_snapshot["type"], "snapshot");
    let guest_participant = final_snapshot["participants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|participant| participant["userId"] == guest.stream_id)
        .unwrap();
    assert!(guest_participant["leaveAt"].is_number());
    assert!(events.next_event().await.unwrap().is_none());

    let owner_response = bearer(
        client.get(format!("{}/room/{room_id}/events", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(owner_response.status(), ReqwestStatus::OK);
    let mut owner_events = SseReader::new(owner_response);
    assert_eq!(
        owner_events.next_event().await.unwrap().unwrap()["type"],
        "snapshot"
    );
    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let final_snapshot = owner_events.next_event().await.unwrap().unwrap();
    assert_eq!(final_snapshot["type"], "snapshot");
    assert!(final_snapshot["meetingNo"].is_null());
    assert!(owner_events.next_event().await.unwrap().is_none());
}

#[tokio::test]
async fn event_stream_recovers_a_full_snapshot_after_lag() {
    let cfg = Config {
        secret: TEST_SECRET.to_string(),
        port: "0".to_string(),
        live777_url: "http://127.0.0.1:9".to_string(),
        live777_token: String::new(),
        log_read_token: None,
        agent_token: Some(TEST_AGENT_TOKEN.into()),
        agent_public_url: Some("http://agent.test".into()),
        caption_token: None,
        ai: woom_ai::Config {
            minutes_url: None,
            minutes_model: None,
            minutes_api_key: None,
            asr_model: "qwen3-asr-flash".to_string(),
            minutes_fallback_url: None,
            minutes_fallback_model: None,
            minutes_fallback_api_key: None,
            caption_stt_provider: woom_ai::CaptionSttProvider::Qwen,
            realtime_asr_model: "fun-asr-realtime".to_string(),
            realtime_asr_ws_url: None,
            caption_stt_fallback_ws_url: None,
            caption_correction_model: "qwen3-asr-flash".to_string(),
            corrector_url: None,
            ..woom_ai::Config::default()
        },
        ai_url: None,
        ai_token: None,
        admin_user: None,
        admin_password: None,
        oidc: None,
        events_cable: false,
        database_url: "postgresql://localhost/woom-test".into(),
        usage_database: ":memory:".into(),
    };
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let room_id = state.store.create_room("owner").await.unwrap().room_id;
    state
        .store
        .join(&room_id, "owner", None, None)
        .await
        .unwrap();
    let snapshot = state.store.snapshot(&room_id).await.unwrap();
    let revision = snapshot.revision;
    let (sender, receiver) = tokio::sync::broadcast::channel(1);
    let mut stream = RoomEventStream {
        receiver: BroadcastStream::new(receiver),
        state,
        room_id: room_id.clone(),
        user_id: "owner".to_string(),
        initial: None,
        last_revision: revision,
        lagged_snapshot: None,
        done: false,
    };
    for index in 0..2 {
        let message = Message {
            id: format!("synthetic-{index}"),
            user_id: "owner".to_string(),
            name: "owner".to_string(),
            content: "lag".to_string(),
            ts: crate::store::now_secs(),
        };
        sender
            .send(RoomEvent::message(&room_id, revision + index + 1, message))
            .unwrap();
    }

    let recovered = stream.next().await.unwrap();
    let recovered = recovered.snapshot_ref().unwrap();
    assert_eq!(recovered.kind, "snapshot");
    assert_eq!(recovered.revision, revision);
    assert!(recovered.is_active("owner"));
}

#[tokio::test]
async fn spa_and_client_log_boundaries_are_enforced() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let navigation = client
        .get(format!("{}/123-456-789", server.origin))
        .header(header::ACCEPT.as_str(), "text/html,application/xhtml+xml")
        .send()
        .await
        .unwrap();
    assert_eq!(navigation.status(), ReqwestStatus::OK);
    for path in [
        "/missing.js",
        "/api/missing",
        "/room/missing/unknown",
        "/log/missing",
    ] {
        let response = client
            .get(format!("{}{}", server.origin, path))
            .header(header::ACCEPT.as_str(), "text/html")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), ReqwestStatus::NOT_FOUND, "{path}");
    }
    let protected_session = client
        .get(format!("{}/session/missing", server.origin))
        .header(header::ACCEPT.as_str(), "text/html")
        .send()
        .await
        .unwrap();
    assert_eq!(protected_session.status(), ReqwestStatus::UNAUTHORIZED);
    let non_html = client
        .get(format!("{}/123-456-789", server.origin))
        .header(header::ACCEPT.as_str(), "application/json")
        .send()
        .await
        .unwrap();
    assert_eq!(non_html.status(), ReqwestStatus::NOT_FOUND);

    let valid_log = client
        .post(format!("{}/log", server.origin))
        .json(&json!({
            "sessionId": "session",
            "logs": [{ "event": "test", "data": { "token": "do-not-log" } }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(valid_log.status(), ReqwestStatus::NO_CONTENT);
    let oversized = client
        .post(format!("{}/log", server.origin))
        .header(header::CONTENT_TYPE.as_str(), "application/json")
        .body(format!(
            "{{\"logs\":[],\"padding\":\"{}\"}}",
            "x".repeat(70 * 1024)
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), ReqwestStatus::PAYLOAD_TOO_LARGE);
}

// ---------- captions ----------

async fn post_caption(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    body: Value,
) -> reqwest::Response {
    client
        .post(format!("{}/room/{room_id}/caption", server.origin))
        .bearer_auth(TEST_CAPTION_TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn get_caption_streams(client: &reqwest::Client, server: &TestServer) -> reqwest::Response {
    client
        .get(format!("{}/caption/streams", server.origin))
        .bearer_auth(TEST_CAPTION_TOKEN)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn caption_endpoints_require_a_configured_static_token() {
    let client = reqwest::Client::new();
    let (disabled, _state) = spawn_app_with_tokens("http://127.0.0.1:9", None, None).await;
    for token in [None, Some(TEST_CAPTION_TOKEN)] {
        let post = client.post(format!("{}/room/123-456-789/caption", disabled.origin));
        let post = match token {
            Some(token) => post.bearer_auth(token),
            None => post,
        };
        let post = post
            .json(&json!({ "userId": "user", "text": "hello" }))
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), ReqwestStatus::NOT_FOUND);
        let get = client.get(format!("{}/caption/streams", disabled.origin));
        let get = match token {
            Some(token) => get.bearer_auth(token),
            None => get,
        };
        assert_eq!(get.send().await.unwrap().status(), ReqwestStatus::NOT_FOUND);
        let ws = client.get(format!("{}/caption/asr", disabled.origin));
        let ws = match token {
            Some(token) => ws.bearer_auth(token),
            None => ws,
        };
        assert_eq!(ws.send().await.unwrap().status(), ReqwestStatus::NOT_FOUND);
        let correction = client
            .post(format!("{}/caption/ai/correct", disabled.origin))
            .bearer_auth(token.unwrap_or_default())
            .body("bad");
        assert_eq!(
            correction.send().await.unwrap().status(),
            ReqwestStatus::NOT_FOUND
        );
    }

    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let user = new_user(&client, &server).await;
    for token in [None, Some("wrong-token"), Some(user.token.as_str())] {
        let post = client.post(format!("{}/room/123-456-789/caption", server.origin));
        let post = match token {
            Some(token) => post.bearer_auth(token),
            None => post,
        };
        let post = post
            .json(&json!({ "userId": "user", "text": "hello" }))
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), ReqwestStatus::UNAUTHORIZED);
        assert!(response_text(post).await.contains("invalid caption token"));
        let get = client.get(format!("{}/caption/streams", server.origin));
        let get = match token {
            Some(token) => get.bearer_auth(token),
            None => get,
        };
        assert_eq!(
            get.send().await.unwrap().status(),
            ReqwestStatus::UNAUTHORIZED
        );
        let ws = client.get(format!("{}/caption/asr", server.origin));
        let ws = match token {
            Some(token) => ws.bearer_auth(token),
            None => ws,
        };
        assert_eq!(
            ws.send().await.unwrap().status(),
            ReqwestStatus::UNAUTHORIZED
        );
        let correction = client.post(format!("{}/caption/ai/correct", server.origin));
        let correction = match token {
            Some(token) => correction.bearer_auth(token),
            None => correction,
        };
        assert_eq!(
            correction.body("bad").send().await.unwrap().status(),
            ReqwestStatus::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn caption_is_broadcast_with_server_filled_name_and_timestamp() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    join(&client, &server, &room_id, &owner).await;
    let mut events = state.bus.subscribe(&room_id);

    let before = crate::store::now_secs();
    let response = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "userId": owner.stream_id, "text": "  hello world  ", "isFinal": true }),
    )
    .await;
    assert_eq!(response.status(), ReqwestStatus::CREATED);
    let caption = response.json::<Value>().await.unwrap();
    let caption_id = caption["id"].as_str().unwrap().to_string();
    assert!(!caption_id.is_empty());
    assert_eq!(caption["userId"], owner.stream_id);
    assert_eq!(caption["name"], "test-user");
    assert_eq!(caption["text"], "hello world");
    assert_eq!(caption["isFinal"], true);
    let ts = caption["ts"].as_i64().unwrap();
    assert!(ts >= before && ts <= crate::store::now_secs());

    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.room_id, room_id);
    assert!(event.snapshot_ref().is_none());
    let payload: Value = serde_json::from_str(&event.payload_json()).unwrap();
    assert_eq!(payload["type"], "caption");
    assert_eq!(payload["revision"], event.revision);
    assert!(payload["revision"].as_u64().unwrap() > 0);
    assert_eq!(payload["caption"]["id"], caption_id);
    assert_eq!(payload["caption"]["text"], "hello world");
    assert_eq!(payload["caption"]["isFinal"], true);

    let translated = post_caption(
        &client,
        &server,
        &room_id,
        json!({
            "id": caption_id,
            "userId": owner.stream_id,
            "text": "hello world",
            "translations": { "en": "Hello world" },
            "isFinal": true,
        }),
    )
    .await;
    assert_eq!(translated.status(), ReqwestStatus::CREATED);
    assert_eq!(
        translated.json::<Value>().await.unwrap()["translations"]["en"],
        "Hello world"
    );
}

#[tokio::test]
async fn final_caption_translation_uses_deepseek_only_when_qwen_fails() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    for outcome in ["success", "error", "empty"] {
        let primary_calls = Arc::new(AtomicUsize::new(0));
        let calls = primary_calls.clone();
        let provider = serve(Router::new().route(
            "/chat/completions",
            axum::routing::post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer provider-test-key");
                    assert_eq!(body["model"], "qwen-plus");
                    assert_eq!(body["stream"], false);
                    assert_eq!(body["messages"][1]["content"], "你好");
                    if outcome == "error" {
                        return StatusCode::TOO_MANY_REQUESTS.into_response();
                    }
                    Json(json!({
                        "choices": [{"message": {"content": if outcome == "empty" { " " } else { "Hello" }}}]
                    })).into_response()
                }
            }),
        )).await;
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let calls = fallback_calls.clone();
        let fallback = serve(Router::new().route(
            "/chat/completions",
            axum::routing::post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer fallback-test-key");
                    assert_eq!(body["model"], "deepseek-chat");
                    assert_eq!(body["stream"], false);
                    assert_eq!(body["messages"][1]["content"], "你好");
                    assert!(body["messages"][0]["content"]
                        .as_str()
                        .unwrap()
                        .contains("en"));
                    Json(json!({"choices": [{"message": {"content": "Hello"}}]}))
                }
            }),
        ))
        .await;
        let mut cfg = test_config("http://127.0.0.1:9");
        cfg.caption_token = Some(TEST_CAPTION_TOKEN.to_string());
        cfg.ai.qwen_url = Some(provider.origin.clone());
        cfg.ai.minutes_model = Some("qwen-plus".to_string());
        cfg.ai.qwen_api_key = Some("provider-test-key".to_string());
        cfg.ai.deepseek_url = Some(fallback.origin.clone());
        cfg.ai.minutes_fallback_model = Some("deepseek-chat".to_string());
        cfg.ai.deepseek_api_key = Some("fallback-test-key".to_string());
        let state = AppState::new(
            Arc::new(crate::store::Store::memory()),
            crate::events::new_bus(),
            cfg,
        );
        let server = serve(router(state.clone())).await;
        let client = reqwest::Client::new();
        let owner = new_user(&client, &server).await;
        let room_id = new_room(&client, &server, &owner).await;
        join(&client, &server, &room_id, &owner).await;
        let mut events = state.bus.subscribe(&room_id);
        let enabled = bearer(
            client.patch(format!(
                "{}/room/{room_id}/caption-translation",
                server.origin
            )),
            &owner,
        )
        .json(&json!({ "enabled": true, "language": "en" }))
        .send()
        .await
        .unwrap();
        assert_eq!(enabled.status(), ReqwestStatus::NO_CONTENT);

        let response = post_caption(
            &client,
            &server,
            &room_id,
            json!({ "userId": owner.stream_id, "text": "你好", "isFinal": true }),
        )
        .await;
        assert_eq!(response.status(), ReqwestStatus::CREATED);
        let initial = response.json::<Value>().await.unwrap();
        assert!(initial["translations"]
            .as_object()
            .is_none_or(|values| values.is_empty()));
        let translated = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = events.recv().await.unwrap();
                let payload: Value = serde_json::from_str(&event.payload_json()).unwrap();
                if payload["caption"]["translations"]["en"] == "Hello" {
                    break payload["caption"].clone();
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(translated["id"], initial["id"]);
        assert_eq!(primary_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            fallback_calls.load(std::sync::atomic::Ordering::SeqCst),
            usize::from(outcome != "success"),
        );
    }
}

#[tokio::test]
async fn caption_validation_and_store_errors_are_mapped() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let outsider = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;

    let no_meeting = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "userId": owner.stream_id, "text": "hello" }),
    )
    .await;
    assert_eq!(no_meeting.status(), ReqwestStatus::NOT_FOUND);
    let unknown = post_caption(
        &client,
        &server,
        "000-000-000",
        json!({ "userId": owner.stream_id, "text": "hello" }),
    )
    .await;
    assert_eq!(unknown.status(), ReqwestStatus::NOT_FOUND);

    join(&client, &server, &room_id, &owner).await;

    let blank_text = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "userId": owner.stream_id, "text": "   " }),
    )
    .await;
    assert_eq!(blank_text.status(), ReqwestStatus::BAD_REQUEST);
    assert!(response_text(blank_text).await.contains("empty caption"));
    let missing_text = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "userId": owner.stream_id }),
    )
    .await;
    assert_eq!(missing_text.status(), ReqwestStatus::BAD_REQUEST);
    for body in [
        json!({ "text": "hello" }),
        json!({ "userId": "  ", "text": "hello" }),
    ] {
        let response = post_caption(&client, &server, &room_id, body).await;
        assert_eq!(response.status(), ReqwestStatus::BAD_REQUEST);
    }
    let not_participant = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "userId": outsider.stream_id, "text": "hello" }),
    )
    .await;
    assert_eq!(not_participant.status(), ReqwestStatus::FORBIDDEN);
}

#[tokio::test]
async fn caption_ids_pass_through_for_partial_updates_and_fields_are_capped() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    join(&client, &server, &room_id, &owner).await;

    let first = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "id": "segment-1", "userId": owner.stream_id, "text": "partial" }),
    )
    .await;
    assert_eq!(first.status(), ReqwestStatus::CREATED);
    let second = post_caption(
        &client,
        &server,
        &room_id,
        json!({
            "id": "segment-1",
            "userId": owner.stream_id,
            "text": "partial updated",
            "isFinal": true,
        }),
    )
    .await;
    assert_eq!(second.status(), ReqwestStatus::CREATED);
    let first = first.json::<Value>().await.unwrap();
    let second = second.json::<Value>().await.unwrap();
    assert_eq!(first["id"], "segment-1");
    assert_eq!(second["id"], "segment-1");
    assert_eq!(second["text"], "partial updated");
    assert_eq!(second["isFinal"], true);

    let generated_a = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "userId": owner.stream_id, "text": "a" }),
    )
    .await
    .json::<Value>()
    .await
    .unwrap();
    let generated_b = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "id": "", "userId": owner.stream_id, "text": "b" }),
    )
    .await
    .json::<Value>()
    .await
    .unwrap();
    assert!(!generated_a["id"].as_str().unwrap().is_empty());
    assert!(!generated_b["id"].as_str().unwrap().is_empty());
    assert_ne!(generated_a["id"], generated_b["id"]);

    let capped = post_caption(
        &client,
        &server,
        &room_id,
        json!({
            "id": "i".repeat(80),
            "userId": owner.stream_id,
            "text": "t".repeat(600),
        }),
    )
    .await;
    assert_eq!(capped.status(), ReqwestStatus::CREATED);
    let capped = capped.json::<Value>().await.unwrap();
    assert_eq!(capped["id"].as_str().unwrap().len(), 64);
    assert_eq!(capped["text"].as_str().unwrap().chars().count(), 500);
}

#[tokio::test]
async fn caption_streams_lists_audio_speakers_for_rooms_with_meetings() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let other = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let other_room = new_room(&client, &server, &other).await;
    let lobby_room = new_room(&client, &server, &owner).await;

    let response = get_caption_streams(&client, &server).await;
    assert_eq!(response.status(), ReqwestStatus::OK);
    let body = response.json::<Value>().await.unwrap();
    assert!(body["rooms"].as_array().unwrap().is_empty());

    let owner_stream = join(&client, &server, &room_id, &owner).await;
    join(&client, &server, &room_id, &guest).await;
    join(&client, &server, &other_room, &other).await;
    for (user, presence) in [
        (
            &owner,
            json!({ "name": "owner", "state": "connected", "audio": true }),
        ),
        (
            &guest,
            json!({ "name": "guest", "state": "connected", "video": true }),
        ),
    ] {
        let response = bearer(
            client.patch(format!("{}/room/{room_id}/presence", server.origin)),
            user,
        )
        .json(&presence)
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), ReqwestStatus::NO_CONTENT);
    }

    let response = get_caption_streams(&client, &server).await;
    assert_eq!(response.status(), ReqwestStatus::OK);
    let body = response.json::<Value>().await.unwrap();
    let rooms = body["rooms"].as_array().unwrap();
    assert_eq!(rooms.len(), 2);
    let room = rooms.iter().find(|room| room["roomId"] == room_id).unwrap();
    assert!(room["translationLanguages"].as_array().unwrap().is_empty());
    let speakers = room["speakers"].as_array().unwrap();
    assert_eq!(speakers.len(), 1);
    assert_eq!(speakers[0]["userId"], owner.stream_id);
    assert_eq!(speakers[0]["streamId"], owner_stream);
    assert_eq!(speakers[0]["name"], "test-user");
    let quiet = rooms
        .iter()
        .find(|room| room["roomId"] == other_room)
        .unwrap();
    assert!(quiet["speakers"].as_array().unwrap().is_empty());
    assert!(quiet["translationLanguages"].as_array().unwrap().is_empty());
    assert!(rooms.iter().all(|room| room["roomId"] != lobby_room));

    for (user, language) in [(&owner, "en"), (&guest, "zh-CN")] {
        let response = bearer(
            client.patch(format!(
                "{}/room/{room_id}/caption-translation",
                server.origin
            )),
            user,
        )
        .json(&json!({ "enabled": true, "language": language }))
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), ReqwestStatus::NO_CONTENT);
    }
    let body = get_caption_streams(&client, &server)
        .await
        .json::<Value>()
        .await
        .unwrap();
    let room = body["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|room| room["roomId"] == room_id)
        .unwrap();
    assert_eq!(room["translationLanguages"], json!(["en", "zh-CN"]));

    let response = bearer(
        client.patch(format!(
            "{}/room/{room_id}/caption-translation",
            server.origin
        )),
        &owner,
    )
    .json(&json!({ "enabled": false, "language": "en" }))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::NO_CONTENT);
    let body = get_caption_streams(&client, &server)
        .await
        .json::<Value>()
        .await
        .unwrap();
    let room = body["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|room| room["roomId"] == room_id)
        .unwrap();
    assert_eq!(room["translationLanguages"], json!(["zh-CN"]));
}

#[tokio::test]
async fn final_captions_are_archived_and_served_by_records_endpoints() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    join(&client, &server, &room_id, &owner).await;
    join(&client, &server, &room_id, &guest).await;

    let partial = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "userId": owner.stream_id, "text": "draft", "isFinal": false }),
    )
    .await;
    assert_eq!(partial.status(), ReqwestStatus::CREATED);
    let final_segment = post_caption(
        &client,
        &server,
        &room_id,
        json!({ "id": "seg-1", "userId": owner.stream_id, "text": "final words", "isFinal": true }),
    )
    .await;
    assert_eq!(final_segment.status(), ReqwestStatus::CREATED);

    let snapshot = serde_json::to_value(state.store.snapshot(&room_id).await.unwrap()).unwrap();
    assert!(snapshot.get("captions").is_none());

    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);

    let room_records = bearer(
        client.get(format!("{}/room/{room_id}/records", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let captions = room_records[0]["captions"].as_array().unwrap();
    assert_eq!(captions.len(), 1);
    assert_eq!(captions[0]["id"], "seg-1");
    assert_eq!(captions[0]["userId"], owner.stream_id);
    assert_eq!(captions[0]["name"], "test-user");
    assert_eq!(captions[0]["text"], "final words");
    assert_eq!(captions[0]["isFinal"], true);
    assert!(captions[0]["ts"].is_number());

    let user_records = bearer(
        client.get(format!("{}/user/records", server.origin)),
        &guest,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(user_records.as_array().unwrap().len(), 1);
    let captions = user_records[0]["captions"].as_array().unwrap();
    assert_eq!(captions.len(), 1);
    assert_eq!(captions[0]["text"], "final words");
}

#[tokio::test]
async fn version_endpoint_is_public_and_uncached() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let response = client
        .get(format!("{}/api/version", server.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL.as_str())
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["version"], crate::version::VERSION);
    assert_eq!(body["commit"], crate::version::COMMIT_HASH);
    assert_eq!(body["buildTime"], crate::version::BUILD_TIME_3339);
}

#[tokio::test]
async fn sse_event_tickets_are_stateless_and_scoped() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let other_room = new_room(&client, &server, &owner).await;
    join(&client, &server, &room_id, &owner).await;

    let ticket = bearer(
        client.post(format!("{}/room/{room_id}/events/ticket", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();

    let replica_state = AppState::new(
        state.store.clone(),
        crate::events::new_bus(),
        state.cfg.clone(),
    );
    let replica = serve(router(replica_state)).await;
    let ok = client
        .get(format!(
            "{}/room/{room_id}/events?ticket={ticket}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), ReqwestStatus::OK);

    let wrong_room = client
        .get(format!(
            "{}/room/{other_room}/events?ticket={ticket}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_room.status(), ReqwestStatus::UNAUTHORIZED);

    let mut other_cfg = state.cfg.clone();
    other_cfg.secret = "other-secret-0123456789abcdef0123456789".to_string();
    let other_secret_state =
        AppState::new(state.store.clone(), crate::events::new_bus(), other_cfg);
    let other_secret = serve(router(other_secret_state)).await;
    let wrong_secret = client
        .get(format!(
            "{}/room/{room_id}/events?ticket={ticket}",
            other_secret.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_secret.status(), ReqwestStatus::UNAUTHORIZED);

    let past = crate::store::now_secs() - 10;
    let expired = sign_ticket(
        &state.cfg.secret,
        &EventTicketClaims {
            room_id: room_id.clone(),
            user_id: owner.stream_id.clone(),
            event_ticket: true,
            exp: (past + 5) as usize,
            iat: past as usize,
            nbf: past as usize,
        },
    )
    .unwrap();
    let expired_res = client
        .get(format!(
            "{}/room/{room_id}/events?ticket={expired}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(expired_res.status(), ReqwestStatus::UNAUTHORIZED);

    let playback_ticket = sign_ticket(
        &state.cfg.secret,
        &PlaybackClaims {
            meeting_no: "meeting-1".to_string(),
            playback: true,
            exp: (crate::store::now_secs() + 60) as usize,
            iat: crate::store::now_secs() as usize,
            nbf: crate::store::now_secs() as usize,
        },
    )
    .unwrap();
    let wrong_kind = client
        .get(format!(
            "{}/room/{room_id}/events?ticket={playback_ticket}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_kind.status(), ReqwestStatus::UNAUTHORIZED);

    let as_bearer = client
        .get(format!("{}/room/{room_id}", replica.origin))
        .bearer_auth(&ticket)
        .send()
        .await
        .unwrap();
    assert_eq!(as_bearer.status(), ReqwestStatus::UNAUTHORIZED);
}
