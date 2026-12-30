use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{sse::Event, IntoResponse, Response, Sse},
    routing::{any, delete, get, patch, post},
    Json, Router,
};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use tokio_stream::{wrappers::BroadcastStream, Stream, StreamExt};
use tower_http::trace::TraceLayer;

mod agent;

use crate::{
    cable::{self, CableEvents},
    config::Config,
    events::{EventBus, RoomEvent},
    log::{ClientLogBatch, ClientLogFilter, ClientLogStore},
    model::{Participant, Presence, Record, RecordingKind, RecordingMode, Room},
    proxy, recorder, spa,
    store::{
        Command, JoinResult, RoomPatch, RoomState, Store, StoreError, PARTICIPANT_TTL_SECS,
        PRESENCE_TTL_SECS,
    },
};

const TICKET_TTL_SECS: i64 = 60;
const MAX_CLIENT_LOG_BODY: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventTicketClaims {
    room_id: String,
    user_id: String,
    event_ticket: bool,
    exp: usize,
    iat: usize,
    nbf: usize,
}

/// Signed playback tickets authorize media GETs (DASH manifest/segments) that
/// cannot carry an Authorization header and survive restarts or replicas sharing auth.secret.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaybackClaims {
    meeting_no: String,
    playback: bool,
    exp: usize,
    iat: usize,
    nbf: usize,
}

fn sign_ticket<T: Serialize>(
    secret: &str,
    claims: &T,
) -> Result<String, jsonwebtoken::errors::Error> {
    let key = EncodingKey::from_secret(secret.as_bytes())?;
    encode(&Header::new(Algorithm::HS512), claims, &key)
}

fn decode_ticket<T: serde::de::DeserializeOwned>(
    secret: &str,
    ticket: &str,
) -> Result<T, jsonwebtoken::errors::Error> {
    let key = DecodingKey::from_secret(secret.as_bytes())?;
    let mut validation = Validation::new(Algorithm::HS512);
    validation.leeway = 0;
    Ok(decode::<T>(ticket, &key, &validation)?.claims)
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub bus: EventBus,
    pub cfg: Config,
    pub http: reqwest::Client,
    /// Failed upstream DELETEs remain here until the retry worker confirms removal.
    pub(crate) pending_media_revocations: Arc<Mutex<HashMap<String, proxy::MediaSession>>>,
    pub ai: woom_ai::Client,
    pub usage: woom_usage::Journal,
    pub instance_id: String,
    pub(crate) cable: Option<CableEvents>,
    pub(crate) oidc: Option<Arc<crate::auth::OidcClient>>,
    pub(crate) cluster: crate::cluster::MediaCluster,
    pub(crate) logs: ClientLogStore,
    pub(crate) media_sessions: Arc<Mutex<HashMap<String, proxy::MediaSession>>>,
    pub(crate) write_gate: Arc<Mutex<()>>,
    pub(crate) draining: tokio::sync::watch::Sender<bool>,
    transcription_tasks: Arc<Mutex<std::collections::HashSet<String>>>,
}

impl AppState {
    pub fn new(store: Arc<Store>, bus: EventBus, cfg: Config) -> Self {
        Self::new_with_instance(store, bus, cfg, None)
    }

    pub fn new_with_instance(
        store: Arc<Store>,
        bus: EventBus,
        cfg: Config,
        instance_id: Option<String>,
    ) -> Self {
        let http = reqwest::Client::new();
        let cluster = if store.is_shared() {
            crate::cluster::MediaCluster::new_shared(
                http.clone(),
                &cfg.live777_url,
                &cfg.live777_token,
                store.clone(),
            )
        } else {
            crate::cluster::MediaCluster::new(http.clone(), &cfg.live777_url, &cfg.live777_token)
        };
        let oidc = cfg
            .oidc
            .clone()
            .map(|oidc_cfg| Arc::new(crate::auth::OidcClient::new(oidc_cfg)));
        let cable = cfg.events_cable.then(|| {
            CableEvents::spawn(
                http.clone(),
                &cfg.live777_url,
                &cfg.live777_token,
                cluster.clone(),
            )
        });
        let ai = woom_ai::Client::new(
            cfg.ai.clone(),
            cfg.ai_url.as_deref(),
            cfg.ai_token.as_deref(),
        );
        let usage = woom_usage::Journal::open(&cfg.usage_database).unwrap_or_else(|error| {
            panic!(
                "could not open usage database {}: {error:#}",
                cfg.usage_database
            )
        });
        Self {
            usage,
            instance_id: instance_id
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            ai,
            store,
            bus,
            cfg,
            http,
            pending_media_revocations: Arc::new(Mutex::new(HashMap::new())),
            cable,
            oidc,
            cluster,
            logs: ClientLogStore::new(),
            media_sessions: Arc::new(Mutex::new(HashMap::new())),
            write_gate: Arc::new(Mutex::new(())),
            draining: tokio::sync::watch::channel(false).0,
            transcription_tasks: Arc::new(Mutex::new(std::collections::HashSet::new())),
        }
    }

    pub fn begin_drain(&self) {
        self.draining.send_replace(true);
    }

    pub fn is_draining(&self) -> bool {
        *self.draining.borrow()
    }

    pub(crate) fn job_queue(&self) -> &str {
        self.cfg.ai_url.as_deref().unwrap_or("bundled")
    }

    pub fn drain_watch(&self) -> tokio::sync::watch::Receiver<bool> {
        self.draining.subscribe()
    }
}

pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/ai/models", get(ai_models))
        .route("/room/", post(create_room))
        .route("/room/{roomId}", get(show_room).patch(update_room))
        .route("/room/{roomId}/join", post(join_meeting))
        .route("/room/{roomId}/screen", post(register_screen))
        .route("/room/{roomId}/leave", post(leave_meeting))
        .route("/room/{roomId}/end", post(end_meeting))
        .route("/room/{roomId}/mute", post(mute_all))
        .route(
            "/room/{roomId}/participant/{userId}",
            delete(remove_participant),
        )
        .route("/room/{roomId}/presence", patch(set_presence))
        .route(
            "/room/{roomId}/caption-translation",
            patch(set_caption_translation),
        )
        .route("/room/{roomId}/asr-keywords", patch(set_asr_keywords))
        .route("/room/{roomId}/ai", patch(set_meeting_ai))
        .route("/room/{roomId}/message", post(create_message))
        .route(
            "/room/{roomId}/recording",
            post(start_recording).delete(stop_recording),
        )
        .route(
            "/room/{roomId}/recording/audio",
            post(start_audio_recording).delete(stop_audio_recording),
        )
        .route(
            "/room/{roomId}/recording/minutes",
            post(start_minutes_recording).delete(stop_minutes_recording),
        )
        .route(
            "/room/{roomId}/meetings/{meetingNo}/usage",
            get(crate::usage::meeting_usage),
        )
        .route("/room/{roomId}/records", get(room_records))
        .route(
            "/room/{roomId}/records/{meetingNo}/playback/ticket",
            post(create_playback_ticket),
        )
        .route(
            "/room/{roomId}/records/{meetingNo}/minutes",
            post(meeting_minutes),
        )
        .route(
            "/room/{roomId}/records/{meetingNo}/cleanup",
            post(cleanup_transcript),
        )
        .route(
            "/room/{roomId}/records/{meetingNo}/transcription",
            post(start_audio_transcription),
        )
        .route("/room/{roomId}/events/ticket", post(create_event_ticket))
        .route("/user/records", get(user_records))
        .merge(media_routes())
        .route_layer(middleware::from_fn_with_state(state.clone(), jwt_auth));

    Router::new()
        .merge(protected)
        .merge(admin_routes(&state))
        .merge(crate::auth::routes())
        .merge(agent::routes(&state))
        .route("/user/", post(create_user))
        .route("/api/version", get(app_version))
        .route("/health/live", get(|| async { StatusCode::OK }))
        .route("/health/ready", get(health_ready))
        .route(
            "/log",
            post(client_log)
                .get(read_client_logs)
                .layer(DefaultBodyLimit::max(MAX_CLIENT_LOG_BODY)),
        )
        .route("/room/{roomId}/caption", post(create_caption))
        .route("/caption/streams", get(caption_streams))
        .route(
            "/caption/ai/correct",
            post(correct_caption_audio).layer(DefaultBodyLimit::max(8 * 1024 * 1024 + 4100)),
        )
        .route(
            "/caption/asr",
            get(crate::caption_ai::stream_asr)
                .route_layer(middleware::from_fn_with_state(state.clone(), caption_auth)),
        )
        .route("/room/{roomId}/events", get(room_events))
        .route(
            "/room/{roomId}/records/{meetingNo}/playback/{*path}",
            get(record_playback),
        )
        .fallback(spa::handler)
        .layer(middleware::from_fn_with_state(state.clone(), refresh_store))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &axum::http::Request<Body>| {
                tracing::info_span!(
                    "http.request",
                    method = %request.method(),
                    path = %request.uri().path()
                )
            }),
        )
        .with_state(state)
}

async fn health_ready(State(state): State<AppState>) -> StatusCode {
    match state.store.refresh().await {
        Ok(()) => StatusCode::OK,
        Err(error) => {
            tracing::warn!("API readiness check failed: {error}");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

async fn refresh_store(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let shared_read = [
        "/room/",
        "/user/",
        "/whip/",
        "/whep/",
        "/session/",
        "/caption",
        "/api/admin",
        "/api/rooms",
        "/api/meetings",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix));
    if shared_read {
        if let Err(error) = state.store.refresh().await {
            tracing::error!("could not refresh shared room state: {error}");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    next.run(request).await
}

fn media_routes() -> Router<AppState> {
    Router::new()
        .route("/whip/{uuid}", any(proxy::forward))
        .route("/whip/{uuid}/{*rest}", any(proxy::forward))
        .route("/whep/{uuid}", any(proxy::forward))
        .route("/whep/{uuid}/{*rest}", any(proxy::forward))
        .route("/session/{*rest}", any(proxy::forward))
}

/// Admin console API. The whole surface only exists when admin.user and
/// admin.password are configured; otherwise `/api/admin/*` paths fall through
/// to the SPA handler, which answers 404 for the `api` prefix.
/// `/api/admin/login` stays public; everything else requires an admin token.
fn admin_routes(state: &AppState) -> Router<AppState> {
    if state.cfg.admin_user.is_none() {
        return Router::new();
    }
    let records = Router::new()
        .route(
            "/api/admin/records/{meetingNo}/usage",
            get(crate::usage::admin_usage),
        )
        .route("/api/admin/ai/models", get(ai_models))
        .route("/api/admin/records", get(admin_records))
        .route(
            "/api/admin/records/{meetingNo}",
            get(admin_record_detail).delete(admin_delete_record),
        )
        .route(
            "/api/admin/records/{meetingNo}/minutes",
            post(admin_meeting_minutes),
        )
        .route(
            "/api/admin/records/{meetingNo}/cleanup",
            post(admin_cleanup_transcript),
        )
        .route(
            "/api/admin/records/{meetingNo}/playback/ticket",
            post(create_admin_playback_ticket),
        )
        .route(
            "/api/admin/records/{meetingNo}/recordings/{*recordDir}",
            delete(admin_delete_recording),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), admin_auth));
    // Media GETs authenticate by ticket query parameter because DASH players
    // cannot set Authorization headers.
    Router::new()
        .route("/api/admin/login", post(admin_login))
        .route(
            "/api/admin/records/{meetingNo}/playback/{*path}",
            get(admin_record_playback),
        )
        .merge(records)
}

pub async fn sweep(state: &AppState) {
    sweep_at(
        state,
        crate::store::now_secs(),
        PRESENCE_TTL_SECS,
        PARTICIPANT_TTL_SECS,
    )
    .await;
}

async fn room_has_activity(state: &AppState, room_id: &str) -> bool {
    let has_sessions = if state.store.is_shared() {
        state.store.room_has_media_sessions(room_id).await
    } else {
        state
            .media_sessions
            .lock()
            .await
            .values()
            .any(|session| session.room_id == room_id)
    };
    if has_sessions {
        return true;
    }
    state.store.room_state(room_id).await.is_some_and(|room| {
        room.meeting.is_some() && room.participants.iter().any(|p| p.leave_at.is_none())
    })
}

async fn release_inactive_room_node(state: &AppState, room_id: &str) {
    if !room_has_activity(state, room_id).await {
        state.cluster.release_room(room_id).await;
    }
}

async fn sweep_at(state: &AppState, now: i64, presence_ttl: u64, participant_ttl: u64) {
    {
        let _guard = state.write_gate.lock().await;
        match state.store.sweep(now, presence_ttl, participant_ttl).await {
            Ok(events) => {
                for event in events {
                    publish_event(state, event);
                }
            }
            Err(error) => tracing::error!("participant/presence sweep failed: {error}"),
        }
    }
    let invalid = proxy::take_invalid_media_sessions(state).await;
    recorder::stop_for_sessions(state, &invalid).await;
    transcribe_minutes_sessions(state, &invalid).await;
    proxy::revoke_media_sessions(state, invalid).await;
    recorder::reconcile(state).await;
    {
        let _guard = state.write_gate.lock().await;
        for room_id in state.cluster.assigned_rooms().await {
            release_inactive_room_node(state, &room_id).await;
        }
    }
}

#[derive(Clone)]
pub struct UserId(pub String);

#[derive(Serialize, Deserialize)]
struct Claims {
    id: String,
    #[serde(default)]
    oidc: bool,
    #[serde(default)]
    agent: bool,
    exp: usize,
    iat: usize,
    nbf: usize,
}

pub(crate) fn encode_user_token(
    secret: &str,
    id: &str,
    oidc: bool,
    ttl_secs: usize,
) -> Result<String, jsonwebtoken::errors::Error> {
    encode_user_token_with_agent(secret, id, oidc, ttl_secs, false)
}

pub(crate) fn encode_agent_user_token(
    secret: &str,
    id: &str,
    ttl_secs: usize,
) -> Result<String, jsonwebtoken::errors::Error> {
    encode_user_token_with_agent(secret, id, false, ttl_secs, true)
}

fn encode_user_token_with_agent(
    secret: &str,
    id: &str,
    oidc: bool,
    ttl_secs: usize,
    agent: bool,
) -> Result<String, jsonwebtoken::errors::Error> {
    let now = jsonwebtoken::get_current_timestamp() as usize;
    let claims = Claims {
        id: id.to_string(),
        oidc,
        agent,
        exp: now.saturating_add(ttl_secs),
        iat: now,
        nbf: now,
    };
    let key = EncodingKey::from_secret(secret.as_bytes())?;
    encode(&Header::new(Algorithm::HS512), &claims, &key)
}

fn valid_user_claims(cfg: &Config, claims: &Claims) -> bool {
    if claims.id.is_empty() {
        return false;
    }
    if claims.agent {
        return !claims.oidc;
    }
    claims.oidc == cfg.oidc.is_some()
        && (!claims.oidc
            || claims.exp.saturating_sub(claims.iat) <= crate::auth::OIDC_ACCESS_TTL_SECS)
}

fn token_from_header(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

fn decode_token(secret: &str, token: &str) -> Result<Claims, jsonwebtoken::errors::Error> {
    let key = DecodingKey::from_secret(secret.as_bytes())?;
    Ok(decode::<Claims>(token, &key, &Validation::new(Algorithm::HS512))?.claims)
}

async fn jwt_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let Some(token) = token_from_header(req.headers()) else {
        return error(StatusCode::UNAUTHORIZED, "invalid token");
    };
    match decode_token(&state.cfg.secret, token) {
        Ok(claims) if valid_user_claims(&state.cfg, &claims) => {
            req.extensions_mut().insert(UserId(claims.id));
            next.run(req).await
        }
        _ => error(StatusCode::UNAUTHORIZED, "invalid token"),
    }
}

/// Admin tokens are a separate claims shape from user tokens: a user JWT has
/// no `sub`/`adm` fields and an admin JWT has no `id`, so neither can pass
/// the other's middleware.
#[derive(Serialize, Deserialize)]
struct AdminClaims {
    sub: String,
    adm: bool,
    exp: usize,
    iat: usize,
    nbf: usize,
}

fn decode_admin_token(
    secret: &str,
    token: &str,
) -> Result<AdminClaims, jsonwebtoken::errors::Error> {
    let key = DecodingKey::from_secret(secret.as_bytes())?;
    Ok(decode::<AdminClaims>(token, &key, &Validation::new(Algorithm::HS512))?.claims)
}

async fn admin_auth(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let Some(token) = token_from_header(req.headers()) else {
        return error(StatusCode::UNAUTHORIZED, "invalid admin token");
    };
    match decode_admin_token(&state.cfg.secret, token) {
        Ok(claims) if claims.adm => next.run(req).await,
        _ => error(StatusCode::UNAUTHORIZED, "invalid admin token"),
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, message.to_string()).into_response()
}

fn store_error(error: StoreError) -> Response {
    let status = match error {
        StoreError::NotFound | StoreError::NoMeeting => StatusCode::NOT_FOUND,
        StoreError::NotParticipant | StoreError::Forbidden => StatusCode::FORBIDDEN,
        StoreError::Conflict(_) => StatusCode::CONFLICT,
        StoreError::Invalid(_) => StatusCode::BAD_REQUEST,
        StoreError::RoomIdExhausted => StatusCode::SERVICE_UNAVAILABLE,
        StoreError::InvalidData(_)
        | StoreError::Io(_)
        | StoreError::Json(_)
        | StoreError::Database(_)
        | StoreError::Task(_) => {
            tracing::error!("store command failed: {error}");
            return self::error(StatusCode::INTERNAL_SERVER_ERROR, "storage error");
        }
    };
    self::error(status, &error.to_string())
}

/// Fan out a committed room event: SSE subscribers via the in-process bus
/// and, when `events.cable` is enabled, the room's Live777 events stream.
/// Both sites run under the write gate, so cable injection order matches
/// commit order.
fn publish_event(state: &AppState, event: RoomEvent) {
    if state.store.is_shared() {
        return;
    }
    if let Some(cable) = &state.cable {
        cable.enqueue(&event);
    }
    state.bus.publish(event);
}

async fn publish<T>(state: &AppState, command: &Command<T>) {
    if let Some(event) = command.event.clone() {
        publish_event(state, event);
    }
}

// ---------- meta ----------

async fn app_version() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "version": crate::version::VERSION,
            "commit": crate::version::COMMIT_HASH,
            "buildTime": crate::version::BUILD_TIME_3339,
        })),
    )
        .into_response()
}

// ---------- user ----------

async fn create_user(State(state): State<AppState>) -> Response {
    if state.cfg.oidc.is_some() {
        return error(StatusCode::FORBIDDEN, "OIDC login required");
    }
    let stream_id = uuid::Uuid::new_v4().to_string();
    match encode_user_token(&state.cfg.secret, &stream_id, false, 10 * 365 * 24 * 3600) {
        Ok(token) => Json(json!({ "streamId": stream_id, "token": token })).into_response(),
        Err(error) => {
            tracing::error!("JWT encoding failed: {error}");
            self::error(StatusCode::INTERNAL_SERVER_ERROR, "token error")
        }
    }
}

async fn user_records(
    State(state): State<AppState>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Json<Vec<Record>> {
    Json(state.store.records_for_user(&user.0).await)
}

// ---------- room output ----------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RoomView {
    room_id: String,
    owner: String,
    topic: String,
    locked: bool,
    presenter: String,
    mute_all_at: i64,
    created_at: i64,
}

impl From<Room> for RoomView {
    fn from(room: Room) -> Self {
        Self {
            room_id: room.room_id,
            owner: room.owner,
            topic: room.topic,
            locked: room.locked,
            presenter: room.presenter,
            mute_all_at: room.mute_all_at,
            created_at: room.created_at,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RoomDetail {
    #[serde(flatten)]
    room: RoomView,
    meeting: Option<crate::model::Meeting>,
    participants: Vec<Participant>,
    #[serde(skip_serializing_if = "Option::is_none")]
    events_stream: Option<String>,
}

impl RoomDetail {
    fn new(state: RoomState, events_stream: Option<String>) -> Self {
        Self {
            room: state.room.into(),
            meeting: state.meeting,
            participants: state.participants,
            events_stream,
        }
    }
}

async fn room_detail(
    state: &AppState,
    room_id: &str,
    user_id: String,
) -> Result<RoomDetail, Box<Response>> {
    let mut room = state
        .store
        .room_state(room_id)
        .await
        .ok_or_else(|| Box::new(error(StatusCode::NOT_FOUND, "room not found")))?;
    let active = state.store.is_active(room_id, &user_id).await;
    if !active {
        room.meeting = None;
        room.participants.clear();
    }
    // The cable events stream is advertised only to active participants;
    // lobby viewers get the redacted view without it.
    let events_stream =
        (active && state.cfg.events_cable).then(|| cable::events_stream_id(room_id));
    Ok(RoomDetail::new(room, events_stream))
}

// ---------- room ----------

async fn ai_models(State(state): State<AppState>) -> Response {
    match state.ai.catalog().await {
        Ok(catalog) => ([(header::CACHE_CONTROL, "no-store")], Json(catalog)).into_response(),
        Err(_) => error(StatusCode::SERVICE_UNAVAILABLE, "AI models unavailable"),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct CreateRoom {
    ai: woom_ai::Selection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MeetingAiRequest {
    meeting_no: String,
    version: u64,
    ai: woom_ai::Selection,
}
async fn set_meeting_ai(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<MeetingAiRequest>,
) -> Response {
    if let Err(e) = state.store.require_active(&room_id, &user.0).await {
        return store_error(e);
    }
    match state.store.room_state(&room_id).await {
        Some(room) if room.room.owner == user.0 => {}
        _ => {
            return error(
                StatusCode::FORBIDDEN,
                "only the owner can change AI settings",
            )
        }
    }
    let catalog = match state.ai.catalog().await {
        Ok(c) => c,
        Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "AI models unavailable"),
    };
    if let Err(message) = body.ai.validate(&catalog) {
        return error(StatusCode::BAD_REQUEST, &message);
    }
    let _guard = state.write_gate.lock().await;
    match state
        .store
        .set_ai(&room_id, &user.0, &body.meeting_no, body.version, body.ai)
        .await
    {
        Ok(command) => {
            publish(&state, &command).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => store_error(e),
    }
}

async fn create_room(
    State(state): State<AppState>,
    axum::Extension(user): axum::Extension<UserId>,
    body: Option<Json<CreateRoom>>,
) -> Response {
    let ai = body.map(|b| b.0.ai).unwrap_or_default();
    if ai != woom_ai::Selection::default() {
        let catalog = match state.ai.catalog().await {
            Ok(c) => c,
            Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "AI models unavailable"),
        };
        if let Err(message) = ai.validate(&catalog) {
            return error(StatusCode::BAD_REQUEST, &message);
        }
    }
    let _guard = state.write_gate.lock().await;
    match state.store.create_room_with_ai(&user.0, ai).await {
        Ok(room) => Json(RoomDetail::new(
            RoomState {
                room,
                meeting: None,
                participants: Vec::new(),
                streams: HashMap::new(),
            },
            None,
        ))
        .into_response(),
        Err(error) => store_error(error),
    }
}

async fn show_room(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    match room_detail(&state, &room_id, user.0).await {
        Ok(room) => Json(room).into_response(),
        Err(response) => *response,
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct UpdateRoom {
    topic: Option<String>,
    password: Option<String>,
    locked: Option<bool>,
    presenter: Option<String>,
}

async fn update_room(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<UpdateRoom>,
) -> Response {
    let _guard = state.write_gate.lock().await;
    let command = state
        .store
        .update_room(
            &room_id,
            &user.0,
            RoomPatch {
                topic: body.topic,
                password: body.password,
                locked: body.locked,
                presenter: body.presenter,
            },
        )
        .await;
    match command {
        Ok(command) => {
            publish(&state, &command).await;
            match room_detail(&state, &room_id, user.0).await {
                Ok(room) => Json(room).into_response(),
                Err(response) => *response,
            }
        }
        Err(error) => store_error(error),
    }
}

// ---------- meeting ----------

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct JoinRequest {
    name: Option<String>,
    password: Option<String>,
}

fn join_response(result: JoinResult) -> Response {
    Json(json!({
        "meetingNo": result.meeting_no,
        "userId": result.user_id,
        "streamId": result.stream_id,
        "role": result.role,
        "name": result.name,
    }))
    .into_response()
}

async fn join_meeting(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<JoinRequest>,
) -> Response {
    let _guard = state.write_gate.lock().await;
    match state
        .store
        .join(&room_id, &user.0, body.name, body.password.as_deref())
        .await
    {
        Ok(command) => {
            publish(&state, &command).await;
            join_response(command.value)
        }
        Err(error) => store_error(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterScreenRequest {
    stream_id: String,
}

async fn register_screen(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<RegisterScreenRequest>,
) -> Response {
    let _guard = state.write_gate.lock().await;
    match state
        .store
        .register_screen(&room_id, &user.0, &body.stream_id)
        .await
    {
        Ok(command) => {
            publish(&state, &command).await;
            Json(json!({
                "meetingNo": command.value.meeting_no,
                "streamId": command.value.stream_id,
            }))
            .into_response()
        }
        Err(error) => store_error(error),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct LeaveRequest {
    stream_id: Option<String>,
}

async fn leave_meeting(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    body: Option<Json<LeaveRequest>>,
) -> Response {
    let stream_id = body
        .and_then(|b| b.0.stream_id)
        .filter(|sid| !sid.is_empty());
    let guard = state.write_gate.lock().await;
    match state
        .store
        .leave(&room_id, &user.0, stream_id.as_deref())
        .await
    {
        Ok(command) => {
            let sessions =
                proxy::take_media_sessions(&state, &room_id, Some(&user.0), stream_id.as_deref())
                    .await;
            release_inactive_room_node(&state, &room_id).await;
            publish(&state, &command).await;
            drop(guard);
            recorder::stop_for_sessions(&state, &sessions).await;
            transcribe_minutes_sessions(&state, &sessions).await;
            proxy::revoke_media_sessions(&state, sessions).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => store_error(error),
    }
}

async fn end_meeting(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    let guard = state.write_gate.lock().await;
    match state.store.end(&room_id, &user.0).await {
        Ok(command) => {
            let sessions = proxy::take_media_sessions(&state, &room_id, None, None).await;
            state.cluster.release_room(&room_id).await;
            publish(&state, &command).await;
            drop(guard);
            recorder::stop_for_sessions(&state, &sessions).await;
            transcribe_minutes_sessions(&state, &sessions).await;
            proxy::revoke_media_sessions(&state, sessions).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => store_error(error),
    }
}

async fn mute_all(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    let _guard = state.write_gate.lock().await;
    match state.store.mute(&room_id, &user.0).await {
        Ok(command) => {
            publish(&state, &command).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => store_error(error),
    }
}

async fn remove_participant(
    State(state): State<AppState>,
    Path((room_id, target)): Path<(String, String)>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    let guard = state.write_gate.lock().await;
    match state.store.kick(&room_id, &user.0, &target).await {
        Ok(command) => {
            let sessions = proxy::take_media_sessions(&state, &room_id, Some(&target), None).await;
            release_inactive_room_node(&state, &room_id).await;
            publish(&state, &command).await;
            drop(guard);
            recorder::stop_for_sessions(&state, &sessions).await;
            transcribe_minutes_sessions(&state, &sessions).await;
            proxy::revoke_media_sessions(&state, sessions).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => store_error(error),
    }
}

async fn room_records(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    match state.store.records_for_room(&room_id, &user.0).await {
        Ok(records) => Json(records).into_response(),
        Err(error) => store_error(error),
    }
}

// ---------- minutes & transcript cleanup ----------

const MINUTES_TRANSCRIPT_LIMIT: usize = 100_000;
const CLEANUP_CHUNK_LIMIT: usize = 100_000;
const MINUTES_SYSTEM_PROMPT: &str = "You are a concise meeting assistant. Turn the meeting \
     transcript into structured meeting minutes in Markdown: a short summary, key discussion \
     points, and action items. Answer in the dominant language of the transcript.";
const CLEANUP_SYSTEM_PROMPT: &str = "You are cleaning up an automatically transcribed \
     meeting (ASR). Fix recognition errors, restore punctuation, keep every utterance's \
     content and the `name: text` speaker labels, segment by topic with `###` headings, do \
     not summarize or omit content, and respond in the language(s) of the transcript.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    Minutes,
    Cleanup,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minutes => "minutes",
            Self::Cleanup => "cleanup",
        }
    }

    pub fn transcript_limit(self) -> usize {
        match self {
            Self::Minutes => MINUTES_TRANSCRIPT_LIMIT,
            Self::Cleanup => CLEANUP_CHUNK_LIMIT,
        }
    }

    fn system_prompt(self) -> &'static str {
        match self {
            Self::Minutes => MINUTES_SYSTEM_PROMPT,
            Self::Cleanup => CLEANUP_SYSTEM_PROMPT,
        }
    }

    fn response_key(self) -> &'static str {
        match self {
            Self::Minutes => "minutes",
            Self::Cleanup => "polishedTranscript",
        }
    }

    fn cached_of(self, record: &Record) -> &str {
        match self {
            Self::Minutes => &record.minutes,
            Self::Cleanup => &record.polished_transcript,
        }
    }

    fn store_artifact(self) -> crate::store::RecordArtifact {
        match self {
            Self::Minutes => crate::store::RecordArtifact::Minutes,
            Self::Cleanup => crate::store::RecordArtifact::PolishedTranscript,
        }
    }
}

fn transcript_of(captions: &[crate::model::Caption]) -> String {
    let mut transcript = String::new();
    for (index, caption) in captions.iter().enumerate() {
        if index > 0 {
            transcript.push('\n');
        }
        transcript.push_str(&caption.name);
        transcript.push_str(": ");
        transcript.push_str(&caption.text);
    }
    transcript
}

fn transcript_for_record(record: &Record) -> String {
    if record.audio_transcript.trim().is_empty() {
        transcript_of(&record.captions)
    } else {
        record.audio_transcript.clone()
    }
}

fn cap_transcript(mut transcript: String, limit: usize) -> String {
    if transcript.len() > limit {
        let mut start = transcript.len() - limit;
        while !transcript.is_char_boundary(start) {
            start += 1;
        }
        transcript.drain(..start);
    }
    transcript
}

/// Split a transcript into chunks of at most `limit` bytes, cutting only on
/// line boundaries so no line is ever split. A single line longer than
/// `limit` forms its own oversized chunk. `chunks.join("\n") == transcript`.
fn transcript_chunks(transcript: &str, limit: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut chunk_start = 0;
    let mut len = 0;
    let mut offset = 0;
    for line in transcript.split('\n') {
        let added = if len == 0 {
            line.len()
        } else {
            len + 1 + line.len()
        };
        if len > 0 && added > limit {
            chunks.push(&transcript[chunk_start..offset - 1]);
            chunk_start = offset;
            len = line.len();
        } else {
            len = added;
        }
        offset += line.len() + 1;
    }
    let tail = &transcript[chunk_start..];
    if !tail.is_empty() || chunks.is_empty() {
        chunks.push(tail);
    }
    chunks
}

async fn call_minutes_upstream(
    state: &AppState,
    system: &str,
    user: &str,
) -> Result<String, Box<Response>> {
    state.ai.complete(system, user).await.map_err(|message| {
        tracing::warn!(error = %message, "minutes upstream request failed");
        Box::new(error(StatusCode::BAD_GATEWAY, "minutes upstream error"))
    })
}
async fn minutes_config(state: &AppState) -> bool {
    if state.cfg.ai_url.is_some() {
        return state.ai.text_enabled().await;
    }
    state.cfg.ai.text_enabled()
}

/// Resolve a task model after the caller has authorized the archived record.
/// `model_id` is a catalog slot id (`primary`, `secondary`, `ollama`, `qwen`,
/// `deepseek`, `off`, …), never a free-form model name, so the meeting owner
/// can only choose among models the operator configured.
pub async fn record_ai(
    state: &AppState,
    record: &Record,
    stage: &str,
    model_id: Option<&str>,
) -> Result<woom_ai::Client, Box<Response>> {
    let mut ai = record.ai.for_feature(stage);
    if let Some(id) = model_id {
        match stage {
            "minutes" => ai.minutes = id.into(),
            "cleanup" => ai.cleanup = id.into(),
            "transcription" => ai.transcription = id.into(),
            _ => {}
        }
    }
    if ai != woom_ai::Selection::default() {
        let catalog = state.ai.catalog().await.map_err(|_| {
            Box::new(error(
                StatusCode::SERVICE_UNAVAILABLE,
                "AI models unavailable",
            ))
        })?;
        ai.validate(&catalog)
            .map_err(|e| Box::new(error(StatusCode::BAD_REQUEST, &e)))?;
    }
    state
        .ai
        .selected(ai, record.ai_version)
        .map_err(|e| Box::new(error(StatusCode::BAD_REQUEST, &e)))
}

async fn generate_artifact(
    state: &AppState,
    record: &Record,
    force: bool,
    kind: ArtifactKind,
    size: usize,
    model_id: Option<&str>,
) -> Response {
    if !minutes_config(state).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let transcript = transcript_for_record(record);
    if transcript.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "no transcript");
    }
    let cached = kind.cached_of(record);
    // A cached artifact stays eligible unless the caller forces regeneration or
    // names a specific model. An explicit `modelId` is a regeneration request:
    // it replaces the stored artifact with output from the chosen model.
    if model_id.is_none() && !force && !cached.is_empty() {
        return Json(json!({ kind.response_key(): cached, "cached": true })).into_response();
    }
    if state.store.is_shared() {
        let resource = format!("{}:{}:{}", record.room_id, record.meeting_no, kind.as_str());
        let enqueued = state
            .store
            .enqueue_job_on_queue(
                state.job_queue(),
                "artifact",
                &resource,
                json!({
                    "roomId": record.room_id,
                    "meetingNo": record.meeting_no,
                    "kind": kind.as_str(),
                    "modelId": model_id,
                    "force": force,
                }),
                force,
            )
            .await;
        match enqueued {
            Err(error) => return store_error(error),
            // A pending/running job already exists and was not reset (force was
            // not requested). Surface the conflict instead of a misleading 202.
            Ok(false) => {
                return error(
                    StatusCode::CONFLICT,
                    "artifact generation already in progress",
                );
            }
            Ok(true) => {}
        }
        return (StatusCode::ACCEPTED, Json(json!({"status": "processing"}))).into_response();
    }
    match generate_artifact_content(state, record, kind, size, model_id).await {
        Ok(content) => {
            Json(json!({ kind.response_key(): content, "cached": false })).into_response()
        }
        Err(response) => *response,
    }
}

pub async fn generate_artifact_content(
    state: &AppState,
    record: &Record,
    kind: ArtifactKind,
    size: usize,
    model_id: Option<&str>,
) -> Result<String, Box<Response>> {
    let feature = kind.as_str();
    let transcript = transcript_for_record(record);
    let selected = record_ai(state, record, feature, model_id).await?;
    let mut attributed = state.clone();
    attributed.ai = selected.scoped(
        crate::usage::context(&record.meeting_no, "", feature),
        feature,
    );
    let state = &attributed;
    let generated = match kind {
        ArtifactKind::Minutes => {
            call_minutes_upstream(
                state,
                kind.system_prompt(),
                &cap_transcript(transcript, size),
            )
            .await
        }
        ArtifactKind::Cleanup => {
            let mut parts = Vec::new();
            for chunk in transcript_chunks(&transcript, size) {
                match call_minutes_upstream(state, kind.system_prompt(), chunk).await {
                    Ok(part) => parts.push(part),
                    Err(response) => return Err(response),
                }
            }
            Ok(parts.join("\n\n"))
        }
    };
    let content = generated?;
    state
        .store
        .save_record_artifact(
            &record.room_id,
            &record.meeting_no,
            kind.store_artifact(),
            content.clone(),
            record.transcript_revision,
        )
        .await
        .map_err(|error| Box::new(store_error(error)))?;
    Ok(content)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactQuery {
    force: Option<bool>,
    model_id: Option<String>,
}

async fn meeting_minutes(
    State(state): State<AppState>,
    Path((room_id, meeting_no)): Path<(String, String)>,
    Query(query): Query<ArtifactQuery>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    if !minutes_config(&state).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let record = match state
        .store
        .record_for_minutes(&room_id, &meeting_no, &user.0)
        .await
    {
        Ok(record) => record,
        Err(error) => return store_error(error),
    };
    generate_artifact(
        &state,
        &record,
        query.force.unwrap_or(false),
        ArtifactKind::Minutes,
        MINUTES_TRANSCRIPT_LIMIT,
        query.model_id.as_deref(),
    )
    .await
}

async fn cleanup_transcript(
    State(state): State<AppState>,
    Path((room_id, meeting_no)): Path<(String, String)>,
    Query(query): Query<ArtifactQuery>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    if !minutes_config(&state).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let record = match state
        .store
        .record_for_minutes(&room_id, &meeting_no, &user.0)
        .await
    {
        Ok(record) => record,
        Err(error) => return store_error(error),
    };
    generate_artifact(
        &state,
        &record,
        query.force.unwrap_or(false),
        ArtifactKind::Cleanup,
        CLEANUP_CHUNK_LIMIT,
        query.model_id.as_deref(),
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptionQuery {
    force: Option<bool>,
    model_id: Option<String>,
}

fn audio_transcription_enabled(state: &AppState) -> bool {
    state.cfg.ai_url.is_some() || state.cfg.ai.transcription_enabled()
}

pub async fn cleanup_transcription_audio(state: &AppState, meeting_no: &str) {
    let Ok(record) = state.store.record_by_meeting_no(meeting_no).await else {
        return;
    };
    if record.audio_transcription_status != "completed" {
        return;
    }
    for entry in record
        .recordings
        .iter()
        .filter(|entry| entry.transcription_only)
    {
        let Some(record_id) = entry.record_dir.rsplit('/').next() else {
            continue;
        };
        if !recorder::drop_index_entry(state, &entry.stream_id, record_id).await {
            continue;
        }
        if let Err(error) = state
            .store
            .delete_transcription_recording(meeting_no, &entry.record_dir, crate::store::now_secs())
            .await
        {
            tracing::error!("could not remove temporary minutes audio metadata: {error}");
        }
    }
}

async fn queue_audio_transcription(
    state: &AppState,
    room_id: &str,
    meeting_no: &str,
    record: Record,
    model_id: Option<&str>,
) -> Result<(), Box<Response>> {
    let selected = record_ai(state, &record, "transcription", model_id).await?;
    let task_key = format!("{}:{}", room_id, meeting_no);
    let mut tasks = state.transcription_tasks.lock().await;
    if tasks.contains(&task_key) {
        return Ok(());
    }
    if tasks.len() >= 2 {
        return Err(Box::new(error(
            StatusCode::TOO_MANY_REQUESTS,
            "transcription queue is busy",
        )));
    }
    if let Err(error) = state
        .store
        .update_audio_transcription(room_id, meeting_no, "processing", None, None, None)
        .await
    {
        return Err(Box::new(store_error(error)));
    }
    if state.store.is_shared() {
        drop(tasks);
        state
            .store
            .enqueue_job_on_queue(
                state.job_queue(),
                "audio_transcription",
                &task_key,
                json!({
                    "roomId": room_id,
                    "meetingNo": meeting_no,
                    "modelId": model_id,
                }),
                false,
            )
            .await
            .map_err(|error| Box::new(store_error(error)))?;
        return Ok(());
    }
    tasks.insert(task_key.clone());
    drop(tasks);

    let mut worker_state = state.clone();
    worker_state.ai = selected;
    let room_id = room_id.to_string();
    let meeting_no = meeting_no.to_string();
    tokio::spawn(async move {
        let result = crate::transcription::transcribe_recordings(&worker_state, &record).await;
        match result {
            Ok((transcript, segments)) => {
                match worker_state
                    .store
                    .update_audio_transcription(
                        &room_id,
                        &meeting_no,
                        "completed",
                        Some(transcript),
                        None,
                        Some(segments),
                    )
                    .await
                {
                    Ok(()) => cleanup_transcription_audio(&worker_state, &meeting_no).await,
                    Err(error) => {
                        tracing::error!("could not save post-meeting transcript: {error}")
                    }
                }
            }
            Err(message) => {
                tracing::warn!("post-meeting audio transcription failed: {message}");
                let _ = worker_state
                    .store
                    .update_audio_transcription(
                        &room_id,
                        &meeting_no,
                        "failed",
                        None,
                        Some(message),
                        None,
                    )
                    .await;
            }
        }
        worker_state
            .transcription_tasks
            .lock()
            .await
            .remove(&task_key);
    });
    Ok(())
}

pub async fn transcribe_minutes_recordings(state: &AppState, room_id: &str, meeting_no: &str) {
    if !audio_transcription_enabled(state) {
        return;
    }
    let Ok(record) = state.store.record_by_meeting_no(meeting_no).await else {
        return;
    };
    if !record.recordings.iter().any(|entry| entry.minutes) {
        return;
    }
    if record.audio_transcription_status == "completed" {
        cleanup_transcription_audio(state, meeting_no).await;
        return;
    }
    if record.audio_transcription_status == "processing" {
        return;
    }
    if let Err(response) = queue_audio_transcription(state, room_id, meeting_no, record, None).await
    {
        tracing::warn!(
            "could not queue temporary minutes audio transcription: {}",
            response.status()
        );
    }
}

async fn transcribe_minutes_sessions(state: &AppState, sessions: &[proxy::MediaSession]) {
    if state.store.is_shared() {
        return;
    }
    let meetings = sessions
        .iter()
        .map(|session| (session.room_id.clone(), session.meeting_no.clone()))
        .collect::<std::collections::HashSet<_>>();
    for (room_id, meeting_no) in meetings {
        transcribe_minutes_recordings(state, &room_id, &meeting_no).await;
    }
}

async fn start_audio_transcription(
    State(state): State<AppState>,
    Path((room_id, meeting_no)): Path<(String, String)>,
    Query(query): Query<TranscriptionQuery>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    if !audio_transcription_enabled(&state) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let record = match state
        .store
        .record_for_minutes(&room_id, &meeting_no, &user.0)
        .await
    {
        Ok(record) => record,
        Err(error) => return store_error(error),
    };
    if query.model_id.is_none()
        && !query.force.unwrap_or(false)
        && record.audio_transcription_status == "completed"
    {
        cleanup_transcription_audio(&state, &meeting_no).await;
        return Json(json!({
            "status": "completed",
            "audioTranscript": record.audio_transcript,
            "cached": true,
        }))
        .into_response();
    }
    if record.transcription_audio_deleted_at.is_some() {
        return error(
            StatusCode::BAD_REQUEST,
            "temporary minutes audio has been deleted; the saved transcript is still available",
        );
    }
    if record.recordings.is_empty() {
        return error(StatusCode::BAD_REQUEST, "no recordings");
    }
    match queue_audio_transcription(
        &state,
        &room_id,
        &meeting_no,
        record,
        query.model_id.as_deref(),
    )
    .await
    {
        Ok(()) => (
            StatusCode::ACCEPTED,
            Json(json!({ "status": "processing" })),
        )
            .into_response(),
        Err(response) => *response,
    }
}

// ---------- presence ----------

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PresenceRequest {
    stream_id: Option<String>,
    name: String,
    avatar: String,
    state: String,
    audio: bool,
    video: bool,
    // `screen` used to be client-reported; the store now derives it from the
    // registered stream kind, so the field is accepted but ignored.
    screen: bool,
}

async fn set_presence(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<PresenceRequest>,
) -> Response {
    let presence = Presence {
        user_id: user.0.clone(),
        name: body.name,
        avatar: body.avatar,
        state: body.state,
        audio: body.audio,
        video: body.video,
        screen: false,
        screen_started_at: None,
    };
    let _guard = state.write_gate.lock().await;
    match state
        .store
        .set_presence(&room_id, &user.0, body.stream_id.as_deref(), presence)
        .await
    {
        Ok(command) => {
            publish(&state, &command).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => store_error(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaptionTranslationRequest {
    enabled: bool,
    language: String,
}

async fn set_caption_translation(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<CaptionTranslationRequest>,
) -> Response {
    match state
        .store
        .set_caption_translation(&room_id, &user.0, body.enabled, &body.language)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => store_error(error),
    }
}

// ---------- chat ----------

const MAX_MESSAGE_LEN: usize = 500;

#[derive(Deserialize)]
struct MessageRequest {
    content: Option<String>,
}

async fn create_message(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<MessageRequest>,
) -> Response {
    let content = body
        .content
        .unwrap_or_default()
        .trim()
        .chars()
        .take(MAX_MESSAGE_LEN)
        .collect::<String>();
    if content.is_empty() {
        return error(StatusCode::BAD_REQUEST, "empty message");
    }
    let _guard = state.write_gate.lock().await;
    match state.store.add_message(&room_id, &user.0, content).await {
        Ok(command) => {
            publish(&state, &command).await;
            (StatusCode::CREATED, Json(command.value)).into_response()
        }
        Err(error) => store_error(error),
    }
}

// ---------- recording & playback ----------

async fn set_room_recording(
    state: AppState,
    room_id: String,
    user_id: String,
    mode: RecordingMode,
    on: bool,
) -> Response {
    let already = state
        .store
        .room_state(&room_id)
        .await
        .and_then(|room| room.meeting)
        .is_some_and(|meeting| match mode {
            RecordingMode::Audio => meeting.audio_recording_at.is_some(),
            RecordingMode::Video => meeting.recording_at.is_some(),
            RecordingMode::Minutes => meeting.minutes_recording_at.is_some(),
        });
    if on && !already && !recorder::available(&state).await {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "recording unavailable on this server",
        );
    }
    if on
        && !already
        && mode == RecordingMode::Minutes
        && state.cfg.ai_url.is_none()
        && !state.cfg.ai.transcription_enabled()
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "audio transcription unavailable on this server",
        );
    }
    let guard = state.write_gate.lock().await;
    let command = match mode {
        RecordingMode::Audio => {
            state
                .store
                .set_audio_recording(&room_id, &user_id, on)
                .await
        }
        RecordingMode::Video => state.store.set_recording(&room_id, &user_id, on).await,
        RecordingMode::Minutes => {
            state
                .store
                .set_minutes_recording(&room_id, &user_id, on)
                .await
        }
    };
    let command = match command {
        Ok(command) => command,
        Err(error) => return store_error(error),
    };
    publish(&state, &command).await;
    drop(guard);
    if let Some(meeting) = state
        .store
        .room_state(&room_id)
        .await
        .and_then(|room| room.meeting)
    {
        recorder::sync_meeting(&state, &room_id, &meeting.meeting_no).await;
    }
    if on {
        let (kind, transcription_only) = match mode {
            RecordingMode::Audio => (RecordingKind::Audio, false),
            RecordingMode::Video => (RecordingKind::Video, false),
            RecordingMode::Minutes => (RecordingKind::Audio, true),
        };
        Json(json!({
            "recording": true,
            "kind": kind,
            "transcriptionOnly": transcription_only,
        }))
        .into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    }
}

async fn start_recording(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    set_room_recording(state, room_id, user.0, RecordingMode::Video, true).await
}

async fn stop_recording(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    set_room_recording(state, room_id, user.0, RecordingMode::Video, false).await
}

async fn start_audio_recording(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    set_room_recording(state, room_id, user.0, RecordingMode::Audio, true).await
}

async fn stop_audio_recording(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    set_room_recording(state, room_id, user.0, RecordingMode::Audio, false).await
}

async fn start_minutes_recording(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    set_room_recording(state, room_id, user.0, RecordingMode::Minutes, true).await
}

async fn stop_minutes_recording(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    set_room_recording(state, room_id, user.0, RecordingMode::Minutes, false).await
}

const PLAYBACK_TICKET_TTL_SECS: i64 = 3600;

async fn issue_playback_ticket(state: &AppState, meeting_no: &str) -> Response {
    let now = crate::store::now_secs();
    let expires_at = now + PLAYBACK_TICKET_TTL_SECS;
    let claims = PlaybackClaims {
        meeting_no: meeting_no.to_string(),
        playback: true,
        exp: expires_at as usize,
        iat: now as usize,
        nbf: now as usize,
    };
    match sign_ticket(&state.cfg.secret, &claims) {
        Ok(ticket) => Json(json!({ "ticket": ticket, "expiresAt": expires_at })).into_response(),
        Err(error) => {
            tracing::error!("playback ticket JWT encoding failed: {error}");
            self::error(StatusCode::INTERNAL_SERVER_ERROR, "token error")
        }
    }
}

/// Playback tickets follow the same visibility rule as minutes: the room
/// owner or any participant of that meeting.
async fn create_playback_ticket(
    State(state): State<AppState>,
    Path((room_id, meeting_no)): Path<(String, String)>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    match state
        .store
        .record_for_minutes(&room_id, &meeting_no, &user.0)
        .await
    {
        Ok(_) => issue_playback_ticket(&state, &meeting_no).await,
        Err(error) => store_error(error),
    }
}

async fn valid_playback_ticket(state: &AppState, meeting_no: &str, ticket: Option<&str>) -> bool {
    let Some(ticket_value) = ticket else {
        return false;
    };
    decode_ticket::<PlaybackClaims>(&state.cfg.secret, ticket_value)
        .is_ok_and(|claims| claims.playback && claims.meeting_no == meeting_no)
}

/// Proxy one recording object (DASH manifest or fMP4 segment) from Live777
/// storage. The path must stay inside one of the meeting's record dirs.
async fn playback_object(
    state: &AppState,
    meeting_no: &str,
    path: &str,
    ticket: Option<&str>,
    client_headers: &HeaderMap,
) -> Response {
    if !valid_playback_ticket(state, meeting_no, ticket).await {
        return error(StatusCode::UNAUTHORIZED, "invalid playback ticket");
    }
    if path.split('/').any(|segment| segment == "..") {
        return error(StatusCode::BAD_REQUEST, "invalid path");
    }
    let record = match state.store.record_by_meeting_no(meeting_no).await {
        Ok(record) => record,
        Err(_) => return error(StatusCode::NOT_FOUND, "record not found"),
    };
    let allowed = record
        .recordings
        .iter()
        .any(|entry| path.starts_with(&format!("{}/", entry.record_dir)));
    if !allowed {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut request = state.http.get(format!(
        "{}/api/record/object/{path}",
        state.cfg.live777_url.trim_end_matches('/')
    ));
    if !state.cfg.live777_token.is_empty() {
        request = request.bearer_auth(&state.cfg.live777_token);
    }
    // Range passthrough lets players seek without buffering whole segments.
    if let Some(range) = client_headers.get(header::RANGE) {
        request = request.header(header::RANGE, range);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!("Live777 record object {path} failed: {error}");
            return self::error(StatusCode::BAD_GATEWAY, "upstream request failed");
        }
    };
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(value) = response.headers().get(&name) {
            builder = builder.header(&name, value);
        }
    }
    builder
        .body(Body::from_stream(response.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

async fn record_playback(
    State(state): State<AppState>,
    Path((room_id, meeting_no, path)): Path<(String, String, String)>,
    Query(query): Query<AuthQuery>,
    headers: HeaderMap,
) -> Response {
    // The room id in the path is cosmetic (the ticket binds the meeting), but
    // mismatches are rejected to keep URLs truthful.
    match state.store.record_by_meeting_no(&meeting_no).await {
        Ok(record) if record.room_id == room_id => {}
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    playback_object(
        &state,
        &meeting_no,
        &path,
        query.ticket.as_deref(),
        &headers,
    )
    .await
}

// ---------- browser log intake ----------

async fn client_log(
    State(state): State<AppState>,
    Json(batch): Json<ClientLogBatch>,
) -> StatusCode {
    for record in state.logs.append_batch(batch) {
        match serde_json::to_string(&record) {
            Ok(line) => tracing::info!(target: "client_log", "{}", line),
            Err(error) => tracing::warn!("client log JSON encoding failed: {error}"),
        }
    }
    StatusCode::NO_CONTENT
}

async fn read_client_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(filter): Query<ClientLogFilter>,
) -> Response {
    let Some(expected_token) = state.cfg.log_read_token.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if token_from_header(&headers) != Some(expected_token) {
        return error(StatusCode::UNAUTHORIZED, "invalid log read token");
    }

    let mut body = String::new();
    for record in state.logs.query(&filter) {
        match serde_json::to_string(&record) {
            Ok(line) => {
                body.push_str(&line);
                body.push('\n');
            }
            Err(error) => {
                tracing::warn!("client log JSON encoding failed: {error}");
                return self::error(StatusCode::INTERNAL_SERVER_ERROR, "log encoding error");
            }
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"woom-client-logs.ndjson\"",
        )
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ---------- captions ----------

const MAX_CAPTION_LEN: usize = 500;
const MAX_CAPTION_ID_LEN: usize = 64;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct CaptionRequest {
    meeting_no: Option<String>,
    started_at_ms: Option<i64>,
    id: Option<String>,
    user_id: Option<String>,
    text: Option<String>,
    translations: Option<HashMap<String, String>>,
    is_final: bool,
    /// Keep the live final visible while the worker finishes second-pass ASR.
    defer_translation: bool,
}

pub(crate) fn caption_token_error(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let Some(expected_token) = state.cfg.caption_token.as_deref() else {
        return Some(StatusCode::NOT_FOUND.into_response());
    };
    if token_from_header(headers) != Some(expected_token) {
        return Some(error(StatusCode::UNAUTHORIZED, "invalid caption token"));
    }
    None
}

async fn caption_auth(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if let Some(response) = caption_token_error(&state, &headers) {
        return response;
    }
    next.run(request).await
}

async fn create_caption(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CaptionRequest>,
) -> Response {
    if let Some(response) = caption_token_error(&state, &headers) {
        return response;
    }
    let user_id = body.user_id.unwrap_or_default().trim().to_string();
    if user_id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing user id");
    }
    let text = body
        .text
        .unwrap_or_default()
        .trim()
        .chars()
        .take(MAX_CAPTION_LEN)
        .collect::<String>();
    if text.is_empty() {
        return error(StatusCode::BAD_REQUEST, "empty caption");
    }
    let segment_id = body
        .id
        .map(|id| id.chars().take(MAX_CAPTION_ID_LEN).collect::<String>())
        .filter(|id| !id.is_empty());
    if body.started_at_ms.is_some_and(|time| {
        time < 0
            || time
                > crate::store::now_secs()
                    .saturating_add(60)
                    .saturating_mul(1000)
    }) {
        return error(StatusCode::BAD_REQUEST, "invalid caption speech time");
    }
    let translations = body.translations.unwrap_or_default();
    let translation_languages =
        if body.is_final && !body.defer_translation && translations.is_empty() {
            state
                .store
                .caption_rooms()
                .await
                .into_iter()
                .find(|room| room.room_id == room_id)
                .map(|room| room.translation_languages)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
    let _guard = state.write_gate.lock().await;
    // Ending/rejoining a room must not attach a slow revision from the old
    // meeting to the new one. Meeting transitions use this same write gate.
    if let Some(expected) = body.meeting_no.as_deref() {
        let current = state.store.keyword_context(&room_id).await;
        if current.is_none_or(|(meeting, _)| meeting.meeting_no != expected) {
            return error(StatusCode::CONFLICT, "caption belongs to an ended meeting");
        }
    }
    match state
        .store
        .caption_translated_at(
            &room_id,
            &user_id,
            segment_id,
            text,
            translations
                .into_iter()
                .take(8)
                .filter_map(|(language, value)| {
                    let language = language.chars().take(16).collect::<String>();
                    let value = value.chars().take(MAX_CAPTION_LEN).collect::<String>();
                    (!language.is_empty() && !value.trim().is_empty()).then_some((language, value))
                })
                .collect(),
            body.is_final,
            body.started_at_ms,
        )
        .await
    {
        Ok(command) => {
            publish(&state, &command).await;
            let response_caption = command.value.clone();
            let translation_meeting = state
                .store
                .keyword_context(&room_id)
                .await
                .map(|(m, _)| m.meeting_no);
            drop(_guard);
            if !translation_languages.is_empty() {
                spawn_live_translations(
                    state,
                    room_id,
                    user_id,
                    response_caption.id.clone(),
                    response_caption.text.clone(),
                    translation_languages,
                    translation_meeting.unwrap_or_default(),
                );
            }
            (StatusCode::CREATED, Json(response_caption)).into_response()
        }
        Err(error) => store_error(error),
    }
}

fn spawn_live_translations(
    state: AppState,
    room_id: String,
    user_id: String,
    segment_id: String,
    expected_text: String,
    languages: Vec<String>,
    meeting_no: String,
) {
    tokio::spawn(async move {
        let Some((meeting, _)) = state.store.keyword_context(&room_id).await else {
            return;
        };
        if meeting.meeting_no != meeting_no {
            return;
        }
        let Ok(ai) = state
            .ai
            .selected(meeting.ai.for_feature("translation"), meeting.ai_version)
        else {
            return;
        };
        let context = crate::usage::context(&meeting_no, &user_id, "translation");
        let mut jobs = tokio::task::JoinSet::new();
        for language in languages.into_iter().take(8) {
            let mut state = state.clone();
            let text = expected_text.clone();
            let mut context = context.clone();
            context.purpose = format!("translation:{language}");
            state.ai = ai.scoped(context, "translation");
            jobs.spawn(async move {
                let result = crate::caption_ai::translate(&state, &text, &language).await;
                (language, result)
            });
        }
        while let Some(result) = jobs.join_next().await {
            let (language, value) = match result {
                Ok((language, Ok(value))) => (language, value),
                Ok((_, Err(error))) => {
                    tracing::warn!("live caption translation failed: {error}");
                    continue;
                }
                Err(error) => {
                    tracing::warn!("live caption translation task failed: {error}");
                    continue;
                }
            };
            let _guard = state.write_gate.lock().await;
            match state
                .store
                .update_caption_translations(
                    &room_id,
                    &user_id,
                    &segment_id,
                    &expected_text,
                    HashMap::from([(language, value)]),
                )
                .await
            {
                Ok(command) => publish(&state, &command).await,
                Err(error) => tracing::warn!("saving live caption translations failed: {error}"),
            }
        }
    });
}

async fn correct_caption_audio(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = caption_token_error(&state, &headers) {
        return response;
    }
    // The first four bytes encode the UTF-8 context length, followed by the
    // context and a complete Ogg/Opus file. Both hosted and local correction
    // adapters accept the same packet-preserving audio format.
    if body.len() < 6 {
        return error(
            StatusCode::BAD_REQUEST,
            "caption correction audio is incomplete",
        );
    }
    let context_len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
    let audio_start = 4usize.saturating_add(context_len);
    if context_len > 4096 || audio_start >= body.len() {
        return error(
            StatusCode::BAD_REQUEST,
            "caption correction context is invalid",
        );
    }
    if std::str::from_utf8(&body[4..audio_start]).is_err() {
        return error(
            StatusCode::BAD_REQUEST,
            "caption correction context must be UTF-8",
        );
    }
    let context = std::str::from_utf8(&body[4..audio_start]).unwrap_or_default();
    if let Err(message) = woom_audio::validate_ogg(&body[audio_start..], 30) {
        return error(StatusCode::BAD_REQUEST, &message.to_string());
    }
    match crate::caption_ai::correct_audio(&state, &body[audio_start..], context).await {
        Ok(text) => Json(json!({ "text": text })).into_response(),
        Err(message) => error(StatusCode::BAD_GATEWAY, &message),
    }
}

async fn caption_streams(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = caption_token_error(&state, &headers) {
        return response;
    }
    Json(json!({ "rooms": state.store.caption_rooms().await })).into_response()
}

// ---------- admin console ----------

const ADMIN_TOKEN_TTL_SECS: i64 = 12 * 3600;

#[derive(Deserialize)]
struct AdminLoginRequest {
    username: Option<String>,
    password: Option<String>,
}

async fn admin_login(
    State(state): State<AppState>,
    Json(body): Json<AdminLoginRequest>,
) -> Response {
    let (Some(expected_user), Some(expected_password)) = (
        state.cfg.admin_user.as_deref(),
        state.cfg.admin_password.as_deref(),
    ) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let username = body.username.unwrap_or_default();
    let password = body.password.unwrap_or_default();
    if username != expected_user || password != expected_password {
        return error(StatusCode::UNAUTHORIZED, "invalid credentials");
    }
    let now = jsonwebtoken::get_current_timestamp();
    let expires_at = now + ADMIN_TOKEN_TTL_SECS as u64;
    let claims = AdminClaims {
        sub: username,
        adm: true,
        exp: expires_at as usize,
        iat: now as usize,
        nbf: now as usize,
    };
    match EncodingKey::from_secret(state.cfg.secret.as_bytes())
        .and_then(|key| encode(&Header::new(Algorithm::HS512), &claims, &key))
    {
        Ok(token) => Json(json!({ "token": token, "expiresAt": expires_at })).into_response(),
        Err(error) => {
            tracing::error!("admin JWT encoding failed: {error}");
            self::error(StatusCode::INTERNAL_SERVER_ERROR, "token error")
        }
    }
}

/// Flat per-record listing for the admin console: no message/caption bodies,
/// just counts and artifact status. Records carry no room topic of their own,
/// so the room's current topic is joined in when the room still exists.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordSummary {
    meeting_no: String,
    room_id: String,
    room_topic: Option<String>,
    started_at: i64,
    duration_secs: i64,
    max_concurrent: usize,
    participant_count: usize,
    message_count: usize,
    caption_count: usize,
    recording_count: usize,
    has_minutes: bool,
    has_polished_transcript: bool,
}

async fn admin_records(State(state): State<AppState>) -> Response {
    let mut summaries = Vec::new();
    for record in state.store.all_records().await {
        summaries.push(RecordSummary {
            meeting_no: record.meeting_no,
            room_topic: state.store.room_topic(&record.room_id).await,
            room_id: record.room_id,
            started_at: record.started_at,
            duration_secs: record.duration_secs,
            max_concurrent: record.max_concurrent,
            participant_count: record.participants.len(),
            message_count: record.messages.len(),
            caption_count: record.captions.len(),
            recording_count: record.recordings.len(),
            has_minutes: !record.minutes.is_empty(),
            has_polished_transcript: !record.polished_transcript.is_empty(),
        });
    }
    Json(summaries).into_response()
}

async fn admin_record_detail(
    State(state): State<AppState>,
    Path(meeting_no): Path<String>,
) -> Response {
    match state.store.record_by_meeting_no(&meeting_no).await {
        Ok(record) => Json(record).into_response(),
        Err(error) => store_error(error),
    }
}

async fn admin_delete_record(
    State(state): State<AppState>,
    Path(meeting_no): Path<String>,
) -> Response {
    match state.store.delete_record(&meeting_no).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => store_error(error),
    }
}

/// Admin artifact generation authorizes by meeting number alone: the admin
/// token replaces the owner/participant visibility check of the user routes.
async fn admin_generate_artifact(
    state: &AppState,
    meeting_no: &str,
    force: bool,
    kind: ArtifactKind,
    size: usize,
    model_id: Option<&str>,
) -> Response {
    if !minutes_config(state).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let record = match state.store.record_by_meeting_no(meeting_no).await {
        Ok(record) => record,
        Err(error) => return store_error(error),
    };
    generate_artifact(state, &record, force, kind, size, model_id).await
}

async fn admin_meeting_minutes(
    State(state): State<AppState>,
    Path(meeting_no): Path<String>,
    Query(query): Query<ArtifactQuery>,
) -> Response {
    admin_generate_artifact(
        &state,
        &meeting_no,
        query.force.unwrap_or(false),
        ArtifactKind::Minutes,
        MINUTES_TRANSCRIPT_LIMIT,
        query.model_id.as_deref(),
    )
    .await
}

async fn admin_cleanup_transcript(
    State(state): State<AppState>,
    Path(meeting_no): Path<String>,
    Query(query): Query<ArtifactQuery>,
) -> Response {
    admin_generate_artifact(
        &state,
        &meeting_no,
        query.force.unwrap_or(false),
        ArtifactKind::Cleanup,
        CLEANUP_CHUNK_LIMIT,
        query.model_id.as_deref(),
    )
    .await
}

async fn create_admin_playback_ticket(
    State(state): State<AppState>,
    Path(meeting_no): Path<String>,
) -> Response {
    match state.store.record_by_meeting_no(&meeting_no).await {
        Ok(_) => issue_playback_ticket(&state, &meeting_no).await,
        Err(error) => store_error(error),
    }
}

async fn admin_record_playback(
    State(state): State<AppState>,
    Path((meeting_no, path)): Path<(String, String)>,
    Query(query): Query<AuthQuery>,
    headers: HeaderMap,
) -> Response {
    playback_object(
        &state,
        &meeting_no,
        &path,
        query.ticket.as_deref(),
        &headers,
    )
    .await
}

/// Remove a recording entry from an archived record. Live777 index and media
/// deletion is best-effort; unsupported deletes rely on deployment retention.
async fn admin_delete_recording(
    State(state): State<AppState>,
    Path((meeting_no, record_dir)): Path<(String, String)>,
) -> Response {
    if record_dir.split('/').any(|segment| segment == "..") {
        return error(StatusCode::BAD_REQUEST, "invalid path");
    }
    let record = match state.store.record_by_meeting_no(&meeting_no).await {
        Ok(record) => record,
        Err(error) => return store_error(error),
    };
    let Some(entry) = record
        .recordings
        .iter()
        .find(|entry| entry.record_dir == record_dir)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let stream_id = entry.stream_id.clone();
    if let Err(error) = state
        .store
        .delete_recording_entry(&meeting_no, &record_dir)
        .await
    {
        return store_error(error);
    }
    if let Some(record_id) = record_dir.rsplit('/').next() {
        recorder::drop_index_entry(&state, &stream_id, record_id).await;
    }
    StatusCode::NO_CONTENT.into_response()
}

// ---------- SSE ----------

async fn create_event_ticket(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
) -> Response {
    if !state.store.is_active(&room_id, &user.0).await {
        return error(StatusCode::FORBIDDEN, "not an active participant");
    }
    let now = crate::store::now_secs();
    let expires_at = now + TICKET_TTL_SECS;
    let claims = EventTicketClaims {
        room_id,
        user_id: user.0,
        event_ticket: true,
        exp: expires_at as usize,
        iat: now as usize,
        nbf: now as usize,
    };
    match sign_ticket(&state.cfg.secret, &claims) {
        Ok(ticket) => Json(json!({ "ticket": ticket, "expiresAt": expires_at })).into_response(),
        Err(error) => {
            tracing::error!("event ticket JWT encoding failed: {error}");
            self::error(StatusCode::INTERNAL_SERVER_ERROR, "token error")
        }
    }
}

#[derive(Deserialize)]
struct AuthQuery {
    ticket: Option<String>,
}

async fn event_user(
    state: &AppState,
    room_id: &str,
    headers: &HeaderMap,
    query: &AuthQuery,
) -> Option<UserId> {
    if let Some(token) = token_from_header(headers) {
        return decode_token(&state.cfg.secret, token)
            .ok()
            .filter(|claims| valid_user_claims(&state.cfg, claims))
            .map(|claims| UserId(claims.id));
    }
    let ticket_value = query.ticket.as_deref()?;
    decode_ticket::<EventTicketClaims>(&state.cfg.secret, ticket_value)
        .ok()
        .filter(|claims| {
            claims.event_ticket && claims.room_id == room_id && !claims.user_id.is_empty()
        })
        .map(|claims| UserId(claims.user_id))
}

type SnapshotFuture = Pin<Box<dyn Future<Output = Option<RoomEvent>> + Send>>;

struct RoomEventStream {
    receiver: BroadcastStream<RoomEvent>,
    state: AppState,
    room_id: String,
    user_id: String,
    initial: Option<RoomEvent>,
    last_revision: u64,
    lagged_snapshot: Option<SnapshotFuture>,
    done: bool,
}

impl Stream for RoomEventStream {
    type Item = RoomEvent;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if this.done {
            return Poll::Ready(None);
        }
        if let Some(initial) = this.initial.take() {
            return Poll::Ready(Some(initial));
        }

        loop {
            if let Some(future) = this.lagged_snapshot.as_mut() {
                match future.as_mut().poll(context) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(event) => {
                        this.lagged_snapshot = None;
                        let Some(event) = event else {
                            this.done = true;
                            return Poll::Ready(None);
                        };
                        this.last_revision = event.revision;
                        if event
                            .snapshot_ref()
                            .is_some_and(|snapshot| !snapshot.is_active(&this.user_id))
                        {
                            this.done = true;
                            // Synthesized per-connection end frame; never
                            // published, so it is not injected into the cable.
                            // Cable clients detect meeting end from broadcast
                            // snapshots (meetingNo mismatch / own leaveAt).
                            return Poll::Ready(Some(RoomEvent::snapshot(
                                &this.room_id,
                                crate::events::Snapshot::ended(event.revision),
                            )));
                        }
                        return Poll::Ready(Some(event));
                    }
                }
            }

            match Pin::new(&mut this.receiver).poll_next(context) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(event))) => {
                    if event.revision <= this.last_revision {
                        continue;
                    }
                    this.last_revision = event.revision;
                    this.done = event
                        .snapshot_ref()
                        .is_some_and(|snapshot| !snapshot.is_active(&this.user_id));
                    return Poll::Ready(Some(event));
                }
                Poll::Ready(Some(Err(_))) => {
                    let state = this.state.clone();
                    let room_id = this.room_id.clone();
                    this.lagged_snapshot = Some(Box::pin(async move {
                        let snapshot = state.store.snapshot(&room_id).await.ok()?;
                        Some(RoomEvent::snapshot(&room_id, snapshot))
                    }));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    return Poll::Ready(None);
                }
            }
        }
    }
}

async fn room_events(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<AuthQuery>,
) -> Response {
    let Some(user) = event_user(&state, &room_id, &headers, &query).await else {
        return error(StatusCode::UNAUTHORIZED, "invalid ticket or token");
    };
    match state.store.require_active(&room_id, &user.0).await {
        Ok(()) => {}
        Err(StoreError::NotFound) => return error(StatusCode::NOT_FOUND, "room not found"),
        Err(StoreError::NotParticipant) => {
            return error(StatusCode::FORBIDDEN, "not an active participant")
        }
        Err(error) => return store_error(error),
    }
    let receiver = state.bus.subscribe(&room_id);
    let initial = match state.store.snapshot(&room_id).await {
        Ok(snapshot) if snapshot.is_active(&user.0) => snapshot,
        Ok(_) => return error(StatusCode::FORBIDDEN, "not an active participant"),
        Err(StoreError::NotFound) => return error(StatusCode::NOT_FOUND, "room not found"),
        Err(error) => return store_error(error),
    };
    let initial_event = RoomEvent::snapshot(&room_id, initial);
    let stream = RoomEventStream {
        receiver: BroadcastStream::new(receiver),
        state,
        room_id,
        user_id: user.0,
        last_revision: initial_event.revision,
        initial: Some(initial_event),
        lagged_snapshot: None,
        done: false,
    };
    let stream =
        stream.map(|event| Ok::<_, Infallible>(Event::default().data(event.payload_json())));
    Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeywordRequest {
    meeting_no: String,
    keywords: Vec<String>,
}
async fn set_asr_keywords(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    axum::Extension(user): axum::Extension<UserId>,
    Json(body): Json<KeywordRequest>,
) -> Response {
    if body.keywords.len() > 32
        || body
            .keywords
            .iter()
            .any(|s| s.chars().count() > 40 || s.chars().any(char::is_control))
    {
        return error(
            StatusCode::BAD_REQUEST,
            "at most 32 keywords, each at most 40 characters",
        );
    }
    match state
        .store
        .set_asr_keywords(&room_id, &body.meeting_no, Some(&user.0), body.keywords)
        .await
    {
        Ok(()) => {
            if let Some((meeting, _)) = state.store.keyword_context(&room_id).await {
                let ai = state.ai.clone();
                tokio::spawn(async move {
                    let _ = ai.set_keywords(crate::asr_keywords::hints(&meeting)).await;
                });
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => store_error(e),
    }
}
