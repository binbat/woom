use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{OriginalUri, Path, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, patch},
    Json, Router,
};
use serde_json::{json, Value};

use super::admin::{admin_login_token, TEST_ADMIN_PASSWORD, TEST_ADMIN_USER};
use super::*;

/// Fake Live777 with the recorder endpoints: WHIP handshake + session +
/// /api/record/* + /api/playback + /api/recordings + /api/record/object/*.
type StoredObjects = HashMap<String, (String, Vec<u8>)>;

#[derive(Clone, Default)]
struct RecorderUpstream {
    starts: Arc<Mutex<Vec<String>>>,
    start_modes: Arc<Mutex<Vec<(String, bool, bool)>>>,
    record_dirs: Arc<Mutex<Vec<String>>>,
    unique_record_dirs: Arc<AtomicBool>,
    stops: Arc<Mutex<Vec<String>>>,
    fail_first_stop: Arc<AtomicBool>,
    index_writes: Arc<Mutex<Vec<String>>>,
    transcription_requests: Arc<AtomicUsize>,
    fail_transcription: Arc<AtomicBool>,
    objects: Arc<Mutex<StoredObjects>>,
    recorder_available: Arc<AtomicBool>,
    next_id: Arc<AtomicUsize>,
}

impl RecorderUpstream {
    fn available(self) -> Self {
        self.recorder_available.store(true, Ordering::SeqCst);
        self
    }
}

async fn whip_handshake(
    State(upstream): State<RecorderUpstream>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let id = upstream.next_id.fetch_add(1, Ordering::SeqCst);
    let location = format!("/session/whip-{id}?resource=whip");
    (
        StatusCode::CREATED,
        [(header::LOCATION, HeaderValue::from_str(&location).unwrap())],
        Json(json!({ "resource": uri.path() })),
    )
        .into_response()
}

async fn session_ok() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn record_start(
    State(upstream): State<RecorderUpstream>,
    Path(stream): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    // Live777 parses a JSON StartRecordRequest and rejects other content types
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !content_type.starts_with("application/json") {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let audio = body["audio"].as_bool().unwrap_or(false);
    let video = body["video"].as_bool().unwrap_or(false);
    upstream.starts.lock().unwrap().push(stream.clone());
    upstream
        .start_modes
        .lock()
        .unwrap()
        .push((stream.clone(), audio, video));
    let record_dir = if upstream.unique_record_dirs.load(Ordering::SeqCst) {
        body["base_dir"].as_str().unwrap().to_string()
    } else {
        format!("{stream}/1762842203")
    };
    upstream
        .record_dirs
        .lock()
        .unwrap()
        .push(record_dir.clone());
    Json(json!({
        "id": stream,
        "record_id": "1762842203",
        "record_dir": record_dir,
        "mpd_path": format!("{record_dir}/manifest.mpd"),
        "audio": audio,
        "video": video,
    }))
    .into_response()
}

async fn record_stop(
    State(upstream): State<RecorderUpstream>,
    Path(stream): Path<String>,
) -> StatusCode {
    upstream.stops.lock().unwrap().push(stream);
    if upstream.fail_first_stop.swap(false, Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    StatusCode::OK
}

async fn ai_completion(
    State(upstream): State<RecorderUpstream>,
    Json(body): Json<Value>,
) -> Response {
    if body["messages"][0]["content"][0]["input_audio"].is_object() {
        upstream
            .transcription_requests
            .fetch_add(1, Ordering::SeqCst);
        if upstream.fail_transcription.load(Ordering::SeqCst) {
            return StatusCode::BAD_GATEWAY.into_response();
        }
    }
    let content = if body["messages"][0]["content"][0]["input_audio"].is_object() {
        "transcribed temporary audio"
    } else {
        "minutes from saved transcript"
    };
    Json(json!({
        "choices": [{ "message": { "role": "assistant", "content": content } }]
    }))
    .into_response()
}

async fn playback_probe(State(upstream): State<RecorderUpstream>) -> Response {
    if upstream.recorder_available.load(Ordering::SeqCst) {
        Json(json!([])).into_response()
    } else {
        StatusCode::NOT_IMPLEMENTED.into_response()
    }
}

async fn record_object(
    State(upstream): State<RecorderUpstream>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Response {
    let objects = upstream.objects.lock().unwrap();
    let Some((content_type, bytes)) = objects.get(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Mirror Live777's single-range support (bytes=N-M, inclusive)
    if let Some((start, end)) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes="))
        .and_then(|value| value.split_once('-'))
        .map(|(start, end)| {
            (
                start.parse::<usize>().unwrap_or(0),
                end.parse::<usize>()
                    .unwrap_or(bytes.len() - 1)
                    .min(bytes.len() - 1),
            )
        })
    {
        if start <= end {
            return Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_TYPE, content_type)
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{}", bytes.len()),
                )
                .body(axum::body::Body::from(bytes[start..=end].to_vec()))
                .unwrap();
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .body(axum::body::Body::from(bytes.clone()))
        .unwrap()
}

async fn recordings_index(
    State(upstream): State<RecorderUpstream>,
    method: Method,
    Json(body): Json<Value>,
) -> Response {
    upstream
        .index_writes
        .lock()
        .unwrap()
        .push(format!("{method} {body}"));
    Json(json!({ "acked": 1, "deleted": 1 })).into_response()
}

fn recorder_router(upstream: RecorderUpstream) -> Router {
    Router::new()
        .route("/whip/{uuid}", any(whip_handshake))
        .route("/session/{*rest}", any(session_ok))
        .route("/api/playback", get(playback_probe))
        .route("/v1/chat/completions", axum::routing::post(ai_completion))
        .route(
            "/api/record/{stream}",
            axum::routing::post(record_start).delete(record_stop),
        )
        .route("/api/record/object/{*path}", get(record_object))
        .route(
            "/api/recordings",
            patch(recordings_index).delete(recordings_index),
        )
        .with_state(upstream)
}

async fn spawn_recording_app(upstream_url: &str) -> (TestServer, AppState) {
    spawn_recording_app_with_store(upstream_url, false).await
}

async fn spawn_shared_recording_app(upstream_url: &str) -> (TestServer, AppState) {
    spawn_recording_app_with_store(upstream_url, true).await
}

async fn spawn_recording_app_with_store(
    upstream_url: &str,
    shared: bool,
) -> (TestServer, AppState) {
    let cfg = Config {
        secret: TEST_SECRET.to_string(),
        port: "0".to_string(),
        live777_url: upstream_url.to_string(),
        live777_token: "upstream-token".to_string(),
        log_read_token: None,
        agent_token: Some(TEST_AGENT_TOKEN.into()),
        agent_public_url: Some("http://agent.test".into()),
        caption_token: None,
        ai: woom_ai::Config {
            qwen_url: Some(format!("{upstream_url}/v1")),
            minutes_url: Some(format!("{upstream_url}/v1")),
            minutes_model: Some("minutes-test".to_string()),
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
        admin_user: Some(TEST_ADMIN_USER.to_string()),
        admin_password: Some(TEST_ADMIN_PASSWORD.to_string()),
        oidc: None,
        events_cable: false,
        database_url: "postgresql://localhost/woom-test".into(),
        usage_database: ":memory:".into(),
    };
    let store = if shared {
        Store::connect(&std::env::var("WOOM_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap()
    } else {
        Store::memory()
    };
    let state = AppState::new(Arc::new(store), crate::events::new_bus(), cfg);
    let server = serve(router(state.clone())).await;
    (server, state)
}

fn seed_recorded_audio(upstream: &RecorderUpstream, record_dir: &str) {
    let files = [
        (
            "manifest.mpd",
            &include_bytes!("../../../tests/fixtures/audio/manifest.mpd")[..],
        ),
        (
            "init.mp4",
            &include_bytes!("../../../tests/fixtures/audio/init.mp4")[..],
        ),
        (
            "segment-1.m4s",
            &include_bytes!("../../../tests/fixtures/audio/segment-1.m4s")[..],
        ),
        (
            "segment-2.m4s",
            &include_bytes!("../../../tests/fixtures/audio/segment-2.m4s")[..],
        ),
        (
            "segment-3.m4s",
            &include_bytes!("../../../tests/fixtures/audio/segment-3.m4s")[..],
        ),
    ];
    let mut objects = upstream.objects.lock().unwrap();
    for (name, bytes) in files {
        objects.insert(
            format!("{record_dir}/{name}"),
            ("audio/mp4".to_string(), bytes.to_vec()),
        );
    }
}

async fn wait_for_record(
    state: &AppState,
    meeting_no: &str,
    predicate: impl Fn(&Record) -> bool,
) -> Record {
    for _ in 0..100 {
        let record = state.store.record_by_meeting_no(meeting_no).await.unwrap();
        if predicate(&record) {
            return record;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for archived recording state");
}

async fn publish(client: &reqwest::Client, server: &TestServer, user: &TestUser, stream_id: &str) {
    let response = bearer(
        client.post(format!("{}/whip/{}", server.origin, stream_id)),
        user,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::CREATED);
}

async fn start_recording(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    user: &TestUser,
) -> reqwest::Response {
    bearer(
        client.post(format!("{}/room/{room_id}/recording", server.origin)),
        user,
    )
    .send()
    .await
    .unwrap()
}

async fn set_audio_recording(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    user: &TestUser,
    on: bool,
) -> reqwest::Response {
    let url = format!("{}/room/{room_id}/recording/audio", server.origin);
    let request = if on {
        client.post(url)
    } else {
        client.delete(url)
    };
    bearer(request, user).send().await.unwrap()
}

async fn set_minutes_recording(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    user: &TestUser,
    on: bool,
) -> reqwest::Response {
    let url = format!("{}/room/{room_id}/recording/minutes", server.origin);
    let request = if on {
        client.post(url)
    } else {
        client.delete(url)
    };
    bearer(request, user).send().await.unwrap()
}

async fn room_recording_field(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    user: &TestUser,
    field: &str,
) -> Value {
    bearer(
        client.get(format!("{}/room/{room_id}", server.origin)),
        user,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap()["meeting"][field]
        .clone()
}

async fn room_recording_at(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    user: &TestUser,
) -> Value {
    room_recording_field(client, server, room_id, user, "recordingAt").await
}

#[tokio::test]
async fn recording_toggle_requires_an_owner_and_a_meeting() {
    let upstream = serve(recorder_router(RecorderUpstream::default().available())).await;
    let (server, _state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;

    // No ongoing meeting yet.
    let response = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(response.status(), ReqwestStatus::NOT_FOUND);

    join(&client, &server, &room_id, &owner).await;
    join(&client, &server, &room_id, &guest).await;

    // Members cannot toggle recording.
    let forbidden = start_recording(&client, &server, &room_id, &guest).await;
    assert_eq!(forbidden.status(), ReqwestStatus::FORBIDDEN);

    let started = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_number());

    // Idempotent re-start.
    let again = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(again.status(), ReqwestStatus::OK);

    // Nobody publishes, so nothing reaches the upstream recorder.
    let stopped = bearer(
        client.delete(format!("{}/room/{room_id}/recording", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(stopped.status(), ReqwestStatus::NO_CONTENT);
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_null());
}

#[tokio::test]
async fn recording_streams_follow_publishers_and_stop_on_leave_and_end() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, _state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    let guest_stream = join(&client, &server, &room_id, &guest).await;
    publish(&client, &server, &owner, &owner_stream).await;
    publish(&client, &server, &guest, &guest_stream).await;
    assert!(upstream_state.starts.lock().unwrap().is_empty());

    let started = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    let mut starts = upstream_state.starts.lock().unwrap().clone();
    starts.sort();
    let mut expected = vec![owner_stream.clone(), guest_stream.clone()];
    expected.sort();
    assert_eq!(starts, expected);

    // A guest leaving mid-recording finalizes their stream only.
    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &guest,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(
        upstream_state.stops.lock().unwrap().as_slice(),
        std::slice::from_ref(&guest_stream)
    );

    // Ending the meeting stops the rest and archives the entries.
    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let mut stops = upstream_state.stops.lock().unwrap().clone();
    stops.sort();
    assert_eq!(stops, expected);

    let records = bearer(
        client.get(format!("{}/room/{room_id}/records", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let recordings = records[0]["recordings"].as_array().unwrap();
    assert_eq!(recordings.len(), 2);
    for entry in recordings {
        assert_eq!(
            entry["recordDir"],
            format!("{}/1762842203", entry["streamId"].as_str().unwrap())
        );
        assert!(entry["durationSecs"].is_number());
        assert_eq!(entry["name"], "test-user");
    }

    // The admin summary carries the recording count.
    let token = admin_login_token(&client, &server).await;
    let summaries = client
        .get(format!("{}/api/admin/records", server.origin))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(summaries[0]["recordingCount"], 2);
}

#[tokio::test]
#[ignore = "requires WOOM_TEST_DATABASE_URL"]
async fn recording_jobs_refresh_state_and_retry_failed_stops() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_shared_recording_app(&upstream.origin).await;
    sqlx_core::query::query(
        "DELETE FROM woom_jobs WHERE kind IN ('recording_reconcile', 'recording_stop')",
    )
    .execute(state.store.pool().unwrap())
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let worker_state = AppState::new(
        Arc::new(
            Store::connect(&std::env::var("WOOM_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap(),
        ),
        crate::events::new_bus(),
        state.cfg.clone(),
    );
    let stream_id = join(&client, &server, &room_id, &owner).await;
    let started = bearer(
        client.post(format!("{}/room/{room_id}/recording/audio", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(started.status(), ReqwestStatus::OK);
    publish(&client, &server, &owner, &stream_id).await;
    assert!(upstream_state.starts.lock().unwrap().is_empty());

    let tasks = crate::job_runner::spawn(worker_state.clone()).unwrap();
    for _ in 0..50 {
        if !upstream_state.starts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        upstream_state.starts.lock().unwrap().as_slice(),
        std::slice::from_ref(&stream_id)
    );
    let meeting_no = state
        .store
        .room_state(&room_id)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;
    let open = worker_state.store.meeting_recordings(&meeting_no).await;
    assert_eq!(open.len(), 1);
    assert!(open[0].duration_secs.is_none());

    upstream_state.fail_first_stop.store(true, Ordering::SeqCst);
    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    for _ in 0..80 {
        if upstream_state.stops.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        upstream_state.stops.lock().unwrap().as_slice(),
        &[stream_id.clone(), stream_id.clone()]
    );
    state.store.refresh().await.unwrap();
    let record = state.store.record_by_meeting_no(&meeting_no).await.unwrap();
    assert_eq!(record.recordings.len(), 1);
    assert!(record.recordings[0].duration_secs.is_some());
    worker_state.begin_drain();
    tokio::time::timeout(std::time::Duration::from_secs(5), tasks)
        .await
        .unwrap()
        .unwrap();
    let status: String = sqlx_core::query_scalar::query_scalar(
        "SELECT status FROM woom_jobs WHERE kind = 'recording_stop' AND resource = $1",
    )
    .bind(format!("{room_id}:{meeting_no}:{stream_id}"))
    .fetch_one(state.store.pool().unwrap())
    .await
    .unwrap();
    assert_eq!(status, "completed");
}

#[tokio::test]
#[ignore = "requires WOOM_TEST_DATABASE_URL"]
async fn recording_reconcile_does_not_stop_after_worker_restart() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_shared_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let stream_id = join(&client, &server, &room_id, &owner).await;
    let started = bearer(
        client.post(format!("{}/room/{room_id}/recording/audio", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(started.status(), ReqwestStatus::OK);
    let published = bearer(
        client.post(format!("{}/whip/{stream_id}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(published.status(), ReqwestStatus::CREATED);
    crate::recorder::reconcile(&state).await;
    for _ in 0..50 {
        if !upstream_state.starts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        upstream_state
            .starts
            .lock()
            .unwrap()
            .iter()
            .filter(|stream| *stream == &stream_id)
            .count(),
        1
    );
    let meeting_no = state
        .store
        .room_state(&room_id)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;
    let open = state.store.meeting_recordings(&meeting_no).await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].kind, crate::model::RecordingKind::Audio);
    assert!(!open[0].minutes);
    assert!(!open[0].transcription_only);
    assert_eq!(open[0].stream_id, stream_id);
    assert!(open[0].duration_secs.is_none());
    assert!(state.store.room_has_media_sessions(&room_id).await);
    let sessions: Vec<_> = state
        .store
        .media_sessions()
        .await
        .into_iter()
        .filter(|session| session.room_id == room_id && session.meeting_no == meeting_no)
        .collect();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].kind, "whip");
    assert_eq!(sessions[0].stream_id, stream_id);
    assert_eq!(sessions[0].meeting_no, meeting_no);
    let meeting = state
        .store
        .room_state(&room_id)
        .await
        .unwrap()
        .meeting
        .unwrap();
    assert!(meeting.audio_recording_at.is_some());
    assert!(meeting.recording_at.is_none());
    assert!(meeting.minutes_recording_at.is_none());
    assert!(!upstream_state.stops.lock().unwrap().contains(&stream_id));

    let restarted = AppState::new(
        Arc::new(
            Store::connect(&std::env::var("WOOM_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap(),
        ),
        crate::events::new_bus(),
        state.cfg.clone(),
    );
    restarted.store.refresh().await.unwrap();
    crate::recorder::reconcile(&restarted).await;
    assert!(!upstream_state.stops.lock().unwrap().contains(&stream_id));
    assert_eq!(
        upstream_state
            .starts
            .lock()
            .unwrap()
            .iter()
            .filter(|stream| *stream == &stream_id)
            .count(),
        1
    );
}

#[tokio::test]
async fn recording_starts_for_late_publishers() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, _state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;

    // Recording is on before anyone publishes; publishing picks it up.
    let started = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    assert!(upstream_state.starts.lock().unwrap().is_empty());
    publish(&client, &server, &owner, &owner_stream).await;
    assert_eq!(
        upstream_state.starts.lock().unwrap().as_slice(),
        std::slice::from_ref(&owner_stream)
    );
}

#[tokio::test]
async fn screen_streams_skip_audio_capture_and_record_video_without_audio() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    let screen_stream = join_screen(&client, &server, &room_id, &owner, &owner_stream).await;

    assert_eq!(
        set_audio_recording(&client, &server, &room_id, &owner, true)
            .await
            .status(),
        ReqwestStatus::OK
    );
    publish(&client, &server, &owner, &owner_stream).await;
    publish(&client, &server, &owner, &screen_stream).await;
    assert_eq!(
        upstream_state.starts.lock().unwrap().as_slice(),
        std::slice::from_ref(&owner_stream)
    );

    assert_eq!(
        set_minutes_recording(&client, &server, &room_id, &owner, true)
            .await
            .status(),
        ReqwestStatus::OK
    );
    assert_eq!(
        upstream_state.starts.lock().unwrap().as_slice(),
        &[owner_stream.clone(), owner_stream.clone()]
    );

    let started = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    let modes = upstream_state.start_modes.lock().unwrap().clone();
    let mut latest = modes[modes.len() - 2..].to_vec();
    latest.sort_by(|left, right| left.0.cmp(&right.0));
    let mut expected = vec![
        (owner_stream.clone(), true, true),
        (screen_stream.clone(), false, true),
    ];
    expected.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(latest, expected);

    let snapshot = state.store.snapshot(&room_id).await.unwrap();
    let recordings = state
        .store
        .meeting_recordings(&snapshot.meeting_no.unwrap())
        .await;
    let screen = recordings
        .iter()
        .find(|entry| entry.stream_id == screen_stream && entry.duration_secs.is_none())
        .unwrap();
    assert_eq!(screen.kind, crate::model::RecordingKind::Video);
    assert!(!screen.minutes);
    assert!(!screen.transcription_only);
}

#[tokio::test]
async fn audio_and_video_recording_switches_are_independent() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, _state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    publish(&client, &server, &owner, &owner_stream).await;

    let started = set_audio_recording(&client, &server, &room_id, &owner, true).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_null());
    assert!(
        room_recording_field(&client, &server, &room_id, &owner, "audioRecordingAt")
            .await
            .is_number()
    );
    assert_eq!(
        upstream_state.start_modes.lock().unwrap().as_slice(),
        &[(owner_stream.clone(), true, false)]
    );

    let started = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_number());
    assert!(
        room_recording_field(&client, &server, &room_id, &owner, "audioRecordingAt")
            .await
            .is_number()
    );
    assert_eq!(
        upstream_state.start_modes.lock().unwrap().as_slice(),
        &[
            (owner_stream.clone(), true, false),
            (owner_stream.clone(), true, true)
        ]
    );
    assert_eq!(upstream_state.stops.lock().unwrap().len(), 1);

    let stopped = set_audio_recording(&client, &server, &room_id, &owner, false).await;
    assert_eq!(stopped.status(), ReqwestStatus::NO_CONTENT);
    assert!(
        room_recording_field(&client, &server, &room_id, &owner, "audioRecordingAt")
            .await
            .is_null()
    );
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_number());
    assert_eq!(upstream_state.start_modes.lock().unwrap().len(), 2);
    assert_eq!(upstream_state.stops.lock().unwrap().len(), 1);

    let started = set_audio_recording(&client, &server, &room_id, &owner, true).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    assert_eq!(upstream_state.start_modes.lock().unwrap().len(), 2);
    assert_eq!(upstream_state.stops.lock().unwrap().len(), 1);

    let stopped = bearer(
        client.delete(format!("{}/room/{room_id}/recording", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(stopped.status(), ReqwestStatus::NO_CONTENT);
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_null());
    assert!(
        room_recording_field(&client, &server, &room_id, &owner, "audioRecordingAt")
            .await
            .is_number()
    );
    assert_eq!(upstream_state.start_modes.lock().unwrap().len(), 3);
    assert_eq!(
        upstream_state.start_modes.lock().unwrap()[2],
        (owner_stream.clone(), true, false)
    );
    assert_eq!(upstream_state.stops.lock().unwrap().len(), 2);

    let stopped = set_audio_recording(&client, &server, &room_id, &owner, false).await;
    assert_eq!(stopped.status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(upstream_state.stops.lock().unwrap().len(), 3);

    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let records = bearer(
        client.get(format!("{}/room/{room_id}/records", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let recordings = records[0]["recordings"].as_array().unwrap();
    assert_eq!(recordings.len(), 3);
    assert_eq!(recordings[0]["kind"], "audio");
    assert_eq!(recordings[1]["kind"], "video");
    assert_eq!(recordings[2]["kind"], "audio");
    assert!(recordings
        .iter()
        .all(|entry| entry["durationSecs"].is_number()));
}

#[tokio::test]
async fn temporary_minutes_audio_is_deleted_only_after_transcription() {
    let upstream_state = RecorderUpstream::default().available();
    upstream_state
        .unique_record_dirs
        .store(true, Ordering::SeqCst);
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    publish(&client, &server, &owner, &owner_stream).await;

    let started = set_minutes_recording(&client, &server, &room_id, &owner, true).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_null());
    assert!(
        room_recording_field(&client, &server, &room_id, &owner, "minutesRecordingAt")
            .await
            .is_number()
    );
    assert_eq!(
        upstream_state.start_modes.lock().unwrap().as_slice(),
        &[(owner_stream.clone(), true, false)]
    );
    let record_dir = upstream_state.record_dirs.lock().unwrap()[0].clone();
    seed_recorded_audio(&upstream_state, &record_dir);
    let meeting_no = state
        .store
        .room_state(&room_id)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;

    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let record = wait_for_record(&state, &meeting_no, |record| {
        record.audio_transcription_status == "completed" && record.recordings.is_empty()
    })
    .await;
    assert!(record
        .audio_transcript
        .contains("transcribed temporary audio"));
    assert!(record.transcription_audio_deleted_at.is_some());
    assert!(upstream_state
        .index_writes
        .lock()
        .unwrap()
        .iter()
        .any(|write| write.starts_with("DELETE") && write.contains("delete_files")));
    let transcription_requests = upstream_state.transcription_requests.load(Ordering::SeqCst);

    let minutes = bearer(
        client.post(format!(
            "{}/room/{room_id}/records/{meeting_no}/minutes",
            server.origin
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(minutes.status(), ReqwestStatus::OK);
    assert_eq!(
        minutes.json::<Value>().await.unwrap()["minutes"],
        "minutes from saved transcript"
    );

    let cached = bearer(
        client.post(format!(
            "{}/room/{room_id}/records/{meeting_no}/transcription",
            server.origin
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(cached.status(), ReqwestStatus::OK);
    assert_eq!(cached.json::<Value>().await.unwrap()["cached"], true);
    let forced = bearer(
        client.post(format!(
            "{}/room/{room_id}/records/{meeting_no}/transcription?force=true",
            server.origin
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(forced.status(), ReqwestStatus::BAD_REQUEST);
    assert_eq!(
        upstream_state.transcription_requests.load(Ordering::SeqCst),
        transcription_requests
    );
}

#[tokio::test]
#[ignore = "requires WOOM_TEST_DATABASE_URL"]
async fn lost_transcription_lease_does_not_overwrite_successor_state() {
    let upstream_state = RecorderUpstream::default().available();
    upstream_state
        .fail_transcription
        .store(true, Ordering::SeqCst);
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_shared_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let (_owner, _outsider, room_id, meeting_no, owner_stream) =
        archived_recording(&client, &server).await;
    seed_recorded_audio(&upstream_state, &format!("{owner_stream}/1762842203"));
    state
        .store
        .update_audio_transcription(&room_id, &meeting_no, "processing", None, None, None)
        .await
        .unwrap();
    let job = crate::execution::Job {
        id: uuid::Uuid::new_v4().to_string(),
        kind: "audio_transcription".into(),
        resource: format!("{room_id}:{meeting_no}"),
        payload: serde_json::json!({"roomId": room_id, "meetingNo": meeting_no}),
        status: "running".into(),
        owner: Some("stale-worker".into()),
        epoch: 1,
        attempt: 1,
        error: String::new(),
    };
    crate::job_runner::process_transcription(&state, job).await;
    let record = state.store.record_by_meeting_no(&meeting_no).await.unwrap();
    assert_eq!(record.audio_transcription_status, "processing");
    assert!(record.audio_transcript.is_empty());
}

#[tokio::test]
async fn failed_minutes_transcription_retains_audio_for_retry() {
    let upstream_state = RecorderUpstream::default().available();
    upstream_state
        .unique_record_dirs
        .store(true, Ordering::SeqCst);
    upstream_state
        .fail_transcription
        .store(true, Ordering::SeqCst);
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    publish(&client, &server, &owner, &owner_stream).await;
    let started = set_minutes_recording(&client, &server, &room_id, &owner, true).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    let record_dir = upstream_state.record_dirs.lock().unwrap()[0].clone();
    seed_recorded_audio(&upstream_state, &record_dir);
    let meeting_no = state
        .store
        .room_state(&room_id)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;

    let left = bearer(
        client.post(format!("{}/room/{room_id}/leave", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(left.status(), ReqwestStatus::NO_CONTENT);
    let failed = wait_for_record(&state, &meeting_no, |record| {
        record.audio_transcription_status == "failed"
    })
    .await;
    assert_eq!(failed.recordings.len(), 1);
    assert!(failed.recordings[0].transcription_only);
    assert!(failed.transcription_audio_deleted_at.is_none());
    assert!(upstream_state.index_writes.lock().unwrap().is_empty());
    for _ in 0..100 {
        if !state
            .transcription_tasks
            .lock()
            .await
            .contains(&format!("{room_id}:{meeting_no}"))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    upstream_state
        .fail_transcription
        .store(false, Ordering::SeqCst);
    let retry = bearer(
        client.post(format!(
            "{}/room/{room_id}/records/{meeting_no}/transcription",
            server.origin
        )),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(retry.status(), ReqwestStatus::ACCEPTED);
    let completed = wait_for_record(&state, &meeting_no, |record| {
        record.audio_transcription_status == "completed" && record.recordings.is_empty()
    })
    .await;
    assert!(completed.transcription_audio_deleted_at.is_some());
}

#[tokio::test]
async fn minutes_cleanup_preserves_retained_audio_segments() {
    let upstream_state = RecorderUpstream::default().available();
    upstream_state
        .unique_record_dirs
        .store(true, Ordering::SeqCst);
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    let owner_stream = join(&client, &server, &room_id, &owner).await;
    publish(&client, &server, &owner, &owner_stream).await;
    assert_eq!(
        set_minutes_recording(&client, &server, &room_id, &owner, true)
            .await
            .status(),
        ReqwestStatus::OK
    );
    assert_eq!(
        set_audio_recording(&client, &server, &room_id, &owner, true)
            .await
            .status(),
        ReqwestStatus::OK
    );
    let record_dirs = upstream_state.record_dirs.lock().unwrap().clone();
    assert_eq!(record_dirs.len(), 2);
    for record_dir in &record_dirs {
        seed_recorded_audio(&upstream_state, record_dir);
    }
    let meeting_no = state
        .store
        .room_state(&room_id)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;

    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let record = wait_for_record(&state, &meeting_no, |record| {
        record.audio_transcription_status == "completed" && record.recordings.len() == 1
    })
    .await;
    assert_eq!(record.recordings[0].record_dir, record_dirs[1]);
    assert!(record.recordings[0].minutes);
    assert!(!record.recordings[0].transcription_only);
    assert!(record.transcription_audio_deleted_at.is_some());
    let writes = upstream_state.index_writes.lock().unwrap();
    assert!(writes
        .iter()
        .any(|write| write.contains(record_dirs[0].rsplit('/').next().unwrap())));
    assert!(!writes
        .iter()
        .any(|write| write.contains(record_dirs[1].rsplit('/').next().unwrap())));
}

#[tokio::test]
async fn recording_toggle_surfaces_a_missing_recorder_feature() {
    // Upstream without the recorder feature: /api/playback answers 501.
    let upstream = serve(recorder_router(RecorderUpstream::default())).await;
    let (server, _state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room_id = new_room(&client, &server, &owner).await;
    join(&client, &server, &room_id, &owner).await;

    let response = start_recording(&client, &server, &room_id, &owner).await;
    assert_eq!(response.status(), ReqwestStatus::SERVICE_UNAVAILABLE);
    assert!(room_recording_at(&client, &server, &room_id, &owner)
        .await
        .is_null());
    let audio = set_audio_recording(&client, &server, &room_id, &owner, true).await;
    assert_eq!(audio.status(), ReqwestStatus::SERVICE_UNAVAILABLE);
    assert!(
        room_recording_field(&client, &server, &room_id, &owner, "audioRecordingAt")
            .await
            .is_null()
    );
}

/// Seed an archived meeting with one recorded stream; returns the ids.
async fn archived_recording(
    client: &reqwest::Client,
    server: &TestServer,
) -> (TestUser, TestUser, String, String, String) {
    let owner = new_user(client, server).await;
    let outsider = new_user(client, server).await;
    let room_id = new_room(client, server, &owner).await;
    let owner_stream = join(client, server, &room_id, &owner).await;
    publish(client, server, &owner, &owner_stream).await;
    let started = start_recording(client, server, &room_id, &owner).await;
    assert_eq!(started.status(), ReqwestStatus::OK);
    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    let records = bearer(
        client.get(format!("{}/room/{room_id}/records", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let meeting_no = records[0]["meetingNo"].as_str().unwrap().to_string();
    (owner, outsider, room_id, meeting_no, owner_stream)
}

#[tokio::test]
async fn playback_proxy_serves_objects_with_tickets() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, _state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let (owner, outsider, room_id, meeting_no, owner_stream) =
        archived_recording(&client, &server).await;

    let manifest_path = format!("{}/1762842203/manifest.mpd", owner_stream);
    upstream_state.objects.lock().unwrap().insert(
        manifest_path.clone(),
        ("application/dash+xml".to_string(), b"<MPD/>".to_vec()),
    );

    // Only the owner or a meeting participant gets a ticket.
    let forbidden = bearer(
        client.post(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/ticket",
            server.origin
        )),
        &outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(forbidden.status(), ReqwestStatus::FORBIDDEN);
    let ticket = bearer(
        client.post(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/ticket",
            server.origin
        )),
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

    let playback_url = || {
        format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/{manifest_path}",
            server.origin
        )
    };
    let unauthorized = client.get(playback_url()).send().await.unwrap();
    assert_eq!(unauthorized.status(), ReqwestStatus::UNAUTHORIZED);
    let wrong_ticket = client
        .get(format!("{}?ticket=wrong", playback_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_ticket.status(), ReqwestStatus::UNAUTHORIZED);

    let manifest = client
        .get(format!("{}?ticket={ticket}", playback_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(manifest.status(), ReqwestStatus::OK);
    assert_eq!(
        manifest.headers()[header::CONTENT_TYPE.as_str()],
        "application/dash+xml"
    );
    assert_eq!(manifest.text().await.unwrap(), "<MPD/>");

    // Range requests pass through to Live777 (206 + Content-Range + slice)
    let ranged = client
        .get(format!("{}?ticket={ticket}", playback_url()))
        .header(header::RANGE.as_str(), "bytes=1-4")
        .send()
        .await
        .unwrap();
    assert_eq!(ranged.status(), ReqwestStatus::PARTIAL_CONTENT);
    assert_eq!(
        ranged.headers()[header::CONTENT_RANGE.as_str()],
        "bytes 1-4/6"
    );
    assert_eq!(ranged.text().await.unwrap(), "MPD/");

    // Paths outside the meeting's record dirs are not served.
    let outside = client
        .get(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/other/1762842203/manifest.mpd?ticket={ticket}",
            server.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(outside.status(), ReqwestStatus::NOT_FOUND);

    // The admin ticket route unlocks the admin playback URL.
    let admin_token = admin_login_token(&client, &server).await;
    let admin_ticket = client
        .post(format!(
            "{}/api/admin/records/{meeting_no}/playback/ticket",
            server.origin
        ))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    let admin_manifest = client
        .get(format!(
            "{}/api/admin/records/{meeting_no}/playback/{manifest_path}?ticket={admin_ticket}",
            server.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_manifest.status(), ReqwestStatus::OK);
    // User tokens do not pass as playback tickets.
    let bearer_is_not_ticket = client
        .get(playback_url())
        .bearer_auth(&owner.token)
        .send()
        .await
        .unwrap();
    assert_eq!(bearer_is_not_ticket.status(), ReqwestStatus::UNAUTHORIZED);
}

#[tokio::test]
async fn admin_deletes_recording_entries() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, _state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let (_owner, _outsider, _room_id, meeting_no, owner_stream) =
        archived_recording(&client, &server).await;
    let token = admin_login_token(&client, &server).await;
    let record_dir = format!("{}/1762842203", owner_stream);

    let deleted = client
        .delete(format!(
            "{}/api/admin/records/{meeting_no}/recordings/{record_dir}",
            server.origin
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), ReqwestStatus::NO_CONTENT);

    let detail = client
        .get(format!("{}/api/admin/records/{meeting_no}", server.origin))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(detail["recordings"].as_array().unwrap().len(), 0);

    let again = client
        .delete(format!(
            "{}/api/admin/records/{meeting_no}/recordings/{record_dir}",
            server.origin
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), ReqwestStatus::NOT_FOUND);

    // The Live777 index row is acked, then deleted with files removed.
    let writes = upstream_state.index_writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 2);
    assert!(writes[0].starts_with("PATCH"));
    assert!(writes[1].starts_with("DELETE"));
    assert!(writes[1].contains("\"delete_files\":true"));
    assert!(writes[0].contains(&owner_stream));
    assert!(writes[0].contains("1762842203"));
}

#[tokio::test]
async fn playback_tickets_are_stateless_signed_jwts() {
    let upstream_state = RecorderUpstream::default().available();
    let upstream = serve(recorder_router(upstream_state.clone())).await;
    let (server, state) = spawn_recording_app(&upstream.origin).await;
    let client = reqwest::Client::new();
    let (owner, _outsider, room_id, meeting_no, owner_stream) =
        archived_recording(&client, &server).await;

    let manifest_path = format!("{owner_stream}/1762842203/manifest.mpd");
    upstream_state.objects.lock().unwrap().insert(
        manifest_path.clone(),
        ("application/dash+xml".to_string(), b"<MPD/>".to_vec()),
    );

    let ticket = bearer(
        client.post(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/ticket",
            server.origin
        )),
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
            "{}/room/{room_id}/records/{meeting_no}/playback/{manifest_path}?ticket={ticket}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), ReqwestStatus::OK);

    let mut other_cfg = state.cfg.clone();
    other_cfg.secret = "other-secret-0123456789abcdef0123456789".to_string();
    let other_secret_state =
        AppState::new(state.store.clone(), crate::events::new_bus(), other_cfg);
    let other_secret = serve(router(other_secret_state)).await;
    let wrong_secret = client
        .get(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/{manifest_path}?ticket={ticket}",
            other_secret.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_secret.status(), ReqwestStatus::UNAUTHORIZED);

    let past = crate::store::now_secs() - 10;
    let expired = sign_ticket(
        &state.cfg.secret,
        &PlaybackClaims {
            meeting_no: meeting_no.clone(),
            playback: true,
            exp: (past + 5) as usize,
            iat: past as usize,
            nbf: past as usize,
        },
    )
    .unwrap();
    let expired_res = client
        .get(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/{manifest_path}?ticket={expired}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(expired_res.status(), ReqwestStatus::UNAUTHORIZED);

    let sse_ticket = sign_ticket(
        &state.cfg.secret,
        &EventTicketClaims {
            room_id: room_id.clone(),
            user_id: owner.stream_id.clone(),
            event_ticket: true,
            exp: (crate::store::now_secs() + 60) as usize,
            iat: crate::store::now_secs() as usize,
            nbf: crate::store::now_secs() as usize,
        },
    )
    .unwrap();
    let wrong_kind = client
        .get(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/{manifest_path}?ticket={sse_ticket}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_kind.status(), ReqwestStatus::UNAUTHORIZED);

    let admin_token = admin_login_token(&client, &server).await;
    let admin_as_ticket = client
        .get(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/{manifest_path}?ticket={admin_token}",
            replica.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_as_ticket.status(), ReqwestStatus::UNAUTHORIZED);

    let user_as_ticket = client
        .get(format!(
            "{}/room/{room_id}/records/{meeting_no}/playback/{manifest_path}?ticket={}",
            replica.origin, owner.token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(user_as_ticket.status(), ReqwestStatus::UNAUTHORIZED);
}
