//! Authenticated WOOM boundary; provider implementation lives in woom-ai.
use crate::api::AppState;
use axum::{
    extract::{State, WebSocketUpgrade},
    http::HeaderMap,
    response::{IntoResponse, Response},
};
pub async fn stream_asr(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Some(response) = crate::api::caption_token_error(&state, &headers) {
        return response;
    }
    upgrade
        .max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| async move { state.ai.serve_asr(socket).await })
        .into_response()
}
pub async fn translate(state: &AppState, text: &str, language: &str) -> Result<String, String> {
    state.ai.translate(text, language).await
}
pub async fn correct_audio(state: &AppState, ogg: &[u8], context: &str) -> Result<String, String> {
    state.ai.correct(ogg, context).await
}
