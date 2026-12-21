//! Live777 recorder integration. WOOM drives independent audio and video
//! recording per meeting by starting/stopping Live777's per-stream recorder
//! for every publishing participant. Live777 `auto_streams` is not used because
//! WOOM stream ids are per-user UUIDs that map to rooms only through WOOM state.
//!
//! Stop signals follow media-session revocation: whoever revokes a WHIP
//! session (leave, kick, meeting end, sweep) also stops its recording, and
//! the periodic reconcile repairs drift (WOOM restart, crashed publishers).

use axum::http::StatusCode;
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;

use crate::api::AppState;
use crate::model::{RecordingInfo, RecordingKind};
use crate::proxy::MediaSession;
use crate::store::{now_millis, now_secs};

#[derive(Default, Deserialize)]
struct RecorderCapabilities {
    #[serde(default)]
    audio: bool,
}

#[derive(Default, Deserialize)]
struct StartRecordResponse {
    record_dir: String,
    #[serde(default)]
    audio: bool,
    #[serde(default)]
    video: bool,
}

fn live777(state: &AppState, method: Method, path: &str) -> RequestBuilder {
    let request = state.http.request(
        method,
        format!("{}{path}", state.cfg.live777_url.trim_end_matches('/')),
    );
    if state.cfg.live777_token.is_empty() {
        request
    } else {
        request.bearer_auth(&state.cfg.live777_token)
    }
}

/// Whether the Live777 upstream has the recorder feature compiled in.
pub(crate) async fn available(state: &AppState) -> bool {
    match live777(state, Method::GET, "/api/playback").send().await {
        Ok(response) => response.status() != StatusCode::NOT_IMPLEMENTED,
        Err(error) => {
            tracing::warn!("Live777 recorder probe failed: {error}");
            false
        }
    }
}

pub(crate) async fn audio_recording_available(state: &AppState) -> bool {
    match live777(state, Method::GET, "/api/record/capabilities")
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response
            .json::<RecorderCapabilities>()
            .await
            .is_ok_and(|capabilities| capabilities.audio),
        Ok(_) => false,
        Err(error) => {
            tracing::warn!("Live777 audio recorder probe failed: {error}");
            false
        }
    }
}

/// Start recording one stream and note the entry on the meeting. Returns the
/// entry on success; Live777 errors (including 501 = feature missing) are
/// logged and yield `None`.
async fn start_stream(
    state: &AppState,
    meeting_no: &str,
    stream_id: &str,
    user_id: &str,
    name: &str,
    kind: RecordingKind,
) -> Option<RecordingInfo> {
    // A millisecond numeric directory keeps rapid mode changes in distinct
    // Live777 index entries instead of reusing the same second-level path.
    let request = serde_json::json!({
        "base_dir": format!("{stream_id}/{}", now_millis()),
        "audio": true,
        "video": kind == RecordingKind::Video,
    });
    let response = match live777(state, Method::POST, &format!("/api/record/{stream_id}"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(request.to_string())
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!("Live777 record start for {stream_id} failed: {error}");
            return None;
        }
    };
    if !response.status().is_success() {
        tracing::warn!(
            "Live777 record start for {stream_id} returned {}",
            response.status()
        );
        return None;
    }
    let body = response
        .text()
        .await
        .ok()
        .and_then(|body| serde_json::from_str::<StartRecordResponse>(&body).ok())
        .unwrap_or_default();
    if body.record_dir.is_empty() {
        tracing::warn!("Live777 record start for {stream_id} returned no record_dir");
        return None;
    }
    if kind == RecordingKind::Audio && (!body.audio || body.video) {
        // Older Live777 versions ignore track selection. Never leave them
        // recording video after the owner explicitly requested audio only.
        tracing::warn!("Live777 does not support independent track recording");
        stop_stream(state, stream_id).await;
        return None;
    }
    let entry = RecordingInfo {
        stream_id: stream_id.to_string(),
        kind,
        user_id: user_id.to_string(),
        name: name.to_string(),
        record_dir: body.record_dir,
        started_at: now_secs(),
        ended_at: None,
    };
    if let Err(error) = state
        .store
        .add_recording_entry(meeting_no, entry.clone())
        .await
    {
        tracing::error!("recording entry persist failed: {error}");
        stop_stream(state, stream_id).await;
        return None;
    }
    Some(entry)
}

async fn stop_stream(state: &AppState, stream_id: &str) {
    match live777(state, Method::DELETE, &format!("/api/record/{stream_id}"))
        .send()
        .await
    {
        // 404 = never recorded or already finalized
        Ok(response)
            if response.status().is_success() || response.status() == StatusCode::NOT_FOUND => {}
        Ok(response) => tracing::warn!(
            "Live777 record stop for {stream_id} returned {}",
            response.status()
        ),
        Err(error) => tracing::warn!("Live777 record stop for {stream_id} failed: {error}"),
    }
}

/// Reconcile a freshly registered WHIP session with its meeting's recording
/// switches. Called from the media proxy after a successful publish handshake.
pub(crate) async fn start_for_session(state: &AppState, session: &MediaSession) {
    if session.kind != "whip" {
        return;
    }
    let Some(room) = state.store.room_state(&session.room_id).await else {
        return;
    };
    let Some(meeting) = room.meeting.as_ref() else {
        return;
    };
    if meeting.meeting_no != session.meeting_no {
        return;
    }
    let desired = if meeting.recording_at.is_some() {
        Some(RecordingKind::Video)
    } else if meeting.audio_recording_at.is_some() {
        Some(RecordingKind::Audio)
    } else {
        None
    };
    let meeting_no = meeting.meeting_no.clone();
    let open: Vec<RecordingInfo> = state
        .store
        .meeting_recordings(&meeting_no)
        .await
        .into_iter()
        .filter(|entry| entry.stream_id == session.stream_id && entry.ended_at.is_none())
        .collect();
    if open
        .first()
        .is_some_and(|entry| Some(entry.kind) == desired)
    {
        return;
    }
    if !open.is_empty() {
        stop_stream(state, &session.stream_id).await;
        let _ = state
            .store
            .finish_recording_entry(&meeting_no, &session.stream_id, now_secs())
            .await;
    }
    let Some(kind) = desired else {
        return;
    };
    let name = room
        .participants
        .iter()
        .find(|participant| participant.user_id == session.user_id)
        .map(|participant| participant.name.clone())
        .unwrap_or_default();
    start_stream(
        state,
        &meeting_no,
        &session.stream_id,
        &session.user_id,
        &name,
        kind,
    )
    .await;
}

/// Stop recording for a revoked WHIP session when it has a recording entry.
/// Safe to call for sessions that were never recorded (checks the store
/// first, so no Live777 call is made in the common case).
pub(crate) async fn stop_for_session(state: &AppState, session: &MediaSession) {
    if session.kind != "whip" {
        return;
    }
    if !state
        .store
        .stream_recording_exists(&session.meeting_no, &session.stream_id)
        .await
    {
        return;
    }
    stop_stream(state, &session.stream_id).await;
    // Still-open entries belong to an ongoing meeting; archived ones were
    // already closed by end_meeting and this persist is a no-op.
    let _ = state
        .store
        .finish_recording_entry(&session.meeting_no, &session.stream_id, now_secs())
        .await;
}

/// Stop recordings for a batch of revoked sessions (leave/kick/end/sweep).
pub(crate) async fn stop_for_sessions(state: &AppState, sessions: &[MediaSession]) {
    for session in sessions {
        stop_for_session(state, session).await;
    }
}

/// Reconcile every publishing stream with the meeting's independent audio and
/// video switches. Video satisfies both switches; audio-only is used alone.
pub(crate) async fn sync_meeting(state: &AppState, room_id: &str, meeting_no: &str) {
    let sessions: Vec<MediaSession> = state
        .media_sessions
        .lock()
        .await
        .values()
        .filter(|session| {
            session.kind == "whip" && session.room_id == room_id && session.meeting_no == meeting_no
        })
        .cloned()
        .collect();
    for entry in state.store.meeting_recordings(meeting_no).await {
        if entry.ended_at.is_none()
            && !sessions
                .iter()
                .any(|session| session.stream_id == entry.stream_id)
        {
            stop_stream(state, &entry.stream_id).await;
            let _ = state
                .store
                .finish_recording_entry(meeting_no, &entry.stream_id, now_secs())
                .await;
        }
    }
    for session in sessions {
        start_for_session(state, &session).await;
    }
}

/// Best-effort removal of a recording from Live777: ack the index row, then
/// delete it with `delete_files` so the media files leave storage too. Older
/// Live777 versions ignore the unknown field and only drop the index row.
pub(crate) async fn drop_index_entry(state: &AppState, stream_id: &str, record_id: &str) {
    let ack = serde_json::json!({
        "records": [{ "stream": stream_id, "record": record_id }]
    });
    let delete = serde_json::json!({
        "records": [{ "stream": stream_id, "record": record_id }],
        // remove the media files too; older Live777 ignores the unknown
        // field and only drops the index row
        "delete_files": true,
    });
    for (method, body) in [(Method::PATCH, ack), (Method::DELETE, delete)] {
        match live777(state, method.clone(), "/api/recordings")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {}
            Ok(response) => tracing::warn!(
                "Live777 recording index {method} for {stream_id}/{record_id} returned {}",
                response.status()
            ),
            Err(error) => {
                tracing::warn!(
                    "Live777 recording index {method} for {stream_id}/{record_id} failed: {error}"
                )
            }
        }
    }
}

/// Periodic drift repair driven by the API sweep: reconcile recording kinds,
/// start publishers that lack an open entry (WOOM restart, hook misses), and
/// stop entries whose publisher session is gone.
pub(crate) async fn reconcile(state: &AppState) {
    for (room_id, meeting_no) in state.store.recording_meetings().await {
        sync_meeting(state, &room_id, &meeting_no).await;
    }
}
