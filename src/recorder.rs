//! Live777 recorder integration. WOOM drives retained audio/video recording
//! and temporary minutes audio per meeting by starting/stopping Live777's recorder
//! for every publishing stream. Live777 `auto_streams` is not used because
//! WOOM participant and derived screen ids map to rooms only through WOOM state.
//!
//! Stop signals follow media-session revocation: API hooks enqueue stops for
//! revoked WHIP sessions (leave, kick, meeting end, sweep). Leased workers
//! execute recording changes, and periodic reconciliation repairs drift.

use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;

use crate::api::AppState;
use crate::execution::Lease;
use crate::model::{RecordingInfo, RecordingKind, StreamKind};
use crate::proxy::MediaSession;
use crate::store::now_secs;

static LAST_RECORD_ID: AtomicU64 = AtomicU64::new(0);

fn next_record_id() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64;
    let mut last = LAST_RECORD_ID.load(Ordering::Relaxed);
    loop {
        let next = now.max(last.saturating_add(1));
        match LAST_RECORD_ID.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return next,
            Err(current) => last = current,
        }
    }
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

/// Start recording one stream and note the entry on the meeting. Returns the
/// entry on success; Live777 errors (including 501 = feature missing) are
/// logged and yield `None`.
async fn start_stream(
    state: &AppState,
    meeting_no: &str,
    stream_id: &str,
    user_id: &str,
    name: &str,
    screen: bool,
    selection: (RecordingKind, bool, bool),
) -> Option<RecordingInfo> {
    let (kind, minutes, transcription_only) = selection;
    let record_audio = kind == RecordingKind::Audio || !screen;
    // Live777 derives its index id from this numeric directory. Keep it unique
    // across rapid mode changes so deleting one segment cannot affect another.
    let request = serde_json::json!({
        "base_dir": format!("{stream_id}/{}", next_record_id()),
        "audio": record_audio,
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
    if body.audio != record_audio || body.video != (kind == RecordingKind::Video) {
        tracing::warn!("Live777 accepted a different recording track selection");
        stop_stream(state, stream_id).await;
        return None;
    }
    let entry = RecordingInfo {
        stream_id: stream_id.to_string(),
        kind,
        minutes,
        transcription_only,
        user_id: user_id.to_string(),
        name: name.to_string(),
        record_dir: body.record_dir,
        started_at: now_secs(),
        duration_secs: None,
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

async fn stop_stream(state: &AppState, stream_id: &str) -> bool {
    match live777(state, Method::DELETE, &format!("/api/record/{stream_id}"))
        .send()
        .await
    {
        // 404 = never recorded or already finalized
        Ok(response)
            if response.status().is_success() || response.status() == StatusCode::NOT_FOUND =>
        {
            true
        }
        Ok(response) => {
            tracing::warn!(
                "Live777 record stop for {stream_id} returned {}",
                response.status()
            );
            false
        }
        Err(error) => {
            tracing::warn!("Live777 record stop for {stream_id} failed: {error}");
            false
        }
    }
}

async fn lease_valid(state: &AppState, lease: Option<&Lease>) -> bool {
    match lease {
        Some(lease) => state.store.lease_valid(lease).await.unwrap_or(false),
        None => true,
    }
}

/// Reconcile a freshly registered WHIP session with its meeting's recording
/// switches. Called from the media proxy after a successful publish handshake.
pub(crate) async fn start_for_session(state: &AppState, session: &MediaSession) {
    if state.store.is_shared() {
        sync_meeting(state, &session.room_id, &session.meeting_no).await;
        return;
    }
    start_for_session_with_lease(state, session, None).await;
}

async fn start_for_session_with_lease(
    state: &AppState,
    session: &MediaSession,
    lease: Option<&Lease>,
) {
    if state.store.is_shared() && lease.is_none() {
        return;
    }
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
    let minutes = meeting.minutes_recording_at.is_some();
    let screen = session.stream_kind == StreamKind::Screen;
    let desired = if meeting.recording_at.is_some() {
        Some((RecordingKind::Video, minutes && !screen, false))
    } else if screen {
        None
    } else if meeting.audio_recording_at.is_some() {
        Some((RecordingKind::Audio, minutes, false))
    } else if minutes {
        Some((RecordingKind::Audio, true, true))
    } else {
        None
    };
    let meeting_no = meeting.meeting_no.clone();
    let open: Vec<RecordingInfo> = state
        .store
        .meeting_recordings(&meeting_no)
        .await
        .into_iter()
        .filter(|entry| entry.stream_id == session.stream_id && entry.duration_secs.is_none())
        .collect();
    if open
        .first()
        .is_some_and(|entry| Some((entry.kind, entry.minutes, entry.transcription_only)) == desired)
    {
        return;
    }
    if !open.is_empty() {
        if !lease_valid(state, lease).await || !stop_stream(state, &session.stream_id).await {
            return;
        }
        if state
            .store
            .finish_recording_entry(&meeting_no, &session.stream_id, now_secs())
            .await
            .is_err()
        {
            return;
        }
    }
    let Some((kind, minutes, transcription_only)) = desired else {
        return;
    };
    let name = room
        .streams
        .get(&session.stream_id)
        .map(|presence| presence.name.clone())
        .filter(|name| !name.is_empty())
        .or_else(|| {
            room.participants
                .iter()
                .find(|participant| participant.user_id == session.user_id)
                .map(|participant| participant.name.clone())
        })
        .unwrap_or_default();
    if !lease_valid(state, lease).await {
        return;
    }
    start_stream(
        state,
        &meeting_no,
        &session.stream_id,
        &session.user_id,
        &name,
        screen,
        (kind, minutes, transcription_only),
    )
    .await;
}

/// Stop recording for a revoked WHIP session when it has a recording entry.
/// Safe to call for sessions that were never recorded (checks the store
/// first, so no Live777 call is made in the common case).
pub(crate) async fn stop_for_session(state: &AppState, session: &MediaSession) -> bool {
    if session.kind != "whip" {
        return true;
    }
    if !state
        .store
        .stream_recording_exists(&session.meeting_no, &session.stream_id)
        .await
    {
        return true;
    }
    if !stop_stream(state, &session.stream_id).await {
        return false;
    }
    // Still-open entries belong to an ongoing meeting; archived ones were
    // already closed by end_meeting and this persist is a no-op.
    state
        .store
        .finish_recording_entry(&session.meeting_no, &session.stream_id, now_secs())
        .await
        .is_ok()
}

/// Stop recordings for a batch of revoked sessions (leave/kick/end/sweep).
pub(crate) async fn stop_for_sessions(state: &AppState, sessions: &[MediaSession]) {
    if state.store.is_shared() {
        for session in sessions {
            let resource = format!(
                "{}:{}:{}",
                session.room_id, session.meeting_no, session.stream_id
            );
            if let Err(error) = state
                .store
                .enqueue_job_on_queue(
                    state.job_queue(),
                    "recording_stop",
                    &resource,
                    serde_json::to_value(session).unwrap_or_default(),
                    false,
                )
                .await
            {
                tracing::error!("could not enqueue recording stop: {error}");
            }
        }
        return;
    }
    for session in sessions {
        stop_for_session(state, session).await;
    }
}

/// Reconcile every publishing stream with the meeting's recording switches.
/// Retained video or audio also satisfies minutes capture; minutes-only audio
/// is marked for deletion after transcription.
pub(crate) async fn sync_meeting(state: &AppState, room_id: &str, meeting_no: &str) {
    if state.store.is_shared() {
        let payload = serde_json::json!({"roomId": room_id, "meetingNo": meeting_no});
        if let Err(error) = state
            .store
            .enqueue_job_on_queue(
                state.job_queue(),
                "recording_reconcile",
                meeting_no,
                payload,
                false,
            )
            .await
        {
            tracing::error!("could not enqueue recording reconcile: {error}");
        }
        return;
    }
    sync_meeting_with_lease(state, room_id, meeting_no, None).await;
}

pub(crate) async fn reconcile_meeting(state: &AppState, room_id: &str, meeting_no: &str) {
    if !state.store.is_shared() {
        sync_meeting_with_lease(state, room_id, meeting_no, None).await;
        return;
    }
    if let Err(error) = state.store.refresh().await {
        tracing::error!("could not refresh recording state: {error}");
        return;
    }
    let resource = format!("recording:{meeting_no}");
    let lease = match state
        .store
        .acquire_lease(&resource, &state.instance_id, 60)
        .await
    {
        Ok(Some(lease)) => lease,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!("could not acquire recording lease: {error}");
            return;
        }
    };
    sync_meeting_with_lease(state, room_id, meeting_no, Some(&lease)).await;
    let _ = state.store.release_lease(&lease).await;
}

async fn sync_meeting_with_lease(
    state: &AppState,
    room_id: &str,
    meeting_no: &str,
    lease: Option<&Lease>,
) {
    if state.store.is_shared() && lease.is_none() {
        return;
    }
    let sessions: Vec<MediaSession> = if state.store.is_shared() {
        state
            .store
            .media_sessions()
            .await
            .into_iter()
            .filter(|session| {
                session.kind == "whip"
                    && session.room_id == room_id
                    && session.meeting_no == meeting_no
            })
            .collect()
    } else {
        state
            .media_sessions
            .lock()
            .await
            .values()
            .filter(|session| {
                session.kind == "whip"
                    && session.room_id == room_id
                    && session.meeting_no == meeting_no
            })
            .cloned()
            .collect()
    };
    for entry in state.store.meeting_recordings(meeting_no).await {
        if entry.duration_secs.is_none()
            && !sessions
                .iter()
                .any(|session| session.stream_id == entry.stream_id)
        {
            if !lease_valid(state, lease).await {
                return;
            }
            if !stop_stream(state, &entry.stream_id).await {
                continue;
            }
            let _ = state
                .store
                .finish_recording_entry(meeting_no, &entry.stream_id, now_secs())
                .await;
        }
    }
    for session in sessions {
        start_for_session_with_lease(state, &session, lease).await;
    }
}

/// Best-effort removal of a recording from Live777: ack the index row, then
/// delete it with `delete_files`. Returns whether deletion succeeded or the
/// entry was already absent. Older versions may only drop the index row.
pub(crate) async fn drop_index_entry(state: &AppState, stream_id: &str, record_id: &str) -> bool {
    let ack = serde_json::json!({
        "records": [{ "stream": stream_id, "record": record_id }]
    });
    let delete = serde_json::json!({
        "records": [{ "stream": stream_id, "record": record_id }],
        // remove the media files too; older Live777 ignores the unknown
        // field and only drops the index row
        "delete_files": true,
    });
    let mut deleted = false;
    for (method, body) in [(Method::PATCH, ack), (Method::DELETE, delete)] {
        match live777(state, method.clone(), "/api/recordings")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
        {
            Ok(response)
                if response.status().is_success()
                    || (method == Method::DELETE && response.status() == StatusCode::NOT_FOUND) =>
            {
                deleted |= method == Method::DELETE;
            }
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
    deleted
}

/// Periodic drift repair driven by the worker sweep: reconcile recording kinds,
/// start publishers that lack an open entry (WOOM restart, hook misses), and
/// stop entries whose publisher session is gone.
pub(crate) async fn reconcile(state: &AppState) {
    if state.is_draining() {
        return;
    }
    for (room_id, meeting_no) in state.store.recording_meetings().await {
        reconcile_meeting(state, &room_id, &meeting_no).await;
    }
}
