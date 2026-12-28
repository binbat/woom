use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};

use super::*;

const TEST_MINUTES_MODEL: &str = "test-model";
const TEST_MINUTES_API_KEY: &str = "minutes-api-key";
pub(super) const MINUTES_MARKDOWN: &str = "## 纪要";

#[derive(Clone, Default)]
pub(super) struct MockMinutes {
    pub(super) requests: Arc<Mutex<Vec<(String, Value)>>>,
    status: StatusCode,
    echo: bool,
}

async fn mock_chat_completions(
    State(mock): State<MockMinutes>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    mock.requests
        .lock()
        .unwrap()
        .push((authorization, body.clone()));
    if mock.status != StatusCode::OK {
        return mock.status.into_response();
    }
    let content = if mock.echo {
        body["messages"]
            .as_array()
            .and_then(|messages| messages.get(1))
            .and_then(|message| message["content"].as_str())
            .map(|user| format!("cleaned: {user}"))
            .unwrap_or_default()
    } else {
        MINUTES_MARKDOWN.to_string()
    };
    Json(json!({
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
        }]
    }))
    .into_response()
}

async fn spawn_minutes_upstream_with(status: StatusCode, echo: bool) -> (TestServer, MockMinutes) {
    let mock = MockMinutes {
        status,
        echo,
        ..MockMinutes::default()
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(mock.clone());
    (serve(app).await, mock)
}

pub(super) async fn spawn_minutes_upstream(status: StatusCode) -> (TestServer, MockMinutes) {
    spawn_minutes_upstream_with(status, false).await
}

async fn spawn_app_with_minutes(minutes_url: Option<&str>) -> (TestServer, AppState) {
    spawn_app_with_providers(minutes_url, None).await
}

async fn spawn_app_with_providers(
    minutes_url: Option<&str>,
    fallback_url: Option<&str>,
) -> (TestServer, AppState) {
    spawn_app_with_providers_and_store(minutes_url, fallback_url, false).await
}

async fn spawn_shared_app_with_minutes(minutes_url: &str) -> (TestServer, AppState) {
    spawn_app_with_providers_and_store(Some(minutes_url), None, true).await
}

async fn spawn_app_with_providers_and_store(
    minutes_url: Option<&str>,
    fallback_url: Option<&str>,
    shared: bool,
) -> (TestServer, AppState) {
    let cfg = Config {
        secret: TEST_SECRET.to_string(),
        port: "0".to_string(),
        live777_url: "http://127.0.0.1:9".to_string(),
        live777_token: "upstream-token".to_string(),
        log_read_token: None,
        agent_token: Some(TEST_AGENT_TOKEN.into()),
        agent_public_url: Some("http://agent.test".into()),
        caption_token: Some(TEST_CAPTION_TOKEN.to_string()),
        ai: woom_ai::Config {
            qwen_url: minutes_url.map(str::to_string),
            qwen_api_key: minutes_url.map(|_| TEST_MINUTES_API_KEY.to_string()),
            minutes_url: minutes_url.map(str::to_string),
            minutes_model: minutes_url.map(|_| TEST_MINUTES_MODEL.to_string()),
            minutes_api_key: minutes_url.map(|_| TEST_MINUTES_API_KEY.to_string()),
            asr_model: "qwen3-asr-flash".to_string(),
            minutes_fallback_url: fallback_url.map(str::to_string),
            minutes_fallback_model: fallback_url.map(|_| "fallback-model".to_string()),
            minutes_fallback_api_key: fallback_url.map(|_| "fallback-api-key".to_string()),
            caption_stt_provider: woom_ai::CaptionSttProvider::Qwen,
            realtime_asr_model: "fun-asr-realtime".to_string(),
            realtime_asr_ws_url: None,
            caption_stt_fallback_ws_url: None,
            caption_correction_model: "qwen3-asr-flash".to_string(),
            corrector_url: None,
            usage_database: Some(":memory:".into()),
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

#[tokio::test]
async fn minutes_falls_back_when_primary_provider_fails() {
    let (primary, primary_mock) = spawn_minutes_upstream(StatusCode::BAD_GATEWAY).await;
    let (fallback, fallback_mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let primary_url = format!("{}/v1", primary.origin);
    let fallback_url = format!("{}/v1", fallback.origin);
    let (server, _) = spawn_app_with_providers(Some(&primary_url), Some(&fallback_url)).await;
    let client = reqwest::Client::new();
    let archived = archived_meeting(&client, &server, true).await;

    let response = bearer(
        post_minutes(&client, &server, &archived.room_id, &archived.meeting_no),
        &archived.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["minutes"],
        MINUTES_MARKDOWN
    );
    assert_eq!(primary_mock.requests.lock().unwrap().len(), 1);
    assert_eq!(fallback_mock.requests.lock().unwrap().len(), 1);
    assert_eq!(
        fallback_mock.requests.lock().unwrap()[0].0,
        "Bearer fallback-api-key"
    );

    server.task.abort();
    primary.task.abort();
    fallback.task.abort();
}

#[tokio::test]
async fn minutes_use_the_transcript_regenerated_from_recordings_when_available() {
    let (upstream, mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let base_url = format!("{}/v1", upstream.origin);
    let (server, state) = spawn_app_with_minutes(Some(&base_url)).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;
    state
        .store
        .update_audio_transcription(
            &meeting.room_id,
            &meeting.meeting_no,
            "completed",
            Some("speaker: regenerated from the audio".to_string()),
            None,
            None,
        )
        .await
        .unwrap();

    let response = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    let requests = mock.requests.lock().unwrap();
    let prompt = requests[0].1["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("regenerated from the audio"));
    assert!(!prompt.contains("draft in progress"));

    server.task.abort();
    upstream.task.abort();
}

pub(super) struct ArchivedMeeting {
    pub(super) owner: TestUser,
    pub(super) guest: TestUser,
    pub(super) outsider: TestUser,
    pub(super) room_id: String,
    pub(super) meeting_no: String,
}

pub(super) async fn archived_meeting(
    client: &reqwest::Client,
    server: &TestServer,
    with_captions: bool,
) -> ArchivedMeeting {
    let owner = new_user(client, server).await;
    let guest = new_user(client, server).await;
    let outsider = new_user(client, server).await;
    let room_id = new_room(client, server, &owner).await;
    let meeting_no = bearer(
        client.post(format!("{}/room/{room_id}/join", server.origin)),
        &owner,
    )
    .json(&json!({ "name": "owner-name" }))
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap()["meetingNo"]
        .as_str()
        .unwrap()
        .to_string();
    join(client, server, &room_id, &guest).await;
    if with_captions {
        for (user_id, text, is_final) in [
            (owner.stream_id.as_str(), "draft in progress", false),
            (owner.stream_id.as_str(), "hello world", true),
            (guest.stream_id.as_str(), "second speaker", true),
        ] {
            let caption = post_caption(
                client,
                server,
                &room_id,
                json!({ "userId": user_id, "text": text, "isFinal": is_final }),
            )
            .await;
            assert_eq!(caption.status(), ReqwestStatus::CREATED);
        }
    }
    let ended = bearer(
        client.post(format!("{}/room/{room_id}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(ended.status(), ReqwestStatus::NO_CONTENT);
    ArchivedMeeting {
        owner,
        guest,
        outsider,
        room_id,
        meeting_no,
    }
}

fn post_minutes(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    meeting_no: &str,
) -> RequestBuilder {
    client.post(format!(
        "{}/room/{room_id}/records/{meeting_no}/minutes",
        server.origin
    ))
}

fn post_cleanup(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    meeting_no: &str,
) -> RequestBuilder {
    client.post(format!(
        "{}/room/{room_id}/records/{meeting_no}/cleanup",
        server.origin
    ))
}

fn post_audio_transcription(
    client: &reqwest::Client,
    server: &TestServer,
    room_id: &str,
    meeting_no: &str,
    force: bool,
) -> RequestBuilder {
    client.post(format!(
        "{}/room/{room_id}/records/{meeting_no}/transcription{}",
        server.origin,
        if force { "?force=true" } else { "" }
    ))
}

#[tokio::test]
#[ignore = "requires WOOM_TEST_DATABASE_URL"]
async fn shared_artifacts_are_generated_by_worker_and_drain_cleanly() {
    let (upstream, _) = spawn_minutes_upstream(StatusCode::OK).await;
    let base_url = format!("{}/v1", upstream.origin);
    let (server, state) = spawn_shared_app_with_minutes(&base_url).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;
    let response = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::ACCEPTED);
    let worker = crate::job_runner::spawn(state.clone()).unwrap();
    let mut generated = String::new();
    for _ in 0..50 {
        if let Ok(record) = state.store.record_by_meeting_no(&meeting.meeting_no).await {
            if !record.minutes.is_empty() {
                generated = record.minutes;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(generated, MINUTES_MARKDOWN);
    state.begin_drain();
    tokio::time::timeout(std::time::Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn audio_transcription_requires_provider_record_and_participant_access() {
    let client = reqwest::Client::new();
    let (disabled_server, _) = spawn_app_with_minutes(None).await;
    let disabled_meeting = archived_meeting(&client, &disabled_server, true).await;
    let disabled = bearer(
        post_audio_transcription(
            &client,
            &disabled_server,
            &disabled_meeting.room_id,
            &disabled_meeting.meeting_no,
            false,
        ),
        &disabled_meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(disabled.status(), ReqwestStatus::NOT_FOUND);

    let (upstream, _) = spawn_minutes_upstream(StatusCode::OK).await;
    let base_url = format!("{}/v1", upstream.origin);
    let (server, _) = spawn_app_with_minutes(Some(&base_url)).await;
    let meeting = archived_meeting(&client, &server, true).await;
    let forbidden = bearer(
        post_audio_transcription(
            &client,
            &server,
            &meeting.room_id,
            &meeting.meeting_no,
            false,
        ),
        &meeting.outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(forbidden.status(), ReqwestStatus::FORBIDDEN);

    let no_recordings = bearer(
        post_audio_transcription(
            &client,
            &server,
            &meeting.room_id,
            &meeting.meeting_no,
            false,
        ),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(no_recordings.status(), ReqwestStatus::BAD_REQUEST);

    disabled_server.task.abort();
    upstream.task.abort();
    server.task.abort();
}

#[tokio::test]
async fn minutes_is_not_found_without_configuration_or_token() {
    let client = reqwest::Client::new();
    let (disabled, _state) = spawn_app_with_minutes(None).await;
    let meeting = archived_meeting(&client, &disabled, true).await;
    let response = bearer(
        post_minutes(&client, &disabled, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::NOT_FOUND);

    let (server, _state) = spawn_app_with_minutes(Some("http://127.0.0.1:9/v1")).await;
    let meeting = archived_meeting(&client, &server, true).await;
    let anonymous = post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no)
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), ReqwestStatus::UNAUTHORIZED);
    let wrong_token = post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no)
        .bearer_auth(TEST_CAPTION_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_token.status(), ReqwestStatus::UNAUTHORIZED);
}

#[tokio::test]
async fn minutes_requires_an_owner_or_record_participant() {
    let (upstream, _mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;

    let outsider = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(outsider.status(), ReqwestStatus::FORBIDDEN);
    let guest = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.guest,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(guest.status(), ReqwestStatus::OK);
}

#[tokio::test]
async fn minutes_unknown_room_or_meeting_is_not_found() {
    let (upstream, _mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;

    let unknown_room = bearer(
        post_minutes(&client, &server, "000-000-000", &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(unknown_room.status(), ReqwestStatus::NOT_FOUND);
    let unknown_meeting = bearer(
        post_minutes(&client, &server, &meeting.room_id, "no-such-meeting"),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(unknown_meeting.status(), ReqwestStatus::NOT_FOUND);
    let empty_room = new_room(&client, &server, &meeting.owner).await;
    let no_record = bearer(
        post_minutes(&client, &server, &empty_room, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(no_record.status(), ReqwestStatus::NOT_FOUND);
}

#[tokio::test]
async fn minutes_without_a_transcript_is_bad_request() {
    let (upstream, _mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, false).await;
    let response = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::BAD_REQUEST);
    assert!(response_text(response).await.contains("no transcript"));
}

#[tokio::test]
async fn minutes_returns_markdown_and_sends_the_final_transcript() {
    let (upstream, mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;

    let response = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["minutes"], MINUTES_MARKDOWN);
    assert_eq!(body["cached"], false);

    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let (authorization, body) = &requests[0];
    assert_eq!(authorization, &format!("Bearer {TEST_MINUTES_API_KEY}"));
    assert_eq!(body["model"], TEST_MINUTES_MODEL);
    assert_eq!(body["stream"], false);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    assert!(messages[0]["content"]
        .as_str()
        .unwrap()
        .contains("Markdown"));
    assert_eq!(messages[1]["role"], "user");
    let transcript = messages[1]["content"].as_str().unwrap();
    assert!(transcript.contains("owner-name: hello world"));
    assert!(transcript.contains("test-user: second speaker"));
    assert!(!transcript.contains("draft in progress"));
}

#[tokio::test]
async fn minutes_upstream_errors_are_bad_gateway() {
    let (server, _state) = spawn_app_with_minutes(Some("http://127.0.0.1:9/v1")).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;
    let unreachable = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(unreachable.status(), ReqwestStatus::BAD_GATEWAY);
    assert!(response_text(unreachable)
        .await
        .contains("minutes upstream error"));

    let (upstream, _mock) = spawn_minutes_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let meeting = archived_meeting(&client, &server, true).await;
    let failed = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(failed.status(), ReqwestStatus::BAD_GATEWAY);
    assert!(response_text(failed)
        .await
        .contains("minutes upstream error"));
}

#[tokio::test]
async fn minutes_is_cached_until_forced() {
    let (upstream, mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;

    let first = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(first.status(), ReqwestStatus::OK);
    let first = first.json::<Value>().await.unwrap();
    assert_eq!(first["minutes"], MINUTES_MARKDOWN);
    assert_eq!(first["cached"], false);
    assert_eq!(mock.requests.lock().unwrap().len(), 1);

    let second = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.guest,
    )
    .send()
    .await
    .unwrap();
    let second = second.json::<Value>().await.unwrap();
    assert_eq!(second["minutes"], MINUTES_MARKDOWN);
    assert_eq!(second["cached"], true);
    assert_eq!(mock.requests.lock().unwrap().len(), 1);

    let forced = bearer(
        client.post(format!(
            "{}/room/{}/records/{}/minutes?force=true",
            server.origin, meeting.room_id, meeting.meeting_no
        )),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    let forced = forced.json::<Value>().await.unwrap();
    assert_eq!(forced["minutes"], MINUTES_MARKDOWN);
    assert_eq!(forced["cached"], false);
    assert_eq!(mock.requests.lock().unwrap().len(), 2);

    let after = bearer(
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(after.json::<Value>().await.unwrap()["cached"], true);
    assert_eq!(mock.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cleanup_is_cached_until_forced_and_checks_ownership() {
    let (upstream, mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;

    let outsider = bearer(
        post_cleanup(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.outsider,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(outsider.status(), ReqwestStatus::FORBIDDEN);

    let first = bearer(
        post_cleanup(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.guest,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(first.status(), ReqwestStatus::OK);
    let first = first.json::<Value>().await.unwrap();
    assert_eq!(first["polishedTranscript"], MINUTES_MARKDOWN);
    assert_eq!(first["cached"], false);
    {
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let messages = requests[0].1["messages"].as_array().unwrap();
        assert!(messages[0]["content"].as_str().unwrap().contains("ASR"));
        let transcript = messages[1]["content"].as_str().unwrap();
        assert!(transcript.contains("owner-name: hello world"));
        assert!(transcript.contains("test-user: second speaker"));
        assert!(!transcript.contains("draft in progress"));
    }

    let second = bearer(
        post_cleanup(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    let second = second.json::<Value>().await.unwrap();
    assert_eq!(second["polishedTranscript"], MINUTES_MARKDOWN);
    assert_eq!(second["cached"], true);
    assert_eq!(mock.requests.lock().unwrap().len(), 1);

    let forced = bearer(
        client.post(format!(
            "{}/room/{}/records/{}/cleanup?force=true",
            server.origin, meeting.room_id, meeting.meeting_no
        )),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(forced.json::<Value>().await.unwrap()["cached"], false);
    assert_eq!(mock.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cleanup_is_not_found_without_configuration_and_bad_request_without_transcript() {
    let client = reqwest::Client::new();
    let (disabled, _state) = spawn_app_with_minutes(None).await;
    let meeting = archived_meeting(&client, &disabled, true).await;
    let disabled_response = bearer(
        post_cleanup(&client, &disabled, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(disabled_response.status(), ReqwestStatus::NOT_FOUND);

    let (upstream, _mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let meeting = archived_meeting(&client, &server, false).await;
    let response = bearer(
        post_cleanup(&client, &server, &meeting.room_id, &meeting.meeting_no),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::BAD_REQUEST);
    assert!(response_text(response).await.contains("no transcript"));
}

#[tokio::test]
async fn generated_artifacts_are_exposed_by_records_endpoints() {
    let (upstream, _mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, _state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;

    for request in [
        post_minutes(&client, &server, &meeting.room_id, &meeting.meeting_no),
        post_cleanup(&client, &server, &meeting.room_id, &meeting.meeting_no),
    ] {
        let response = bearer(request, &meeting.owner).send().await.unwrap();
        assert_eq!(response.status(), ReqwestStatus::OK);
    }

    let room_records = bearer(
        client.get(format!(
            "{}/room/{}/records",
            server.origin, meeting.room_id
        )),
        &meeting.owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(room_records[0]["minutes"], MINUTES_MARKDOWN);
    assert_eq!(room_records[0]["polishedTranscript"], MINUTES_MARKDOWN);
    let user_records = bearer(
        client.get(format!("{}/user/records", server.origin)),
        &meeting.guest,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(user_records[0]["minutes"], MINUTES_MARKDOWN);
    assert_eq!(user_records[0]["polishedTranscript"], MINUTES_MARKDOWN);
}

#[tokio::test]
async fn cleanup_chunks_long_transcripts_sequentially() {
    let (upstream, mock) = spawn_minutes_upstream_with(StatusCode::OK, true).await;
    let (server, state) = spawn_app_with_minutes(Some(&format!("{}/v1", upstream.origin))).await;
    let client = reqwest::Client::new();
    let meeting = archived_meeting(&client, &server, true).await;

    let record = state
        .store
        .record_for_minutes(
            &meeting.room_id,
            &meeting.meeting_no,
            &meeting.owner.stream_id,
        )
        .await
        .unwrap();
    let transcript = transcript_of(&record.captions);
    let chunks = transcript_chunks(&transcript, 30);
    assert!(chunks.len() > 1);

    let response = generate_artifact(&state, &record, false, ArtifactKind::Cleanup, 30, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let expected = chunks
        .iter()
        .map(|chunk| format!("cleaned: {chunk}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    assert_eq!(body["polishedTranscript"], expected);
    assert_eq!(body["cached"], false);

    {
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), chunks.len());
        for (index, (_, request)) in requests.iter().enumerate() {
            let user = request["messages"][1]["content"].as_str().unwrap();
            assert_eq!(user, chunks[index]);
            assert!(chunks[index].len() <= 30);
        }
    }
    let record = state
        .store
        .record_for_minutes(
            &meeting.room_id,
            &meeting.meeting_no,
            &meeting.owner.stream_id,
        )
        .await
        .unwrap();
    assert_eq!(record.polished_transcript, expected);
}

#[test]
fn transcript_chunks_split_on_line_boundaries_without_losing_content() {
    assert_eq!(transcript_chunks("ab\ncd\nef", 5), vec!["ab\ncd", "ef"]);
    assert_eq!(transcript_chunks("ab\ncd\nef", 3), vec!["ab", "cd", "ef"]);
    let transcript = (0..50)
        .map(|index| format!("speaker-{index}: utterance number {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    for limit in [20, 41, 100, 100_000] {
        let chunks = transcript_chunks(&transcript, limit);
        assert_eq!(chunks.join("\n"), transcript, "limit {limit}");
        for chunk in &chunks {
            assert!(
                chunk.len() <= limit || !chunk.contains('\n'),
                "chunk of {} bytes exceeds limit {limit}",
                chunk.len()
            );
        }
    }
    assert_eq!(transcript_chunks(&transcript, 100_000).len(), 1);
}

#[test]
fn transcript_chunks_keep_oversized_lines_whole_and_handle_empty_input() {
    let long = format!("speaker: {}", "x".repeat(500));
    let transcript = format!("intro\n{long}\noutro");
    let chunks = transcript_chunks(&transcript, 100);
    assert_eq!(chunks, vec!["intro", long.as_str(), "outro"]);
    assert_eq!(transcript_chunks("", 10), vec![""]);
    assert_eq!(transcript_chunks("single", 3), vec!["single"]);
}

#[tokio::test]
async fn minutes_use_independent_ai_service_without_provider_keys_in_woom() {
    let (provider, mock) = spawn_minutes_upstream(StatusCode::OK).await;
    let ai_token = "independent-ai-token-0123456789abcdef";
    let engine = woom_ai::Engine::new(woom_ai::Config {
        minutes_url: Some(format!("{}/v1", provider.origin)),
        minutes_model: Some(TEST_MINUTES_MODEL.into()),
        minutes_api_key: Some(TEST_MINUTES_API_KEY.into()),
        ..woom_ai::Config::default()
    });
    let ai = serve(woom_ai::router(engine, ai_token.into()).unwrap()).await;
    let mut cfg = test_config("http://127.0.0.1:9");
    cfg.caption_token = Some(TEST_CAPTION_TOKEN.into());
    cfg.ai_url = Some(ai.origin.clone());
    cfg.ai_token = Some(ai_token.into());
    assert!(cfg.ai.minutes_api_key.is_none());
    let server = serve(router(AppState::new(
        Arc::new(Store::memory()),
        crate::events::new_bus(),
        cfg,
    )))
    .await;
    let client = reqwest::Client::new();
    let archived = archived_meeting(&client, &server, true).await;
    let response = bearer(
        post_minutes(&client, &server, &archived.room_id, &archived.meeting_no),
        &archived.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), ReqwestStatus::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["minutes"],
        MINUTES_MARKDOWN
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    assert_eq!(
        mock.requests.lock().unwrap()[0].0,
        format!("Bearer {TEST_MINUTES_API_KEY}")
    );
}

#[tokio::test]
async fn record_model_override_routes_to_configured_provider_and_replaces_cache() {
    let (primary, primary_requests) = spawn_minutes_upstream(StatusCode::OK).await;
    let (secondary, secondary_requests) = spawn_minutes_upstream(StatusCode::OK).await;
    let (server, state) = spawn_app_with_providers(
        Some(&format!("{}/v1", primary.origin)),
        Some(&format!("{}/v1", secondary.origin)),
    )
    .await;
    let http = reqwest::Client::new();
    let record = archived_meeting(&http, &server, true).await;
    let url = format!(
        "{}/room/{}/records/{}/minutes",
        server.origin, record.room_id, record.meeting_no
    );
    let invalid = bearer(http.post(format!("{url}?modelId=arbitrary")), &record.owner)
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), ReqwestStatus::BAD_REQUEST);
    let first = bearer(http.post(format!("{url}?modelId=secondary")), &record.owner)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), ReqwestStatus::OK);
    assert!(primary_requests.requests.lock().unwrap().is_empty());
    assert_eq!(
        secondary_requests.requests.lock().unwrap()[0].1["model"],
        "fallback-model"
    );
    let cached = bearer(http.post(&url), &record.owner)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(cached["cached"], true);
    let changed = bearer(http.post(format!("{url}?modelId=primary")), &record.owner)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(changed["cached"], false);
    assert_eq!(
        primary_requests.requests.lock().unwrap()[0].1["model"],
        TEST_MINUTES_MODEL
    );
    assert_eq!(secondary_requests.requests.lock().unwrap().len(), 1);
    let cleanup = bearer(
        http.post(format!(
            "{}/room/{}/records/{}/cleanup",
            server.origin, record.room_id, record.meeting_no
        )),
        &record.owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(cleanup.status(), ReqwestStatus::OK);
    // The AI gateway journal, not the WOOM summary database: the summary is
    // filled by the collector loop, which this test does not run.
    let usage = state.ai.usage_page(0).await.unwrap();
    let purposes = usage
        .records
        .iter()
        .map(|record| record.context.purpose.clone())
        .collect::<Vec<_>>();
    assert!(
        purposes
            .iter()
            .any(|purpose| purpose.starts_with("cleanup")),
        "cleanup attempts are attributed as cleanup: {purposes:?}"
    );
    assert!(
        purposes
            .iter()
            .all(|purpose| !purpose.starts_with("polishedTranscript")),
        "usage purpose must be the feature, never the response key: {purposes:?}"
    );
}
