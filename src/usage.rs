//! Per-meeting usage reporting. Collection failure never interrupts a meeting.
use crate::api::{AppState, UserId};
use axum::{
    extract::{Extension, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, time::Duration};
use woom_usage::{Context, Journal, MeetingUsage, Page};

/// Correlation metadata is normalized inside `Meter::begin` so a stray
/// character can never silently drop a paid attempt.
pub fn context(meeting: &str, participant: &str, purpose: &str) -> Context {
    Context {
        resource_id: meeting.into(),
        participant_id: participant.into(),
        purpose: purpose.into(),
        operation_id: uuid::Uuid::new_v4().to_string(),
    }
}
/// Persist server-authorized session attribution before the meeting can end.
/// Live777 exposes session IDs in its usage feed but deliberately does not
/// accept application-supplied attribution metadata.
pub(crate) async fn remember_media_session(
    journal: &Journal,
    path: &str,
    meeting: &str,
    participant: &str,
    purpose: &str,
) -> Result<(), String> {
    let session_id = media_session_id(path).ok_or("invalid Live777 session path")?;
    let mut attribution = context(meeting, participant, purpose);
    attribution.operation_id = format!("live777:{session_id}");
    woom_usage::sanitize(&mut attribution);
    attribution.validate().map_err(|error| error.to_string())?;
    journal
        .set_state(
            &format!("media-session:{session_id}"),
            &serde_json::to_string(&attribution).map_err(|error| error.to_string())?,
        )
        .await
        .map_err(|error| error.to_string())
}
/// Ask liveman for TURN credentials scoped to a server-derived meeting context.
/// liveman persists that attribution before the credentials leave the service,
/// so subsequent per-allocation TURN records carry the meetingNo resource id.
/// A failure keeps the upstream's unscoped ICE servers and permanently marks
/// this meeting's TURN totals as incomplete.
pub(crate) async fn mark_turn_attribution_failed(
    s: &AppState,
    meeting: &str,
) -> Result<(), String> {
    s.usage
        .set_state(&format!("turn-attribution:{meeting}"), "failed")
        .await
        .map_err(|error| error.to_string())
}

pub(crate) async fn scoped_turn_links(
    s: &AppState,
    meeting: &str,
    participant: &str,
    purpose: &str,
) -> Option<Vec<String>> {
    let provider_id = s.cfg.turn_provider_id.as_deref()?;
    let result = async {
        let response = s
            .http
            .post(format!(
                "{}/api/usage/turn/credentials",
                s.cfg.live777_url.trim_end_matches('/')
            ))
            .bearer_auth(&s.cfg.live777_token)
            .timeout(FETCH_TIMEOUT)
            .json(&serde_json::json!({
                "context": context(meeting, participant, purpose),
                "providerId": provider_id,
            }))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            tracing::warn!(status = %response.status(), "scoped TURN credentials unavailable");
            return None;
        }
        let body: serde_json::Value = response.json().await.ok()?;
        let links = woom_usage::ice_server_links(&body["iceServers"]);
        (!links.is_empty()).then_some(links)
    }
    .await;
    if result.is_none() {
        if let Err(error) = mark_turn_attribution_failed(s, meeting).await {
            tracing::warn!(%error, "could not persist TURN attribution failure");
        }
    }
    result
}

fn media_session_id(path: &str) -> Option<&str> {
    let path = path.split('?').next()?;
    let resource = path.strip_prefix("/session/")?;
    let mut parts = resource.split('/');
    let first = parts.next()?;
    let second = parts.next();
    if let Some(id) = second {
        // Live777 returns `/session/{stream}/{session}`. Deeper paths are
        // session subresources and must not be attributed as another session.
        if id.is_empty() || parts.next().is_some() {
            return None;
        }
        Some(id)
    } else {
        // Keep compatibility with nodes that return `/session/{id}`.
        (!first.is_empty()).then_some(first)
    }
}
async fn attribute_media_records(
    journal: &Journal,
    records: &mut [woom_usage::Record],
) -> Result<Vec<(String, String)>, String> {
    let mappings = journal
        .states("media-session:")
        .await
        .map_err(|error| error.to_string())?;
    let mappings: HashMap<_, _> = mappings
        .into_iter()
        .filter_map(|(key, value)| {
            let id = key.strip_prefix("media-session:")?;
            if value.is_empty() {
                return None;
            }
            serde_json::from_str::<Context>(&value)
                .ok()
                .map(|context| (id.to_string(), context))
        })
        .collect();
    let mut completed = Vec::new();
    for record in records.iter_mut().filter(|r| r.category == "media") {
        let Some(context) = mappings.get(&record.session_id) else {
            continue;
        };
        if record.context.resource_id.is_empty() {
            record.context = context.clone();
        }
        if record.status != "active" {
            // Clear participant metadata after the final cumulative sample is
            // committed. The empty marker prevents a replay from reviving it.
            completed.push((
                format!("media-session:{}", record.session_id),
                String::new(),
            ));
        }
    }
    Ok(completed)
}
pub fn spawn(s: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if s.is_draining() {
                break;
            }
            if s.store.is_shared() {
                let lease = match s
                    .store
                    .acquire_lease("usage:collector", &s.instance_id, 120)
                    .await
                {
                    Ok(Some(lease)) => lease,
                    Ok(None) => continue,
                    Err(_) => continue,
                };
                sync(&s).await;
                let _ = s.store.release_lease(&lease).await;
            } else {
                sync(&s).await;
            }
        }
    })
}
/// A hung usage source must not stall the collector loop, so every page fetch
/// is bounded even when the HTTP client has its own timeout.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Why a source produced no data. "Not configured" and "broken" must not look
/// alike: an operator who never enabled metering needs a different message from
/// one whose credential expired or whose upstream is down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum SourceReason {
    Disabled,
    Unauthorized,
    Incomplete,
    Stale,
    Failed,
}
async fn fetch_page<F, Fut>(fetch: &mut F, cursor: u64) -> Result<Page, SourceReason>
where
    F: FnMut(u64) -> Fut + Send,
    Fut: std::future::Future<Output = Result<Page, SourceReason>> + Send,
{
    tokio::time::timeout(FETCH_TIMEOUT, fetch(cursor))
        .await
        .map_err(|_| SourceReason::Failed)?
}
async fn import<F, Fut>(db: &Journal, source: &str, mut fetch: F) -> Result<(), SourceReason>
where
    F: FnMut(u64) -> Fut + Send,
    Fut: std::future::Future<Output = Result<Page, SourceReason>> + Send,
{
    let key = format!("source:{source}");
    let old = db
        .states(&key)
        .await
        .map_err(|_| SourceReason::Failed)?
        .into_iter()
        .find(|(k, _)| k == &key)
        .map(|(_, v)| v);
    let (mut identity, mut cursor) = old
        .as_deref()
        .and_then(|s| s.split_once(':'))
        .map(|(id, c)| (id.to_string(), c.parse().unwrap_or(0)))
        .unwrap_or_default();
    let mut warnings = false;
    for _ in 0..16 {
        let mut page = fetch_page(&mut fetch, cursor).await?;
        if identity.is_empty() {
            // First run: adopt the upstream identity instead of refetching.
            identity = page.journal_id.clone();
        } else if page.journal_id != identity {
            // The upstream journal was replaced: replay it from the beginning.
            page = fetch_page(&mut fetch, 0).await?;
            identity = page.journal_id.clone();
        }
        warnings |= !page.warnings.is_empty();
        let mut state = vec![(key.clone(), format!("{}:{}", identity, page.cursor))];
        if source == "media" {
            state.extend(
                attribute_media_records(db, &mut page.records)
                    .await
                    .map_err(|_| SourceReason::Failed)?,
            );
        }
        db.import_with_state(page.records, None, state)
            .await
            .map_err(|_| SourceReason::Failed)?;
        cursor = page.cursor;
        if !page.has_more {
            break;
        }
    }
    if warnings {
        return Err(SourceReason::Incomplete);
    }
    Ok(())
}
async fn media_page(s: &AppState, cursor: u64) -> Result<Page, SourceReason> {
    let response = s
        .http
        .get(format!(
            "{}/api/usage?cursor={cursor}",
            s.cfg.live777_url.trim_end_matches('/')
        ))
        .bearer_auth(&s.cfg.live777_token)
        .timeout(FETCH_TIMEOUT)
        .send()
        .await
        .map_err(|_| SourceReason::Failed)?;
    let status = response.status();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(SourceReason::Unauthorized);
    }
    if status == StatusCode::NOT_FOUND {
        // The upstream node/liveman has no usage API enabled.
        return Err(SourceReason::Disabled);
    }
    response
        .error_for_status()
        .map_err(|_| SourceReason::Failed)?
        .json::<Page>()
        .await
        .map_err(|_| SourceReason::Failed)
}
/// The AI service answers `disabled` when its journal is off and `unauthorized`
/// when the shared token is wrong; keep both distinct from a real failure.
async fn ai_page(ai: &woom_ai::Client, cursor: u64) -> Result<Page, SourceReason> {
    ai.usage_page(cursor)
        .await
        .map_err(|message| match message.as_str() {
            "disabled" => SourceReason::Disabled,
            "unauthorized" => SourceReason::Unauthorized,
            _ => SourceReason::Failed,
        })
}
pub(crate) async fn sync(s: &AppState) {
    let media_state = s.clone();
    let ai_state = s.ai.clone();
    // Sources are independent, so collect them concurrently: a slow one keeps
    // its own deadline instead of delaying the other.
    let (media, ai) = tokio::join!(
        import(&s.usage, "media", move |cursor| {
            let s = media_state.clone();
            async move { media_page(&s, cursor).await }
        }),
        import(&s.usage, "ai", move |cursor| {
            let ai = ai_state.clone();
            async move { ai_page(&ai, cursor).await }
        }),
    );
    for (source, result) in [("media", media), ("ai", ai)] {
        if let Err(reason) = &result {
            tracing::debug!(source, ?reason, "usage collection incomplete");
        }
        let status = SourceStatus {
            available: result.is_ok(),
            reason: result.err(),
            checked_at_ms: woom_usage::now_ms(),
        };
        let _ = s
            .usage
            .set_state(
                &format!("health:{source}"),
                &serde_json::to_string(&status).unwrap_or_default(),
            )
            .await;
    }
}
#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SourceStatus {
    available: bool,
    /// `None` only when the last collection succeeded.
    reason: Option<SourceReason>,
    checked_at_ms: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    #[serde(flatten)]
    usage: MeetingUsage,
    sources: std::collections::BTreeMap<String, SourceStatus>,
    /// Bounded reads must never be presented as exact totals.
    records_truncated: bool,
    turn_attribution_incomplete: bool,
}
/// Exact aggregation needs every record, but a single meeting's journal is
/// one row per attempt rather than one row per checkpoint. Bound it anyway so
/// a pathological meeting cannot exhaust the API replica.
const MAX_MEETING_RECORDS: usize = 50_000;
async fn report(s: &AppState, meeting: &str) -> Response {
    let (records, records_truncated) =
        match s.usage.records(meeting.into(), MAX_MEETING_RECORDS).await {
            Ok(result) => result,
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
    let mut sources = std::collections::BTreeMap::new();
    if let Ok(states) = s.usage.states("health:").await {
        for (k, v) in states {
            if let Ok(mut status) = serde_json::from_str::<SourceStatus>(&v) {
                if woom_usage::now_ms().saturating_sub(status.checked_at_ms) > 30_000 {
                    status.available = false;
                    status.reason = Some(SourceReason::Stale);
                }
                sources.insert(k.trim_start_matches("health:").into(), status);
            }
        }
    }
    let attribution_key = format!("turn-attribution:{meeting}");
    let turn_attribution_incomplete = match s.usage.states(&attribution_key).await {
        Ok(states) => states
            .into_iter()
            .any(|(key, value)| key == attribution_key && value == "failed"),
        Err(_) => true,
    };
    Json(Report {
        usage: MeetingUsage::from_records(meeting.into(), records),
        sources,
        records_truncated,
        turn_attribution_incomplete,
    })
    .into_response()
}
pub async fn meeting_usage(
    State(s): State<AppState>,
    Path((room, meeting)): Path<(String, String)>,
    Extension(user): Extension<UserId>,
) -> Response {
    let Some(state) = s.store.room_state(&room).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if state.room.owner != user.0 {
        return StatusCode::FORBIDDEN.into_response();
    }
    let active = state
        .meeting
        .as_ref()
        .is_some_and(|m| m.meeting_no == meeting);
    if !active
        && s.store
            .record_for_minutes(&room, &meeting, &user.0)
            .await
            .is_err()
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    report(&s, &meeting).await
}
pub async fn admin_usage(State(s): State<AppState>, Path(no): Path<String>) -> Response {
    if !s.store.meeting_exists(&no).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    report(&s, &no).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnAttributionRequest {
    meeting_no: String,
}

pub async fn caption_turn_attribution(
    State(s): State<AppState>,
    Path(room): Path<String>,
    headers: HeaderMap,
    Json(request): Json<TurnAttributionRequest>,
) -> Response {
    if let Some(response) = crate::api::caption_token_error(&s, &headers) {
        return response;
    }
    let Some((meeting, _)) = s.store.keyword_context(&room).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if meeting.meeting_no != request.meeting_no {
        return StatusCode::NOT_FOUND.into_response();
    }
    match mark_turn_attribution_failed(&s, &meeting.meeting_no).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    fn page(journal: &str, cursor: u64, has_more: bool, warnings: &[&str]) -> Page {
        Page {
            journal_id: journal.into(),
            cursor,
            has_more,
            warnings: warnings.iter().map(|warning| warning.to_string()).collect(),
            ..Default::default()
        }
    }
    #[test]
    fn media_session_id_extracts_only_session_resource_paths() {
        assert_eq!(media_session_id("/session/abc123"), Some("abc123"));
        assert_eq!(media_session_id("/session/abc123?token=x"), Some("abc123"));
        assert_eq!(
            media_session_id("/session/camera/abc123?resource=whip"),
            Some("abc123")
        );
        assert_eq!(media_session_id("/whip/abc123"), None);
        assert_eq!(media_session_id("/session/"), None);
        assert_eq!(media_session_id("/session/camera/session-1/layer"), None);
    }
    #[tokio::test]
    async fn media_usage_is_attributed_from_server_session_mapping() {
        let journal = Journal::open(":memory:").unwrap();
        remember_media_session(
            &journal,
            "/session/session-1",
            "meeting-1",
            "user-1",
            "camera",
        )
        .await
        .unwrap();
        let mut records = vec![woom_usage::Record {
            id: "node:boot:session-1".into(),
            revision: 1,
            session_id: "session-1".into(),
            category: "media".into(),
            status: "active".into(),
            ..Default::default()
        }];
        let state = attribute_media_records(&journal, &mut records)
            .await
            .unwrap();
        assert_eq!(records[0].context.resource_id, "meeting-1");
        assert_eq!(records[0].context.participant_id, "user-1");
        assert_eq!(records[0].context.purpose, "camera");
        assert!(state.is_empty());

        records[0].status = "closed".into();
        let state = attribute_media_records(&journal, &mut records)
            .await
            .unwrap();
        assert_eq!(state, [("media-session:session-1".into(), String::new())]);
        journal
            .import_with_state(records, None, state)
            .await
            .unwrap();
        let mappings = journal.states("media-session:").await.unwrap();
        assert_eq!(
            mappings,
            [("media-session:session-1".into(), String::new())]
        );
    }
    #[tokio::test]
    async fn import_advances_the_cursor_and_restarts_when_the_journal_changes() {
        let db = Journal::open(":memory:").unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        import(&db, "media", move |cursor| {
            seen.lock().unwrap().push(cursor);
            async move { Ok::<Page, SourceReason>(page("journal-a", cursor + 10, cursor == 0, &[])) }
        })
        .await
        .unwrap();
        assert_eq!(*calls.lock().unwrap(), vec![0, 10]);

        calls.lock().unwrap().clear();
        let seen = calls.clone();
        import(&db, "media", move |cursor| {
            seen.lock().unwrap().push(cursor);
            async move { Ok::<Page, SourceReason>(page("journal-b", 5, false, &[])) }
        })
        .await
        .unwrap();
        // Resumed at the stored cursor (20); the replaced upstream journal then
        // replays from the beginning instead of skipping older records.
        assert_eq!(*calls.lock().unwrap(), vec![20, 0]);
    }
    #[tokio::test]
    async fn import_separates_incomplete_and_unreachable_sources() {
        let db = Journal::open(":memory:").unwrap();
        let incomplete = import(&db, "media", |_| async {
            Ok::<Page, SourceReason>(page("journal", 1, false, &["nodes_collection_incomplete"]))
        })
        .await;
        assert_eq!(incomplete, Err(SourceReason::Incomplete));
        let denied = import(&db, "ai", |_| async {
            Err::<Page, SourceReason>(SourceReason::Unauthorized)
        })
        .await;
        assert_eq!(denied, Err(SourceReason::Unauthorized));
    }
}
