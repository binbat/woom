use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

use axum::{
    extract::{OriginalUri, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
    Json, Router,
};
use serde_json::{json, Value};
use tokio_stream::{wrappers::BroadcastStream, StreamExt};

use super::*;
use crate::model::Presence;

#[derive(Clone, Debug, PartialEq, Eq)]
struct DeleteRecord {
    resource: String,
    authorization: String,
}

#[derive(Clone, Default)]
struct RecordingUpstream {
    next_id: Arc<AtomicUsize>,
    deletes: Arc<std::sync::Mutex<Vec<DeleteRecord>>>,
    fail_next: Arc<AtomicBool>,
    fail_delete_once: Arc<AtomicBool>,
    delay_initial: bool,
    initial_started: Arc<tokio::sync::Notify>,
    release_initial: Arc<tokio::sync::Notify>,
    delay_delete: bool,
    delete_started: Arc<tokio::sync::Notify>,
    release_delete: Arc<tokio::sync::Notify>,
}

impl RecordingUpstream {
    fn deleted(&self) -> Vec<DeleteRecord> {
        self.deletes.lock().unwrap().clone()
    }
}

async fn recording_upstream(
    State(upstream): State<RecordingUpstream>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let resource = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("");
    if method == Method::DELETE {
        upstream.deletes.lock().unwrap().push(DeleteRecord {
            resource: resource.to_string(),
            authorization: headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_string(),
        });
        if upstream.fail_delete_once.swap(false, Ordering::SeqCst) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if upstream.delay_delete {
            upstream.delete_started.notify_one();
            upstream.release_delete.notified().await;
        }
        return StatusCode::NO_CONTENT.into_response();
    }
    if upstream.fail_next.swap(false, Ordering::SeqCst) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if upstream.delay_initial && method == Method::POST {
        upstream.initial_started.notify_one();
        upstream.release_initial.notified().await;
    }

    let id = upstream.next_id.fetch_add(1, Ordering::SeqCst);
    let kind = if uri.path().starts_with("/whip/") {
        "whip"
    } else {
        "whep"
    };
    let location = format!("/session/{kind}-{id}?resource={kind}");
    (
        StatusCode::CREATED,
        [(header::LOCATION, HeaderValue::from_str(&location).unwrap())],
        Json(json!({ "resource": resource })),
    )
        .into_response()
}

fn upstream_router(upstream: RecordingUpstream) -> Router {
    Router::new()
        .route("/whip/{uuid}", any(recording_upstream))
        .route("/whip/{uuid}/{*rest}", any(recording_upstream))
        .route("/whep/{uuid}", any(recording_upstream))
        .route("/whep/{uuid}/{*rest}", any(recording_upstream))
        .route("/session/{*rest}", any(recording_upstream))
        .with_state(upstream)
}

async fn start_media(
    client: &reqwest::Client,
    server: &TestServer,
    user: &TestUser,
    kind: &str,
    target: &str,
) -> String {
    let response = bearer(
        client.post(format!("{}/{kind}/{target}", server.origin)),
        user,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::CREATED);
    let location = response.headers()[header::LOCATION.as_str()]
        .to_str()
        .unwrap()
        .to_string();
    response.json::<Value>().await.unwrap();
    location
}

async fn session_count(state: &AppState) -> usize {
    state.media_sessions.lock().await.len()
}

#[tokio::test]
async fn kick_and_end_revoke_media_with_upstream_token() {
    let recorder = RecordingUpstream::default();
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    let guest_stream = join(&client, &server, &room_id, &guest).await;

    let owner_publish = start_media(&client, &server, &owner, "whip", &owner_stream).await;
    let guest_view = start_media(&client, &server, &guest, "whep", &owner_stream).await;
    let owner_view = start_media(&client, &server, &owner, "whep", &guest_stream).await;
    assert_eq!(session_count(&state).await, 3);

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
    assert_eq!(session_count(&state).await, 2);
    assert_eq!(
        recorder.deleted(),
        vec![DeleteRecord {
            resource: guest_view.clone(),
            authorization: "Bearer upstream-token".to_string(),
        }]
    );

    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(session_count(&state).await, 0);
    let mut deleted = recorder
        .deleted()
        .into_iter()
        .map(|record| record.resource)
        .collect::<Vec<_>>();
    deleted.sort();
    let mut expected = vec![guest_view, owner_publish, owner_view];
    expected.sort();
    assert_eq!(deleted, expected);
    assert!(recorder
        .deleted()
        .iter()
        .all(|record| record.authorization == "Bearer upstream-token"));
}

#[tokio::test]
async fn leave_revokes_only_the_departing_users_sessions() {
    let recorder = RecordingUpstream::default();
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    join(&client, &server, &room_id, &guest).await;
    let owner_publish = start_media(&client, &server, &owner, "whip", &owner_stream).await;
    let guest_view = start_media(&client, &server, &guest, "whep", &owner_stream).await;

    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(session_count(&state).await, 1);
    assert_eq!(recorder.deleted()[0].resource, owner_publish);

    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &guest,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(session_count(&state).await, 0);
    let mut deleted = recorder
        .deleted()
        .into_iter()
        .map(|record| record.resource)
        .collect::<Vec<_>>();
    deleted.sort();
    let mut expected = vec![owner_publish, guest_view];
    expected.sort();
    assert_eq!(deleted, expected);
}

#[tokio::test]
async fn upstream_revocation_does_not_hold_the_room_write_gate() {
    let recorder = RecordingUpstream {
        delay_delete: true,
        ..RecordingUpstream::default()
    };
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    start_media(&client, &server, &owner, "whip", &owner_stream).await;

    let request_client = client.clone();
    let request_url = format!("{}/room/{room_id}/leave", server.origin);
    let request_token = owner.token.clone();
    let leave = tokio::spawn(async move {
        request_client
            .post(request_url)
            .bearer_auth(request_token)
            .send()
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), recorder.delete_started.notified())
        .await
        .unwrap();
    let patched = tokio::time::timeout(
        Duration::from_secs(2),
        bearer(
            client.patch(format!("{}/room/{room_id}", server.origin)),
            &owner,
        )
        .json(&json!({ "topic": "write gate is free" }))
        .send(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(patched.status(), ReqwestStatus::OK);
    recorder.release_delete.notify_one();
    assert_eq!(leave.await.unwrap().status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(session_count(&state).await, 0);
}

#[tokio::test]
async fn participant_sweep_cleans_sessions_without_expiring_active_media() {
    let recorder = RecordingUpstream::default();
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    join(&client, &server, &room_id, &guest).await;
    start_media(&client, &server, &owner, "whip", &owner_stream).await;
    start_media(&client, &server, &guest, "whep", &owner_stream).await;
    let now = crate::store::now_secs();

    sweep_at(&state, now + 46, 45, 3600).await;
    assert_eq!(session_count(&state).await, 2);
    assert!(recorder.deleted().is_empty());

    sweep_at(&state, now + 3601, 45, 3600).await;
    assert_eq!(session_count(&state).await, 0);
    assert_eq!(recorder.deleted().len(), 2);
    assert!(!state.store.is_active(&room_id, &owner.stream_id).await);
    assert!(!state.store.is_active(&room_id, &guest.stream_id).await);
}

#[tokio::test]
async fn churn_replaces_old_sessions_and_upstream_404_cleans_mapping() {
    let recorder = RecordingUpstream::default();
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;

    let first = start_media(&client, &server, &owner, "whip", &owner_stream).await;
    let second = start_media(&client, &server, &owner, "whip", &owner_stream).await;
    assert_ne!(first, second);
    assert_eq!(session_count(&state).await, 1);
    assert_eq!(recorder.deleted()[0].resource, first);

    recorder.fail_next.store(true, Ordering::SeqCst);
    let missing = bearer(client.patch(format!("{}{}", server.origin, second)), &owner)
        .body("update")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), ReqwestStatus::NOT_FOUND);
    assert_eq!(session_count(&state).await, 0);
    let rejected = bearer(client.patch(format!("{}{}", server.origin, second)), &owner)
        .body("update")
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), ReqwestStatus::FORBIDDEN);
}

#[tokio::test]
async fn initial_signaling_rechecks_authorization_and_cleans_up_on_race() {
    let recorder = RecordingUpstream {
        delay_initial: true,
        ..RecordingUpstream::default()
    };
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;

    let request_client = client.clone();
    let request_url = format!("{}/whip/{}", server.origin, owner_stream);
    let request_token = owner.token.clone();
    let initial = tokio::spawn(async move {
        request_client
            .post(request_url)
            .bearer_auth(request_token)
            .body("offer")
            .send()
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), recorder.initial_started.notified())
        .await
        .unwrap();
    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    recorder.release_initial.notify_one();

    let initial = initial.await.unwrap();
    assert_eq!(initial.status(), ReqwestStatus::FORBIDDEN);
    assert_eq!(session_count(&state).await, 0);
    let deleted = recorder.deleted();
    assert_eq!(deleted.len(), 1);
    assert!(deleted[0].resource.starts_with("/session/whip-"));
    assert!(deleted[0].resource.ends_with("?resource=whip"));
    assert_eq!(deleted[0].authorization, "Bearer upstream-token");
}

#[tokio::test]
async fn lag_after_kick_and_new_meeting_returns_only_safe_end_snapshot() {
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
    state
        .store
        .join(&room_id, "guest", None, None)
        .await
        .unwrap();
    let initial_revision = state.store.snapshot(&room_id).await.unwrap().revision;
    let (sender, receiver) = tokio::sync::broadcast::channel(1);
    let mut stream = RoomEventStream {
        receiver: BroadcastStream::new(receiver),
        state: state.clone(),
        room_id: room_id.clone(),
        user_id: "guest".to_string(),
        initial: None,
        last_revision: initial_revision,
        lagged_snapshot: None,
        done: false,
    };

    let kicked = state
        .store
        .kick(&room_id, "owner", "guest")
        .await
        .unwrap()
        .event
        .unwrap();
    sender.send(kicked).unwrap();
    let chat = state
        .store
        .add_message(&room_id, "owner", "old-meeting-secret".to_string())
        .await
        .unwrap()
        .event
        .unwrap();
    sender.send(chat).unwrap();
    let ended = state
        .store
        .end(&room_id, "owner")
        .await
        .unwrap()
        .event
        .unwrap();
    sender.send(ended).unwrap();
    let joined = state
        .store
        .join(&room_id, "owner", None, None)
        .await
        .unwrap()
        .event
        .unwrap();
    sender.send(joined).unwrap();
    let presence = state
        .store
        .set_presence(
            &room_id,
            "owner",
            None,
            Presence {
                video: true,
                ..Presence::default()
            },
        )
        .await
        .unwrap()
        .event
        .unwrap();
    sender.send(presence).unwrap();
    let new_chat = state
        .store
        .add_message(&room_id, "owner", "new-meeting-secret".to_string())
        .await
        .unwrap()
        .event
        .unwrap();
    sender.send(new_chat).unwrap();

    let current = state.store.snapshot(&room_id).await.unwrap();
    assert!(current.meeting_no.is_some());
    assert!(!current.messages.is_empty());
    assert!(!current.streams.is_empty());
    let recovered = stream.next().await.unwrap();
    let snapshot = recovered.snapshot_ref().unwrap();
    assert_eq!(snapshot.revision, current.revision);
    assert!(snapshot.meeting_no.is_none());
    assert!(snapshot.streams.is_empty());
    assert!(snapshot.participants.is_empty());
    assert!(snapshot.messages.is_empty());
    assert!(snapshot.presenter.is_empty());
    let payload = recovered.payload_json();
    assert!(!payload.contains("old-meeting-secret"));
    assert!(!payload.contains("new-meeting-secret"));
    assert!(!payload.contains(current.meeting_no.as_deref().unwrap()));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn same_user_multiple_tabs_do_not_revoke_each_other_and_leave_is_scoped() {
    let recorder = RecordingUpstream::default();
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let alice = new_user(&client, &server).await;
    let bob = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &alice).await;

    let alice_tab1 = join(&client, &server, &room_id, &alice).await;
    let alice_tab2 = join(&client, &server, &room_id, &alice).await;
    let bob_stream = join(&client, &server, &room_id, &bob).await;
    assert_ne!(alice_tab1, alice_tab2);

    // Both tabs publish their own stream and subscribe to Bob and each other
    // with ?client=<tabStreamId>; no session should be replaced or revoked.
    let s1_pub = start_media(&client, &server, &alice, "whip", &alice_tab1).await;
    let s2_pub = start_media(&client, &server, &alice, "whip", &alice_tab2).await;
    let s1_bob = start_media(
        &client,
        &server,
        &alice,
        "whep",
        &format!("{bob_stream}?client={alice_tab1}"),
    )
    .await;
    let s2_bob = start_media(
        &client,
        &server,
        &alice,
        "whep",
        &format!("{bob_stream}?client={alice_tab2}"),
    )
    .await;
    let s1_self_view = start_media(
        &client,
        &server,
        &alice,
        "whep",
        &format!("{alice_tab2}?client={alice_tab1}"),
    )
    .await;
    let _ = s1_self_view;
    assert_eq!(session_count(&state).await, 5);
    assert!(recorder.deleted().is_empty());

    // Leaving tab 2 revokes only tab 2's sessions and keeps tab 1 active.
    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &alice,
    )
    .json(&json!({ "streamId": alice_tab2 }))
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    assert!(state.store.is_active(&room_id, &alice.stream_id).await);
    let mut deleted: Vec<_> = recorder.deleted().into_iter().map(|d| d.resource).collect();
    deleted.sort();
    let mut expected = vec![s2_pub, s2_bob];
    expected.sort();
    assert_eq!(deleted, expected);

    // Kicking Bob or leaving tab 1 cleans up the remaining sessions.
    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &alice,
    )
    .json(&json!({ "streamId": alice_tab1 }))
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    assert!(!state.store.is_active(&room_id, &alice.stream_id).await);
    assert_eq!(session_count(&state).await, 0);
    let all_deleted: Vec<_> = recorder.deleted().into_iter().map(|d| d.resource).collect();
    assert!(all_deleted.contains(&s1_pub));
    assert!(all_deleted.contains(&s1_bob));
}

#[tokio::test]
async fn same_user_in_two_rooms_gets_deterministic_whip_grants() {
    let store = Store::memory();
    let room_a = store.create_room("alice").await.unwrap().room_id;
    let room_b = store.create_room("alice").await.unwrap().room_id;
    let stream_a = store
        .join(&room_a, "alice", None, None)
        .await
        .unwrap()
        .value
        .stream_id;
    let stream_b = store
        .join(&room_b, "alice", None, None)
        .await
        .unwrap()
        .value
        .stream_id;
    assert_ne!(stream_a, stream_b);
    assert_eq!(
        store
            .whip_authorization("alice", &stream_a)
            .await
            .unwrap()
            .room_id,
        room_a
    );
    assert_eq!(
        store
            .whip_authorization("alice", &stream_b)
            .await
            .unwrap()
            .room_id,
        room_b
    );
}

#[tokio::test]
async fn missing_or_inactive_rooms_do_not_grow_the_event_bus() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let missing = bearer(
        client.get(format!("{}/room/not-a-room/events", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(missing.status(), ReqwestStatus::NOT_FOUND);
    assert_eq!(state.bus.room_count(), 0);

    let room_id = new_room(&client, &server, &owner).await;
    let inactive = bearer(
        client.get(format!("{}/room/{room_id}/events", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(inactive.status(), ReqwestStatus::FORBIDDEN);
    assert_eq!(state.bus.room_count(), 0);

    join(&client, &server, &room_id, &owner).await;
    let active = bearer(
        client.get(format!("{}/room/{room_id}/events", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(active.status(), ReqwestStatus::OK);
    assert_eq!(state.bus.room_count(), 1);
}

#[tokio::test]
async fn failed_media_revocation_is_retried_by_the_retry_worker() {
    let recorder = RecordingUpstream {
        fail_delete_once: Arc::new(AtomicBool::new(true)),
        ..RecordingUpstream::default()
    };
    let upstream = serve(upstream_router(recorder.clone())).await;
    let (server, state) = spawn_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    let session = start_media(&client, &server, &owner, "whip", &owner_stream).await;

    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(session_count(&state).await, 0);
    assert_eq!(recorder.deleted().len(), 1);
    assert_eq!(state.pending_media_revocations.lock().await.len(), 1);

    crate::proxy::retry_pending_media_revocations(&state).await;
    assert_eq!(recorder.deleted().len(), 2);
    assert!(state.pending_media_revocations.lock().await.is_empty());
    assert!(recorder
        .deleted()
        .iter()
        .all(|call| call.resource == session));
}

#[tokio::test]
async fn subpath_mounted_upstream_location_normalizes_without_double_prefix() {
    type SeenRequests = Arc<std::sync::Mutex<Vec<(String, String)>>>;

    async fn mounted_upstream(
        method: Method,
        OriginalUri(uri): OriginalUri,
        State(seen): State<SeenRequests>,
    ) -> Response {
        let path = uri.path().to_string();
        seen.lock()
            .unwrap()
            .push((method.as_str().to_string(), path.clone()));
        if method == Method::POST && path.starts_with("/liveman/whip/") {
            let stream = path.trim_start_matches("/liveman/whip/");
            let location = format!("/liveman/session/{stream}/1");
            return (
                StatusCode::CREATED,
                [(header::LOCATION, HeaderValue::from_str(&location).unwrap())],
                "answer",
            )
                .into_response();
        }
        if method == Method::PATCH && path.starts_with("/liveman/session/") {
            return StatusCode::NO_CONTENT.into_response();
        }
        if method == Method::DELETE && path.starts_with("/liveman/session/") {
            return StatusCode::OK.into_response();
        }
        StatusCode::NOT_FOUND.into_response()
    }

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let router = Router::new()
        .route("/liveman/whip/{uuid}", any(mounted_upstream))
        .route("/liveman/session/{*rest}", any(mounted_upstream))
        .with_state(seen.clone());
    let upstream = serve(router).await;
    let (server, _state) = spawn_app(&format!("{}/liveman", upstream.origin)).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;

    let created = bearer(
        client.post(format!("{}/whip/{owner_stream}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(created.status(), ReqwestStatus::CREATED);
    let expected_location = format!("/session/{owner_stream}/1");
    assert_eq!(
        created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
        expected_location
    );

    let patched = bearer(
        client.patch(format!("{}{expected_location}", server.origin)),
        &owner,
    )
    .body("trickle")
    .send()
    .await
    .unwrap();
    assert_eq!(patched.status(), ReqwestStatus::NO_CONTENT);

    let deleted = bearer(
        client.delete(format!("{}{expected_location}", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(deleted.status(), ReqwestStatus::OK);

    assert_eq!(
        seen.lock().unwrap().clone(),
        vec![
            ("POST".to_string(), format!("/liveman/whip/{owner_stream}")),
            (
                "PATCH".to_string(),
                format!("/liveman/session/{owner_stream}/1"),
            ),
            (
                "DELETE".to_string(),
                format!("/liveman/session/{owner_stream}/1"),
            ),
        ]
    );
}
