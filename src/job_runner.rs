use std::time::Duration;

use crate::{
    api::{self, AppState},
    execution::Job,
};

pub fn spawn(state: AppState) -> Option<tokio::task::JoinHandle<()>> {
    if !state.store.is_shared() {
        return None;
    }
    Some(tokio::spawn(async move {
        let stop = recording_stop_loop(state.clone());
        let reconcile = recording_reconcile_loop(state.clone());
        let artifacts = artifact_loop(state.clone());
        let transcription = async move {
            loop {
                if state.is_draining() {
                    break;
                }
                let job = match state
                    .store
                    .claim_job_on_queue(
                        state.job_queue(),
                        "audio_transcription",
                        &state.instance_id,
                        60,
                    )
                    .await
                {
                    Ok(Some(job)) => job,
                    Ok(None) => {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        continue;
                    }
                    Err(error) => {
                        tracing::error!("could not claim transcription job: {error}");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };
                if let Err(error) = state.store.refresh().await {
                    tracing::error!("could not refresh state for transcription job: {error}");
                    let _ = state
                        .store
                        .fail_job(&job, "could not load meeting state", 5)
                        .await;
                    continue;
                }
                process_transcription(&state, job).await;
            }
        };
        tokio::join!(stop, reconcile, transcription, artifacts);
    }))
}

async fn artifact_loop(state: AppState) {
    loop {
        if state.is_draining() {
            break;
        }
        let job = match state
            .store
            .claim_job_on_queue(state.job_queue(), "artifact", &state.instance_id, 120)
            .await
        {
            Ok(Some(job)) => job,
            Ok(None) => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            Err(error) => {
                tracing::error!("could not claim artifact job: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let kind = match job.payload["kind"].as_str() {
            Some("minutes") => api::ArtifactKind::Minutes,
            Some("cleanup") => api::ArtifactKind::Cleanup,
            _ => {
                let _ = state
                    .store
                    .fail_job(&job, "invalid artifact kind", 60)
                    .await;
                continue;
            }
        };
        let meeting_no = job.payload["meetingNo"].as_str().unwrap_or_default();
        if let Err(error) = state.store.refresh().await {
            let _ = state
                .store
                .fail_job(&job, &format!("could not refresh record: {error}"), 5)
                .await;
            continue;
        }
        let record = match state.store.record_by_meeting_no(meeting_no).await {
            Ok(record) => record,
            Err(error) => {
                let _ = state.store.fail_job(&job, &error.to_string(), 15).await;
                continue;
            }
        };
        let model_id = job.payload["modelId"].as_str();
        // Artifact generation can exceed the 120s claim lease; renew it in the
        // background so the job is not re-claimed mid-generation.
        let renewer = spawn_lease_renewer(&state, &job, 120, Duration::from_secs(60));
        let result = api::generate_artifact_content(
            &state,
            &record,
            kind,
            kind.transcript_limit(),
            model_id,
        )
        .await;
        renewer.abort();
        match result {
            Ok(_) => {
                if let Err(error) = state.store.complete_job(&job).await {
                    tracing::error!("could not complete artifact job: {error}");
                }
            }
            Err(response) => {
                let message = format!("artifact generation failed: {}", response.status());
                let _ = state.store.fail_job(&job, &message, 15).await;
            }
        }
    }
}

async fn recording_reconcile_loop(state: AppState) {
    loop {
        if state.is_draining() {
            break;
        }
        let job = match state
            .store
            .claim_job_on_queue(
                state.job_queue(),
                "recording_reconcile",
                &state.instance_id,
                60,
            )
            .await
        {
            Ok(Some(job)) => job,
            Ok(None) => {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            Err(error) => {
                tracing::error!("could not claim recording reconcile job: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let (Some(room_id), Some(meeting_no)) = (
            job.payload["roomId"].as_str(),
            job.payload["meetingNo"].as_str(),
        ) else {
            let _ = state
                .store
                .fail_job(&job, "invalid recording reconcile payload", 60)
                .await;
            continue;
        };
        crate::recorder::reconcile_meeting(&state, room_id, meeting_no).await;
        if let Err(error) = state.store.complete_job(&job).await {
            tracing::error!("could not complete recording reconcile job: {error}");
        }
    }
}

async fn recording_stop_loop(state: AppState) {
    loop {
        if state.is_draining() {
            break;
        }
        let job = match state
            .store
            .claim_job_on_queue(state.job_queue(), "recording_stop", &state.instance_id, 60)
            .await
        {
            Ok(Some(job)) => job,
            Ok(None) => {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            Err(error) => {
                tracing::error!("could not claim recording stop job: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let session =
            match serde_json::from_value::<crate::model::MediaSession>(job.payload.clone()) {
                Ok(session) => session,
                Err(error) => {
                    let _ = state
                        .store
                        .fail_job(&job, &format!("invalid recording stop: {error}"), 60)
                        .await;
                    continue;
                }
            };
        if let Err(error) = state.store.refresh().await {
            let _ = state
                .store
                .fail_job(
                    &job,
                    &format!("could not refresh recording state: {error}"),
                    5,
                )
                .await;
            continue;
        }
        match state.store.renew_job(&job, 60).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => continue,
        }
        if !crate::recorder::stop_for_session(&state, &session).await {
            let _ = state
                .store
                .fail_job(&job, "could not stop or finalize recording", 5)
                .await;
            continue;
        }
        api::transcribe_minutes_recordings(&state, &session.room_id, &session.meeting_no).await;
        if let Err(error) = state.store.complete_job(&job).await {
            tracing::error!("could not complete recording stop job: {error}");
        }
    }
}

pub(crate) async fn process_transcription(state: &AppState, job: Job) {
    let Some(room_id) = job.payload["roomId"].as_str() else {
        let _ = state.store.fail_job(&job, "missing roomId", 60).await;
        return;
    };
    let Some(meeting_no) = job.payload["meetingNo"].as_str() else {
        let _ = state.store.fail_job(&job, "missing meetingNo", 60).await;
        return;
    };
    let model_id = job.payload["modelId"].as_str();
    // Transcription can run far longer than the 60s claim lease. Renew it in
    // the background so another worker cannot re-claim the job and duplicate
    // the work (per-chunk checkpoints bound, but do not eliminate, such waste).
    let renewer = spawn_lease_renewer(state, &job, 60, Duration::from_secs(30));
    let result = async {
        let record = state
            .store
            .record_by_meeting_no(meeting_no)
            .await
            .map_err(|error| error.to_string())?;
        let selected = api::record_ai(state, &record, "transcription", model_id)
            .await
            .map_err(|response| format!("model selection failed: {}", response.status()))?;
        let mut worker_state = state.clone();
        worker_state.ai = selected;
        crate::transcription::transcribe_recordings_with_job(&worker_state, &record, &job.id)
            .await
            .map(|(transcript, segments)| (worker_state, record, transcript, segments))
    }
    .await;
    renewer.abort();

    match result {
        Ok((worker_state, _record, transcript, segments)) => {
            match state.store.renew_job(&job, 60).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::error!("could not renew transcription job: {error}");
                    return;
                }
            }
            match worker_state
                .store
                .update_audio_transcription(
                    room_id,
                    meeting_no,
                    "completed",
                    Some(transcript),
                    None,
                    Some(segments),
                )
                .await
            {
                Ok(()) => {
                    api::cleanup_transcription_audio(&worker_state, meeting_no).await;
                    if let Err(error) = state.store.complete_job(&job).await {
                        tracing::error!("could not complete transcription job: {error}");
                    }
                }
                Err(error) => {
                    tracing::error!("could not save post-meeting transcript: {error}");
                    let _ = state
                        .store
                        .fail_job(&job, "could not save transcript", 5)
                        .await;
                }
            }
        }
        Err(message) => {
            tracing::error!(job_id = %job.id, "post-meeting audio transcription failed: {message}");
            match state.store.renew_job(&job, 60).await {
                Ok(true) => {
                    let _ = state
                        .store
                        .update_audio_transcription(
                            room_id,
                            meeting_no,
                            "failed",
                            None,
                            Some(message.clone()),
                            None,
                        )
                        .await;
                }
                Ok(false) => {}
                Err(error) => tracing::error!("could not renew failed transcription job: {error}"),
            }
            // fail_job is gated on owner+epoch+status='running', so it is a no-op
            // once another worker has taken over; otherwise it schedules a retry.
            let _ = state.store.fail_job(&job, &message, 15).await;
        }
    }
}

/// Renew `job`'s lease in the background until the returned handle is aborted.
/// Long-running jobs (audio transcription, artifact generation) outlive their
/// short claim lease, so without renewal another worker can re-claim the same
/// job and duplicate the work.
fn spawn_lease_renewer(
    state: &AppState,
    job: &Job,
    ttl_seconds: i64,
    every: Duration,
) -> tokio::task::JoinHandle<()> {
    let store = state.store.clone();
    let job = job.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(every);
        interval.tick().await; // the first tick fires immediately; consume it
        loop {
            interval.tick().await;
            match store.renew_job(&job, ttl_seconds).await {
                Ok(true) => {}
                _ => break,
            }
        }
    })
}
