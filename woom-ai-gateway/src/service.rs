use crate::Engine;
use axum::{
    extract::{DefaultBodyLimit, Multipart, Query, Request, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(Clone)]
struct Service {
    engine: Engine,
    token: Arc<str>,
    capacity: Arc<Semaphore>,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct TextRequest {
    pub system: String,
    pub user: String,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct TranslationRequest {
    pub text: String,
    pub language: String,
}

pub fn router(engine: Engine, token: String) -> anyhow::Result<Router> {
    anyhow::ensure!(
        token.trim().len() >= 32,
        "WOOM_AI_GATEWAY_TOKEN must contain at least 32 bytes"
    );
    let state = Service {
        engine,
        token: token.into(),
        capacity: Arc::new(Semaphore::new(32)),
    };
    let protected = Router::new()
        .route("/v1/asr", get(asr))
        .route("/v1/usage", get(usage))
        .route("/v1/asr/keywords", post(set_keywords))
        .route("/v1/asr/keywords/prune", post(prune_keywords))
        .route("/v1/text/completions", post(complete))
        .route("/v1/translations", post(translate))
        .route("/v1/audio/corrections", post(correct))
        .route("/v1/audio/transcriptions", post(transcribe))
        .route("/v1/capabilities", get(capabilities))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    Ok(Router::new()
        .route("/health", get(|| async { StatusCode::OK }))
        .merge(protected)
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024 + 65536))
        .with_state(state))
}
async fn authenticate(
    State(state): State<Service>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    let valid = headers
        .get("authorization")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        == Some(&state.token);
    if !valid {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(permit) = state.capacity.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let response = next.run(request).await;
    drop(permit);
    response
}
async fn capabilities(State(s): State<Service>) -> Json<serde_json::Value> {
    Json(
        json!({"text":s.engine.cfg.text_enabled(),"transcription":s.engine.cfg.transcription_enabled(),"correction":s.engine.cfg.corrector_url.is_some(),"models":s.engine.cfg.catalog()}),
    )
}
fn scoped(
    engine: &Engine,
    headers: &HeaderMap,
    default_feature: &str,
) -> Result<Engine, StatusCode> {
    let mut context: woom_usage::Context = match headers.get(woom_usage::CONTEXT_HEADER) {
        Some(h) => serde_json::from_str(h.to_str().map_err(|_| StatusCode::BAD_REQUEST)?)
            .map_err(|_| StatusCode::BAD_REQUEST)?,
        None => Default::default(),
    };
    woom_usage::sanitize(&mut context);
    context.validate().map_err(|_| StatusCode::BAD_REQUEST)?;
    let feature = headers
        .get("x-woom-ai-feature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(default_feature);
    if ![
        "text",
        "minutes",
        "cleanup",
        "translation",
        "keywords",
        "transcription",
        "caption_correction",
        "realtime_asr",
    ]
    .contains(&feature)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let selection = match headers.get(crate::selection::SELECTION_HEADER) {
        Some(value) => serde_json::from_str(value.to_str().map_err(|_| StatusCode::BAD_REQUEST)?)
            .map_err(|_| StatusCode::BAD_REQUEST)?,
        None => crate::Selection::default(),
    };
    let version = match headers.get(crate::selection::VERSION_HEADER) {
        Some(value) => value
            .to_str()
            .map_err(|_| StatusCode::BAD_REQUEST)?
            .parse()
            .map_err(|_| StatusCode::BAD_REQUEST)?,
        None => 0,
    };
    Ok(engine
        .selected(selection, version)
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .scoped(context, feature))
}
#[derive(Default, Deserialize)]
struct UsageQuery {
    #[serde(default)]
    cursor: u64,
}
async fn usage(State(s): State<Service>, Query(q): Query<UsageQuery>) -> Response {
    match &s.engine.usage {
        Some(m) => match m.journal.page(q.cursor, None, 256).await {
            Ok(mut p) => {
                if !m.healthy() {
                    p.warnings.push("ai_usage_persistence_failed".into());
                }
                Json(p).into_response()
            }
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
fn result(r: Result<String, String>) -> Response {
    match r {
        Ok(text) => Json(json!({"text":text})).into_response(),
        Err(message) => {
            tracing::warn!(error = %message, "AI provider request failed");
            (StatusCode::BAD_GATEWAY, Json(json!({"error":message}))).into_response()
        }
    }
}
async fn complete(
    State(s): State<Service>,
    headers: HeaderMap,
    Json(r): Json<TextRequest>,
) -> Response {
    let engine = match scoped(&s.engine, &headers, "text") {
        Ok(e) => e,
        Err(e) => return e.into_response(),
    };
    if r.system.len() + r.user.len() > 1024 * 1024 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    result(engine.complete(&r.system, &r.user).await)
}
async fn translate(
    State(s): State<Service>,
    headers: HeaderMap,
    Json(r): Json<TranslationRequest>,
) -> Response {
    let engine = match scoped(&s.engine, &headers, "translation") {
        Ok(e) => e,
        Err(e) => return e.into_response(),
    };
    if r.text.len() > 65536 || r.language.is_empty() || r.language.len() > 64 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    result(engine.translate(&r.text, &r.language).await)
}
async fn audio(mut data: Multipart, max_seconds: u32) -> Result<(Vec<u8>, String), StatusCode> {
    let mut file = None;
    let mut context = String::new();
    while let Some(field) = data
        .next_field()
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?
    {
        match field.name() {
            Some("file") if file.is_none() => {
                let bytes = field.bytes().await.map_err(|_| StatusCode::BAD_REQUEST)?;
                if bytes.len() > 8 * 1024 * 1024 {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                file = Some(bytes.to_vec());
            }
            Some("context") => {
                context = field.text().await.map_err(|_| StatusCode::BAD_REQUEST)?;
                if context.len() > 4096 {
                    return Err(StatusCode::BAD_REQUEST);
                }
            }
            _ => return Err(StatusCode::BAD_REQUEST),
        }
    }
    let file = file.ok_or(StatusCode::BAD_REQUEST)?;
    woom_audio::validate_ogg(&file, max_seconds).map_err(|error| {
        tracing::warn!(%error, "rejected invalid Ogg audio");
        StatusCode::BAD_REQUEST
    })?;
    Ok((file, context))
}
async fn correct(State(s): State<Service>, headers: HeaderMap, data: Multipart) -> Response {
    let engine = match scoped(&s.engine, &headers, "caption_correction") {
        Ok(e) => e,
        Err(e) => return e.into_response(),
    };
    match audio(data, 30).await {
        Ok((audio, context)) => result(engine.correct(&audio, &context).await),
        Err(e) => e.into_response(),
    }
}
async fn transcribe(State(s): State<Service>, headers: HeaderMap, data: Multipart) -> Response {
    let engine = match scoped(&s.engine, &headers, "transcription") {
        Ok(e) => e,
        Err(e) => return e.into_response(),
    };
    match audio(data, 120).await {
        Ok((audio, context)) => result(engine.transcribe_with_context(&audio, &context).await),
        Err(e) => e.into_response(),
    }
}
async fn asr(State(s): State<Service>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let engine = match scoped(&s.engine, &headers, "realtime_asr") {
        Ok(e) => e,
        Err(e) => return e.into_response(),
    };
    let Ok(permit) = s.capacity.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            crate::stream::serve_asr(socket, engine).await;
        })
        .into_response()
}

async fn set_keywords(State(s): State<Service>, Json(hints): Json<crate::SpeechHints>) -> Response {
    if hints.keywords.len() > 32 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    result(s.engine.set_keywords(hints).await.map(|_| String::new()))
}

async fn prune_keywords(State(s): State<Service>, Json(active): Json<Vec<String>>) -> Response {
    if active.len() > 128 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    result(
        s.engine
            .prune_keywords(&active)
            .await
            .map(|_| String::new()),
    )
}
