//! Authenticated WOOM boundary; provider implementation lives in woom-ai.
use crate::api::AppState;
use axum::{
    extract::{Query, State, WebSocketUpgrade},
    http::HeaderMap,
    response::{IntoResponse, Response},
};
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamQuery {
    room_id: Option<String>,
    meeting_no: Option<String>,
    user_id: Option<String>,
}
pub async fn stream_asr(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Some(response) = crate::api::caption_token_error(&state, &headers) {
        return response;
    }
    let mut selection = woom_ai::Selection::default();
    let mut version = 0;
    let mut participant = String::new();
    let hints = match query.room_id {
        Some(room) => match state.store.keyword_context(&room).await {
            Some((meeting, _)) if query.meeting_no.as_deref() == Some(&meeting.meeting_no) => {
                selection = meeting.ai.for_feature("realtime_asr");
                version = meeting.ai_version;
                participant = paid_participant(&state, &room, query.user_id.as_deref()).await;
                crate::asr_keywords::hints(&meeting)
            }
            _ => return axum::http::StatusCode::NOT_FOUND.into_response(),
        },
        None => woom_ai::SpeechHints::default(),
    };
    let ai = match state.ai.selected(selection, version) {
        Ok(ai) => ai,
        Err(_) => return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    let ai = ai.scoped(
        crate::usage::context(&hints.meeting_id, &participant, "realtime_asr"),
        "realtime_asr",
    );
    upgrade
        .max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| async move { ai.serve_asr_with_hints(socket, hints).await })
        .into_response()
}
/// Participant attribution is never self-asserted: only an active member of
/// this meeting can be reported as the payer of a live ASR session, so a
/// caption token holder cannot shift AI cost onto somebody else.
async fn paid_participant(state: &AppState, room: &str, user: Option<&str>) -> String {
    match user {
        Some(id) if state.store.require_active(room, id).await.is_ok() => id.to_string(),
        _ => String::new(),
    }
}
pub async fn translate(state: &AppState, text: &str, language: &str) -> Result<String, String> {
    state.ai.translate(text, language).await
}
pub async fn correct_audio(state: &AppState, ogg: &[u8], context: &str) -> Result<String, String> {
    state.ai.correct(ogg, context).await
}
