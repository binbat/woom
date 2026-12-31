use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;

use axum::{
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{sse::Event, IntoResponse, Response, Sse},
    routing::{delete, get, post},
    Json, Router,
};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_stream::wrappers::BroadcastStream;

use super::{encode_agent_user_token, token_from_header, AppState, UserId};
use crate::{
    events::{MeetingLifecycle, RoomEvent},
    model::{Meeting, Presence, Room},
    proxy, recorder,
    store::{JoinResult, StoreError},
};

const AGENT_OWNER_ID: &str = "agent";
const USER_TOKEN_TTL_SECS: usize = 10 * 365 * 24 * 3600;
const HEARTBEAT_INTERVAL_SECS: u64 = 15;

pub fn routes(state: &AppState) -> Router<AppState> {
    let management = Router::new()
        .route("/api/rooms", post(create_room))
        .route("/api/rooms/{roomId}", get(show_room))
        .route("/api/rooms/{roomId}/meetings", post(start_meeting))
        .route("/api/rooms/{roomId}/events", get(room_events))
        .route("/api/meetings/events", get(meeting_events))
        .route("/api/meetings/{meetingId}/publishers", post(join_meeting))
        .route("/api/meetings/{meetingId}/end", post(end_meeting))
        .route_layer(middleware::from_fn_with_state(state.clone(), agent_auth));
    let publishers = Router::new()
        .route(
            "/api/meetings/{meetingId}/publishers/{streamId}/heartbeat",
            post(heartbeat),
        )
        .route(
            "/api/meetings/{meetingId}/publishers/{streamId}",
            delete(leave_publisher),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            super::jwt_auth,
        ));
    management.merge(publishers)
}

async fn agent_auth(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let Some(expected) = state.cfg.agent_token.as_deref() else {
        return agent_error(
            StatusCode::NOT_FOUND,
            "agent_api_disabled",
            "Agent API is not configured",
        );
    };
    if token_from_header(req.headers()) != Some(expected) {
        return agent_error(
            StatusCode::UNAUTHORIZED,
            "invalid_agent_token",
            "Invalid agent token",
        );
    }
    next.run(req).await
}

fn agent_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn agent_store_error(error: StoreError) -> Response {
    let (status, code) = match error {
        StoreError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        StoreError::NoMeeting => (StatusCode::NOT_FOUND, "meeting_not_active"),
        StoreError::NotParticipant | StoreError::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
        StoreError::Conflict("meeting already active") => {
            (StatusCode::CONFLICT, "meeting_already_active")
        }
        StoreError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
        StoreError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
        StoreError::RoomIdExhausted => (StatusCode::SERVICE_UNAVAILABLE, "room_id_exhausted"),
        StoreError::InvalidData(_)
        | StoreError::Io(_)
        | StoreError::Json(_)
        | StoreError::Database(_)
        | StoreError::Task(_) => {
            tracing::error!("Agent API store command failed: {error}");
            return agent_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_error",
                "Storage error",
            );
        }
    };
    agent_error(status, code, &error.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MeetingView {
    meeting_id: String,
    started_at: i64,
    duration_secs: Option<i64>,
}

impl From<&Meeting> for MeetingView {
    fn from(meeting: &Meeting) -> Self {
        Self {
            meeting_id: meeting.meeting_no.clone(),
            started_at: meeting.started_at,
            duration_secs: meeting.duration_secs,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RoomView {
    room_id: String,
    topic: String,
    locked: bool,
    created_at: i64,
    meeting: Option<MeetingView>,
}

impl RoomView {
    fn new(room: Room, meeting: Option<Meeting>) -> Self {
        Self {
            room_id: room.room_id,
            topic: room.topic,
            locked: room.locked,
            created_at: room.created_at,
            meeting: meeting.as_ref().map(MeetingView::from),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct CreateRoomRequest {
    topic: String,
    password: String,
    ai: woom_ai::Selection,
}

async fn create_room(
    State(state): State<AppState>,
    body: Option<Json<CreateRoomRequest>>,
) -> Response {
    let body = body.map(|body| body.0).unwrap_or_default();
    if body.ai != woom_ai::Selection::default() {
        let catalog = match state.ai.catalog().await {
            Ok(catalog) => catalog,
            Err(_) => {
                return agent_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "ai_models_unavailable",
                    "AI models unavailable",
                )
            }
        };
        if let Err(message) = body.ai.validate(&catalog) {
            return agent_error(StatusCode::BAD_REQUEST, "invalid_ai_selection", &message);
        }
    }
    let _guard = state.write_gate.lock().await;
    match state
        .store
        .create_room_with_settings(AGENT_OWNER_ID, body.ai, body.topic, body.password)
        .await
    {
        Ok(room) => (StatusCode::CREATED, Json(json!(RoomView::new(room, None)))).into_response(),
        Err(error) => agent_store_error(error),
    }
}

async fn show_room(State(state): State<AppState>, Path(room_id): Path<String>) -> Response {
    match state.store.room_state(&room_id).await {
        Some(room) => Json(json!(RoomView::new(room.room, room.meeting))).into_response(),
        None => agent_error(StatusCode::NOT_FOUND, "room_not_found", "Room not found"),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct PublisherRequest {
    name: Option<String>,
    password: Option<String>,
    audio: Option<bool>,
    video: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PublisherView {
    user_id: String,
    stream_id: String,
    name: String,
    token: String,
    whip_url: String,
    heartbeat_url: String,
    heartbeat_interval_secs: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MeetingPublisherView {
    room_id: String,
    #[serde(flatten)]
    meeting: MeetingView,
    publisher: PublisherView,
}

fn publisher_view(
    state: &AppState,
    room_id: &str,
    meeting: &Meeting,
    joined: &JoinResult,
) -> Result<MeetingPublisherView, Response> {
    let token = encode_agent_user_token(&state.cfg.secret, &joined.user_id, USER_TOKEN_TTL_SECS)
        .map_err(|error| {
            tracing::error!("Agent publisher JWT encoding failed: {error}");
            agent_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "token_error",
                "Token error",
            )
        })?;
    let Some(public_url) = state.cfg.agent_public_url.as_deref() else {
        return Err(agent_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "public_url_required",
            "api.public_url is required",
        ));
    };
    let heartbeat_url = format!(
        "{public_url}/api/meetings/{}/publishers/{}/heartbeat",
        joined.meeting_no, joined.stream_id
    );
    Ok(MeetingPublisherView {
        room_id: room_id.to_string(),
        meeting: MeetingView::from(meeting),
        publisher: PublisherView {
            user_id: joined.user_id.clone(),
            stream_id: joined.stream_id.clone(),
            name: joined.name.clone(),
            token,
            whip_url: format!("{public_url}/whip/{}", joined.stream_id),
            heartbeat_url,
            heartbeat_interval_secs: HEARTBEAT_INTERVAL_SECS,
        },
    })
}

async fn set_initial_presence(
    state: &AppState,
    room_id: &str,
    joined: &JoinResult,
    request: &PublisherRequest,
) -> Result<(), Response> {
    let presence = Presence {
        user_id: joined.user_id.clone(),
        name: joined.name.clone(),
        avatar: String::new(),
        state: "new".into(),
        audio_started_at: 0,
        video_started_at: 0,
        screen_started_at: 0,
    };
    match state
        .store
        .set_presence(
            room_id,
            &joined.user_id,
            Some(&joined.stream_id),
            request.audio.unwrap_or(true),
            request.video.unwrap_or(false),
            presence,
        )
        .await
    {
        Ok(command) => {
            super::publish(state, &command).await;
            Ok(())
        }
        Err(error) => Err(agent_store_error(error)),
    }
}

async fn meeting_after_join(state: &AppState, room_id: &str) -> Result<Meeting, Response> {
    state
        .store
        .room_state(room_id)
        .await
        .and_then(|room| room.meeting)
        .ok_or_else(|| {
            agent_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "meeting_state_error",
                "Meeting state is unavailable after joining",
            )
        })
}

async fn start_meeting(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    body: Option<Json<PublisherRequest>>,
) -> Response {
    let request = body.map(|body| body.0).unwrap_or_default();
    let _guard = state.write_gate.lock().await;
    let Some(room) = state.store.room_state(&room_id).await else {
        return agent_error(StatusCode::NOT_FOUND, "room_not_found", "Room not found");
    };
    let command = match state
        .store
        .start_meeting(&room_id, &room.room.owner, request.name.clone())
        .await
    {
        Ok(command) => command,
        Err(error) => return agent_store_error(error),
    };
    super::publish(&state, &command).await;
    let joined = command.value;
    if let Err(response) = set_initial_presence(&state, &room_id, &joined, &request).await {
        return response;
    }
    let meeting = match meeting_after_join(&state, &room_id).await {
        Ok(meeting) => meeting,
        Err(response) => return response,
    };
    match publisher_view(&state, &room_id, &meeting, &joined) {
        Ok(view) => (StatusCode::CREATED, Json(json!(view))).into_response(),
        Err(response) => response,
    }
}

async fn join_meeting(
    State(state): State<AppState>,
    Path(meeting_id): Path<String>,
    body: Option<Json<PublisherRequest>>,
) -> Response {
    let request = body.map(|body| body.0).unwrap_or_default();
    let Some(room_id) = state.store.meeting_room_id(&meeting_id).await else {
        return agent_error(
            StatusCode::NOT_FOUND,
            "meeting_not_found",
            "Meeting not found",
        );
    };
    let user_id = uuid::Uuid::new_v4().to_string();
    let _guard = state.write_gate.lock().await;
    let command = match state
        .store
        .join_instance(
            &room_id,
            &meeting_id,
            &user_id,
            request.name.clone(),
            request.password.as_deref(),
        )
        .await
    {
        Ok(command) => command,
        Err(error) => return agent_store_error(error),
    };
    super::publish(&state, &command).await;
    let joined = command.value;
    if let Err(response) = set_initial_presence(&state, &room_id, &joined, &request).await {
        return response;
    }
    let meeting = match meeting_after_join(&state, &room_id).await {
        Ok(meeting) => meeting,
        Err(response) => return response,
    };
    match publisher_view(&state, &room_id, &meeting, &joined) {
        Ok(view) => (StatusCode::CREATED, Json(json!(view))).into_response(),
        Err(response) => response,
    }
}

async fn end_meeting(State(state): State<AppState>, Path(meeting_id): Path<String>) -> Response {
    let Some(room_id) = state.store.meeting_room_id(&meeting_id).await else {
        return agent_error(
            StatusCode::NOT_FOUND,
            "meeting_not_found",
            "Meeting not found",
        );
    };
    let guard = state.write_gate.lock().await;
    match state.store.end_instance(&meeting_id).await {
        Ok(command) => {
            let ended_now = command.event.is_some();
            super::publish(&state, &command).await;
            if ended_now {
                let sessions = proxy::take_media_sessions(&state, &room_id, None, None).await;
                state.cluster.release_room(&room_id).await;
                drop(guard);
                recorder::stop_for_sessions(&state, &sessions).await;
                super::transcribe_minutes_sessions(&state, &sessions).await;
                proxy::revoke_media_sessions(&state, sessions).await;
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => agent_store_error(error),
    }
}

async fn heartbeat(
    State(state): State<AppState>,
    Path((meeting_id, stream_id)): Path<(String, String)>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    let Some(room_id) = state.store.meeting_room_id(&meeting_id).await else {
        return agent_error(
            StatusCode::NOT_FOUND,
            "meeting_not_found",
            "Meeting not found",
        );
    };
    match state
        .store
        .heartbeat(&room_id, &meeting_id, &user.0, &stream_id)
        .await
    {
        Ok(command) => {
            super::publish(&state, &command).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => agent_store_error(error),
    }
}

async fn leave_publisher(
    State(state): State<AppState>,
    Path((meeting_id, stream_id)): Path<(String, String)>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    let Some(room_id) = state.store.meeting_room_id(&meeting_id).await else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let guard = state.write_gate.lock().await;
    match state.store.leave(&room_id, &user.0, Some(&stream_id)).await {
        Ok(command) => {
            let sessions =
                proxy::take_media_sessions(&state, &room_id, Some(&user.0), Some(&stream_id)).await;
            super::release_inactive_room_node(&state, &room_id).await;
            super::publish(&state, &command).await;
            drop(guard);
            recorder::stop_for_sessions(&state, &sessions).await;
            super::transcribe_minutes_sessions(&state, &sessions).await;
            proxy::revoke_media_sessions(&state, sessions).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => agent_store_error(error),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LifecycleData<'a> {
    room_id: &'a str,
    meeting_id: &'a str,
    started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_secs: Option<i64>,
}

fn lifecycle_frame(room_id: &str, sequence: i64, meeting: &MeetingLifecycle) -> Event {
    let data = LifecycleData {
        room_id,
        meeting_id: &meeting.meeting_id,
        started_at: meeting.started_at,
        duration_secs: meeting.duration_secs,
    };
    Event::default()
        .id(sequence.to_string())
        .event(meeting.kind.as_str())
        .data(serde_json::to_string(&data).unwrap_or_else(|_| "{}".into()))
}

struct AgentEventStream {
    receiver: BroadcastStream<RoomEvent>,
    state: AppState,
    room_id: Option<String>,
    cursor: i64,
    replay: bool,
    pending: VecDeque<RoomEvent>,
}

async fn events(state: AppState, room_id: Option<String>, headers: HeaderMap) -> Response {
    let receiver = match &room_id {
        Some(room_id) => state.bus.subscribe(room_id),
        None => state.bus.subscribe_all(),
    };
    let latest = match state.store.outbox_latest_sequence().await {
        Ok(sequence) if state.store.is_shared() => sequence,
        Ok(_) => state.bus.current_sequence(),
        Err(error) => return agent_store_error(error),
    };
    let last_event_id = match headers.get("last-event-id") {
        Some(value) => match value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<i64>().ok())
        {
            Some(sequence) if sequence >= 0 => Some(sequence),
            _ => {
                return agent_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_event_cursor",
                    "Last-Event-ID must be a non-negative integer",
                )
            }
        },
        None => None,
    };
    if last_event_id.is_some_and(|cursor| cursor > latest) {
        return agent_error(
            StatusCode::CONFLICT,
            "event_cursor_ahead",
            "Last-Event-ID is ahead of the event stream",
        );
    }
    let (cursor, replay) = match last_event_id {
        Some(cursor) => (cursor, true),
        None => (latest, false),
    };
    let stream = stream::unfold(
        AgentEventStream {
            receiver: BroadcastStream::new(receiver),
            state,
            room_id,
            cursor,
            replay,
            pending: VecDeque::new(),
        },
        |mut stream| async move {
            loop {
                while let Some(event) = stream.pending.pop_front() {
                    let sequence = event.sequence.unwrap_or(event.revision as i64);
                    if sequence <= stream.cursor {
                        continue;
                    }
                    stream.cursor = sequence;
                    if stream
                        .room_id
                        .as_ref()
                        .is_some_and(|room_id| room_id != &event.room_id)
                    {
                        continue;
                    }
                    let Some(meeting) = &event.meeting else {
                        continue;
                    };
                    let frame = lifecycle_frame(&event.room_id, sequence, meeting);
                    return Some((Ok::<_, Infallible>(frame), stream));
                }
                if stream.replay {
                    match stream.state.store.outbox_after(stream.cursor, 500).await {
                        Ok(events) if events.is_empty() => stream.replay = false,
                        Ok(events) => stream
                            .pending
                            .extend(events.into_iter().map(|(_, event)| event)),
                        Err(error) => {
                            tracing::warn!("Agent SSE replay failed: {error}");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    }
                    continue;
                }
                match stream.receiver.next().await {
                    Some(Ok(event)) => stream.pending.push_back(event),
                    Some(Err(_)) => stream.replay = true,
                    None => return None,
                }
            }
        },
    );
    Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

async fn room_events(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if state.store.room_state(&room_id).await.is_none() {
        return agent_error(StatusCode::NOT_FOUND, "room_not_found", "Room not found");
    }
    events(state, Some(room_id), headers).await
}

async fn meeting_events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    events(state, None, headers).await
}
