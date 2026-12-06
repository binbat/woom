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
async fn import<F, Fut>(db: &Journal, source: &str, mut fetch: F) -> Result<(), String>
where
    F: FnMut(u64) -> Fut + Send,
    Fut: std::future::Future<Output = Result<Page, String>> + Send,
{
    let key = format!("source:{source}");
    let old = db
        .states(&key)
        .await
        .map_err(|_| "usage database unavailable")?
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
        let mut page = fetch(cursor).await?;
        if page.journal_id != identity {
            page = fetch(0).await?;
            identity = page.journal_id.clone();
        }
        warnings |= !page.warnings.is_empty();
        db.import_with_state(
            page.records,
            None,
            vec![(key.clone(), format!("{}:{}", identity, page.cursor))],
        )
        .await
        .map_err(|_| "usage database unavailable")?;
        cursor = page.cursor;
        if !page.has_more {
            break;
        }
    }
    if warnings {
        return Err("upstream collection incomplete".into());
    }
    Ok(())
}
pub(crate) async fn sync(s: &AppState) {
    let media_state = s.clone();
    let media = import(&s.usage, "media", move |cursor| {
        let s = media_state.clone();
        async move {
            let response = s
                .http
                .get(format!(
                    "{}/api/usage?cursor={cursor}",
                    s.cfg.live777_url.trim_end_matches('/')
                ))
                .bearer_auth(&s.cfg.live777_token)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(|_| "media usage unavailable")?;
            response
                .error_for_status()
                .map_err(|_| "media usage unavailable")?
                .json::<Page>()
                .await
                .map_err(|_| "invalid media usage response".into())
        }
    })
    .await;
    let ai_state = s.ai.clone();
    let ai = import(&s.usage, "ai", move |cursor| {
        let ai = ai_state.clone();
        async move { ai.usage_page(cursor).await }
    })
    .await;
    for (source, result) in [("media", media), ("ai", ai)] {
        let status = SourceStatus {
            available: result.is_ok(),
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
#[serde(rename_all = "camelCase")]
struct SourceStatus {
    available: bool,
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
