//! Cost reporting only. Collection failure never interrupts a meeting.
use crate::api::{AppState, UserId};
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use woom_usage::{Context, Journal, Page, Summary};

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
pub fn spawn(s: AppState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            sync(&s).await;
        }
    });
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
        db.import_with_state(
            page.records,
            None,
            vec![(key.clone(), format!("{}:{}", identity, page.cursor))],
        )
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
/// The AI gateway answers `disabled` when its journal is off and `unauthorized`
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
    summary: Summary,
    sources: std::collections::BTreeMap<String, SourceStatus>,
}
async fn report(s: &AppState, meeting: &str) -> Response {
    let mut cursor = 0;
    let mut records = Vec::new();
    loop {
        let page = match s.usage.page(cursor, Some(meeting.into()), 1000).await {
            Ok(p) => p,
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
        cursor = page.cursor;
        records.extend(page.records);
        if !page.has_more {
            break;
        }
    }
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
    Json(Report {
        summary: Summary::from_records(records),
        sources,
    })
    .into_response()
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageQuery {
    meeting_no: Option<String>,
}
pub async fn meeting_usage(
    State(s): State<AppState>,
    Path(room): Path<String>,
    Extension(user): Extension<UserId>,
    Query(q): Query<UsageQuery>,
) -> Response {
    let Some(state) = s.store.room_state(&room).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if state.room.owner != user.0 {
        return StatusCode::FORBIDDEN.into_response();
    }
    let meeting = match q.meeting_no {
        Some(no) => {
            let active = state.meeting.as_ref().is_some_and(|m| m.meeting_no == no);
            if !active
                && s.store
                    .record_for_minutes(&room, &no, &user.0)
                    .await
                    .is_err()
            {
                return StatusCode::NOT_FOUND.into_response();
            }
            no
        }
        None => match state.meeting {
            Some(m) => m.meeting_no,
            None => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    report(&s, &meeting).await
}
pub async fn admin_usage(State(s): State<AppState>, Path(no): Path<String>) -> Response {
    if s.store.record_by_meeting_no(&no).await.is_err() {
        return StatusCode::NOT_FOUND.into_response();
    }
    report(&s, &no).await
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
