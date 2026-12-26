//! woom-caption-worker: realtime caption pipelines for WOOM meetings.
//!
//! Polls WOOM's `GET /caption/streams` for participants currently publishing
//! audio, keeps one caption pipeline per speaker (see [`speaker`]), and
//! reconciles the running set with the polled state on every tick. WOOM
//! outages degrade to a warning and a retry on the next poll; pipelines of
//! vanished speakers are stopped gracefully.

mod speaker;
mod speech;
mod stt;
mod vad;
mod whep;
mod woom;

use std::collections::{HashMap, HashSet};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::PgPool;
use sqlx_core::{query::query, row::Row};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::stt::{SttConnector, WsSttConnector};
use crate::woom::{RoomSpeakers, SpeakerInfo, WoomClient};

/// Grace period for a stopped pipeline before its task is aborted.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(18);
/// Minimum accepted length for the shared caption bearer token.
const MIN_CAPTION_TOKEN_LEN: usize = 16;

/// Bot configuration from environment variables. Secrets are never logged.
pub struct Config {
    /// WOOM base URL, e.g. `http://localhost:4000`.
    pub woom_url: String,
    /// Bearer token for WOOM's caption endpoints (required).
    pub caption_token: String,
    /// Live777 base URL, e.g. `http://localhost:7777`.
    pub live777_url: String,
    /// Optional static bearer token for Live777's WHIP/WHEP endpoints.
    pub live777_token: Option<String>,
    pub ai_gateway_url: String,
    pub ai_gateway_token: String,
    pub database_url: String,
    pub max_streams: usize,
    /// How often to poll `GET /caption/streams`.
    pub poll_interval: Duration,
    /// Minimum interval between partial-caption posts per speaker.
    pub caption_min_interval: Duration,
    /// Local speech detection and idle-session suppression.
    pub vad: vad::VadConfig,
}

impl Config {
    fn from_env() -> Result<Self> {
        let caption_token = std::env::var("CAPTION_TOKEN")
            .context("CAPTION_TOKEN is required: it must match the WOOM server's CAPTION_TOKEN")?;
        anyhow::ensure!(
            caption_token.len() >= MIN_CAPTION_TOKEN_LEN,
            "CAPTION_TOKEN is too short ({} bytes; need at least {MIN_CAPTION_TOKEN_LEN})",
            caption_token.len()
        );
        let ai_gateway_token =
            std::env::var("WOOM_AI_GATEWAY_TOKEN").context("WOOM_AI_GATEWAY_TOKEN is required")?;
        anyhow::ensure!(
            ai_gateway_token.len() >= 32,
            "WOOM_AI_GATEWAY_TOKEN is too short"
        );
        let database_url = std::env::var("DATABASE_URL")
            .context("DATABASE_URL is required for caption stream ownership")?;
        Ok(Self {
            woom_url: env_or("WOOM_URL", "http://localhost:4000"),
            caption_token,
            live777_url: std::env::var("LIVEMAN_URL")
                .unwrap_or_else(|_| env_or("LIVE777_URL", "http://localhost:7777")),
            live777_token: std::env::var("LIVEMAN_TOKEN")
                .or_else(|_| std::env::var("LIVE777_TOKEN"))
                .ok()
                .filter(|token| !token.is_empty()),
            ai_gateway_url: env_or("WOOM_AI_GATEWAY_URL", "http://localhost:6005"),
            ai_gateway_token,
            database_url,
            max_streams: parse_env_u64("CAPTION_MAX_STREAMS", 128)? as usize,
            poll_interval: Duration::from_secs(parse_env_u64("POLL_INTERVAL_SECS", 3)?),
            caption_min_interval: Duration::from_millis(parse_env_u64(
                "CAPTION_MIN_INTERVAL_MS",
                300,
            )?),
            vad: vad::VadConfig::from_env()?,
        })
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn parse_env_u64(key: &str, default: u64) -> Result<u64> {
    match std::env::var(key) {
        Ok(value) => value
            .parse::<u64>()
            .with_context(|| format!("{key} must be a non-negative integer, got {value:?}")),
        Err(_) => Ok(default),
    }
}

/// Identifies one speaker pipeline: one publishing stream in one room.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CaptionStreamKey {
    pub room_id: String,
    pub meeting_no: String,
    pub user_id: String,
    pub stream_id: String,
}

#[derive(Clone)]
struct CaptionLease {
    resource: String,
    owner: String,
    epoch: i64,
}

struct CaptionTask {
    cancel: CancellationToken,
    join: JoinHandle<()>,
    lease: CaptionLease,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("woom_caption_worker=info")),
        )
        .init();

    let cfg = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(error) => {
            error!("invalid configuration: {error:#}");
            return ExitCode::from(2);
        }
    };
    info!(
        woom_url = %cfg.woom_url,
        live777_url = %cfg.live777_url,
        ai_gateway_url = %cfg.ai_gateway_url,
        poll_interval = ?cfg.poll_interval,
        caption_min_interval = ?cfg.caption_min_interval,
        vad_enabled = cfg.vad.enabled,
        vad_silence_ms = cfg.vad.silence.as_millis(),
        "woom-caption-worker starting"
    );
    match supervise(Arc::new(cfg)).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!("fatal error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn lease_resource(key: &CaptionStreamKey) -> String {
    format!(
        "caption:{}:{}:{}:{}",
        key.room_id, key.meeting_no, key.user_id, key.stream_id
    )
}

async fn acquire_caption_lease(
    pool: &PgPool,
    key: &CaptionStreamKey,
    owner: &str,
) -> Result<Option<CaptionLease>> {
    let resource = lease_resource(key);
    let row = query(
        "INSERT INTO woom_leases (resource, owner, epoch, expires_at)
         VALUES ($1, $2, 1, now() + INTERVAL '15 seconds')
         ON CONFLICT (resource) DO UPDATE SET
            owner = EXCLUDED.owner,
            epoch = CASE WHEN woom_leases.owner = EXCLUDED.owner
                THEN woom_leases.epoch ELSE woom_leases.epoch + 1 END,
            expires_at = EXCLUDED.expires_at,
            updated_at = now()
         WHERE NOT woom_leases.draining
           AND (woom_leases.owner = EXCLUDED.owner OR woom_leases.expires_at <= now())
         RETURNING resource, owner, epoch",
    )
    .bind(resource)
    .bind(owner)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| CaptionLease {
        resource: row.get("resource"),
        owner: row.get("owner"),
        epoch: row.get("epoch"),
    }))
}

async fn release_caption_lease(pool: &PgPool, lease: &CaptionLease) {
    if let Err(error) = query(
        "UPDATE woom_leases SET owner = '', expires_at = now(), draining = FALSE, updated_at = now()
         WHERE resource = $1 AND owner = $2 AND epoch = $3",
    )
    .bind(&lease.resource)
    .bind(&lease.owner)
    .bind(lease.epoch)
    .execute(pool)
    .await
    {
        warn!(%error, "could not release caption lease");
    }
}

async fn connect_caption_pool(database_url: &str) -> Result<PgPool> {
    let pool = sqlx::PgPoolOptions::new()
        .max_connections(8)
        .connect(database_url)
        .await?;
    query(
        "CREATE TABLE IF NOT EXISTS woom_leases (
            resource TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            epoch BIGINT NOT NULL,
            expires_at TIMESTAMPTZ NOT NULL,
            draining BOOLEAN NOT NULL DEFAULT FALSE,
            updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
        )",
    )
    .execute(&pool)
    .await?;
    Ok(pool)
}

async fn supervise(cfg: Arc<Config>) -> Result<()> {
    let pool = connect_caption_pool(&cfg.database_url).await?;
    let owner =
        std::env::var("WOOM_INSTANCE_ID").unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
    let woom = WoomClient::new(&cfg.woom_url, &cfg.caption_token)?;
    let stt_url = format!(
        "{}/v1/asr",
        cfg.ai_gateway_url
            .trim_end_matches('/')
            .replace("http://", "ws://")
            .replace("https://", "wss://")
    );

    let mut running: HashMap<CaptionStreamKey, CaptionTask> = HashMap::new();
    let mut poll = tokio::time::interval(cfg.poll_interval);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            _ = poll.tick() => {}
            _ = &mut shutdown => {
                info!("shutdown signal received");
                break;
            }
        }

        // Reap pipelines that exited on their own (e.g. WHEP session ended);
        // the diff below respawns them if the speaker is still listed.
        let finished: Vec<CaptionStreamKey> = running
            .iter()
            .filter(|(_, task)| task.join.is_finished())
            .map(|(key, _)| key.clone())
            .collect();
        for key in finished {
            if let Some(task) = running.remove(&key) {
                release_caption_lease(&pool, &task.lease).await;
                if !task.cancel.is_cancelled() {
                    warn!(
                        room_id = %key.room_id,
                        user_id = %key.user_id,
                        stream_id = %key.stream_id,
                        "speaker pipeline exited unexpectedly; will respawn if still listed"
                    );
                }
            }
        }

        let rooms = match woom.caption_streams().await {
            Ok(rooms) => rooms,
            Err(error) => {
                warn!("polling WOOM caption streams failed; retrying next tick: {error:#}");
                continue;
            }
        };
        let desired = desired_speakers(rooms);
        let running_keys: HashSet<CaptionStreamKey> = running.keys().cloned().collect();
        for key in &running_keys {
            match acquire_caption_lease(&pool, key, &owner).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    if let Some(task) = running.remove(key) {
                        warn!(room_id = %key.room_id, stream_id = %key.stream_id, "caption lease lost; stopping pipeline");
                        task.cancel.cancel();
                        spawn_reaper(key.clone(), task.join, task.lease, pool.clone());
                    }
                }
                Err(error) => warn!(%error, "could not renew caption lease"),
            }
        }
        let running_keys: HashSet<CaptionStreamKey> = running.keys().cloned().collect();
        let diff = diff_speakers(&running_keys, &desired);

        for key in &diff.stop {
            if let Some(task) = running.remove(key) {
                info!(room_id = %key.room_id, user_id = %key.user_id, stream_id = %key.stream_id, "stopping caption pipeline");
                task.cancel.cancel();
                spawn_reaper(key.clone(), task.join, task.lease, pool.clone());
            }
        }
        for (key, info) in diff.spawn {
            if running.len() >= cfg.max_streams {
                continue;
            }
            let lease = match acquire_caption_lease(&pool, &key, &owner).await {
                Ok(Some(lease)) => lease,
                Ok(None) => continue,
                Err(error) => {
                    warn!(%error, "could not acquire caption lease");
                    continue;
                }
            };
            info!(room_id = %key.room_id, user_id = %key.user_id, stream_id = %key.stream_id, name = %info.name, "starting caption pipeline");
            let cancel = CancellationToken::new();
            let mut url = reqwest::Url::parse(&stt_url)?;
            url.query_pairs_mut()
                .append_pair("roomId", &key.room_id)
                .append_pair("meetingNo", &info.meeting_no)
                .append_pair("userId", &key.user_id);
            let stt: Arc<dyn SttConnector> =
                Arc::new(WsSttConnector::new(url.as_str(), &cfg.ai_gateway_token));
            let join = tokio::spawn(speaker::run(
                cfg.clone(),
                key.clone(),
                info.name,
                woom.clone(),
                stt.clone(),
                cancel.clone(),
            ));
            running.insert(
                key,
                CaptionTask {
                    cancel,
                    join,
                    lease,
                },
            );
        }
    }

    // Graceful shutdown: cancel everything, then wait briefly per task.
    let tasks: Vec<CaptionTask> = running.drain().map(|(_, task)| task).collect();
    for task in &tasks {
        task.cancel.cancel();
    }
    for task in tasks {
        let CaptionTask {
            mut join, lease, ..
        } = task;
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut join)
            .await
            .is_err()
        {
            join.abort();
        }
        release_caption_lease(&pool, &lease).await;
    }
    Ok(())
}

/// Await a stopped pipeline's task; abort it if it misses the grace period.
fn spawn_reaper(
    key: CaptionStreamKey,
    mut join: JoinHandle<()>,
    lease: CaptionLease,
    pool: PgPool,
) {
    tokio::spawn(async move {
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut join)
            .await
            .is_err()
        {
            warn!(
                room_id = %key.room_id,
                user_id = %key.user_id,
                stream_id = %key.stream_id,
                "pipeline did not stop in time; aborting"
            );
            join.abort();
        }
        release_caption_lease(&pool, &lease).await;
    });
}

/// Flatten the polled room list into the desired speaker set.
fn desired_speakers(rooms: Vec<RoomSpeakers>) -> HashMap<CaptionStreamKey, SpeakerInfo> {
    let mut desired = HashMap::new();
    for room in rooms {
        for mut speaker in room.speakers {
            speaker.meeting_no = room.meeting_no.clone();
            let stream_id = if speaker.stream_id.is_empty() {
                speaker.user_id.clone()
            } else {
                speaker.stream_id.clone()
            };
            desired.insert(
                CaptionStreamKey {
                    room_id: room.room_id.clone(),
                    meeting_no: room.meeting_no.clone(),
                    user_id: speaker.user_id.clone(),
                    stream_id,
                },
                speaker,
            );
        }
    }
    desired
}

/// The reconciliation plan between running pipelines and the polled state:
/// speakers to start (desired but not running) and to stop (running but no
/// longer desired). Output is sorted for deterministic behavior.
pub struct Diff {
    pub spawn: Vec<(CaptionStreamKey, SpeakerInfo)>,
    pub stop: Vec<CaptionStreamKey>,
}

pub fn diff_speakers(
    running: &HashSet<CaptionStreamKey>,
    desired: &HashMap<CaptionStreamKey, SpeakerInfo>,
) -> Diff {
    let mut spawn: Vec<(CaptionStreamKey, SpeakerInfo)> = desired
        .iter()
        .filter(|(key, _)| !running.contains(*key))
        .map(|(key, info)| (key.clone(), info.clone()))
        .collect();
    spawn.sort_by(|a, b| a.0.cmp(&b.0));
    let mut stop: Vec<CaptionStreamKey> = running
        .iter()
        .filter(|key| !desired.contains_key(*key))
        .cloned()
        .collect();
    stop.sort();
    Diff { spawn, stop }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    result = tokio::signal::ctrl_c() => {
                        if let Err(error) = result {
                            warn!("failed to listen for SIGINT: {error}");
                        }
                    }
                    _ = term.recv() => {}
                }
            }
            Err(error) => {
                warn!("failed to listen for SIGTERM, falling back to SIGINT only: {error}");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(room: &str, user: &str) -> CaptionStreamKey {
        CaptionStreamKey {
            room_id: room.to_string(),
            meeting_no: String::new(),
            user_id: user.to_string(),
            stream_id: user.to_string(),
        }
    }

    fn info(user: &str) -> SpeakerInfo {
        SpeakerInfo {
            meeting_no: String::new(),
            user_id: user.to_string(),
            stream_id: String::new(),
            name: format!("user-{user}"),
        }
    }

    #[test]
    fn diff_spawns_all_when_nothing_runs() {
        let running = HashSet::new();
        let desired = HashMap::from([(key("r1", "u1"), info("u1")), (key("r1", "u2"), info("u2"))]);
        let diff = diff_speakers(&running, &desired);
        assert_eq!(
            diff.spawn,
            vec![(key("r1", "u1"), info("u1")), (key("r1", "u2"), info("u2"))]
        );
        assert!(diff.stop.is_empty());
    }

    #[test]
    fn diff_stops_vanished_and_keeps_running() {
        let running = HashSet::from([key("r1", "u1"), key("r1", "u2")]);
        let desired = HashMap::from([(key("r1", "u1"), info("u1"))]);
        let diff = diff_speakers(&running, &desired);
        assert!(diff.spawn.is_empty());
        assert_eq!(diff.stop, vec![key("r1", "u2")]);
    }

    #[test]
    fn diff_handles_simultaneous_churn() {
        let running = HashSet::from([key("r1", "u1"), key("r2", "u2")]);
        let desired = HashMap::from([(key("r2", "u2"), info("u2")), (key("r2", "u3"), info("u3"))]);
        let diff = diff_speakers(&running, &desired);
        assert_eq!(diff.spawn, vec![(key("r2", "u3"), info("u3"))]);
        assert_eq!(diff.stop, vec![key("r1", "u1")]);
    }

    #[test]
    fn diff_is_empty_when_state_matches() {
        let running = HashSet::from([key("r1", "u1")]);
        let desired = HashMap::from([(key("r1", "u1"), info("u1"))]);
        let diff = diff_speakers(&running, &desired);
        assert!(diff.spawn.is_empty());
        assert!(diff.stop.is_empty());
    }

    #[test]
    fn meeting_turnover_restarts_the_same_speaker_with_new_hints() {
        let mut old = key("r1", "u1");
        old.meeting_no = "old".into();
        let desired = desired_speakers(vec![RoomSpeakers {
            room_id: "r1".into(),
            meeting_no: "new".into(),
            speakers: vec![info("u1")],
            translation_languages: vec![],
        }]);
        let diff = diff_speakers(&HashSet::from([old.clone()]), &desired);
        assert_eq!(diff.stop, vec![old]);
        assert_eq!(diff.spawn.len(), 1);
        assert_eq!(diff.spawn[0].0.meeting_no, "new");
        assert_eq!(diff.spawn[0].1.meeting_no, "new");
    }

    #[test]
    fn diff_treats_same_user_in_different_rooms_as_distinct() {
        let running = HashSet::from([key("r1", "u1")]);
        let desired = HashMap::from([(key("r2", "u1"), info("u1"))]);
        let diff = diff_speakers(&running, &desired);
        assert_eq!(diff.spawn, vec![(key("r2", "u1"), info("u1"))]);
        assert_eq!(diff.stop, vec![key("r1", "u1")]);
    }

    #[test]
    fn diff_is_sorted_for_determinism() {
        let running = HashSet::new();
        let desired = HashMap::from([
            (key("r9", "u9"), info("u9")),
            (key("r1", "u1"), info("u1")),
            (key("r1", "u0"), info("u0")),
        ]);
        let diff = diff_speakers(&running, &desired);
        let spawned: Vec<&CaptionStreamKey> = diff.spawn.iter().map(|(key, _)| key).collect();
        let mut sorted = spawned.clone();
        sorted.sort();
        assert_eq!(spawned, sorted);
    }

    #[test]
    fn desired_speakers_treats_multiple_streams_of_same_user_as_distinct() {
        let rooms = vec![RoomSpeakers {
            meeting_no: "m1".to_string(),
            room_id: "r1".to_string(),
            speakers: vec![
                SpeakerInfo {
                    meeting_no: String::new(),
                    user_id: "u1".to_string(),
                    stream_id: "s1".to_string(),
                    name: "Alice Tab 1".to_string(),
                },
                SpeakerInfo {
                    meeting_no: String::new(),
                    user_id: "u1".to_string(),
                    stream_id: "s2".to_string(),
                    name: "Alice Tab 2".to_string(),
                },
            ],
            translation_languages: vec![],
        }];
        let desired = desired_speakers(rooms);
        assert_eq!(desired.len(), 2);
        let keys: HashSet<_> = desired.keys().map(|k| k.stream_id.as_str()).collect();
        assert_eq!(keys, HashSet::from(["s1", "s2"]));
    }

    #[test]
    fn desired_speakers_flattens_rooms() {
        let rooms = vec![
            RoomSpeakers {
                meeting_no: String::new(),
                room_id: "r1".to_string(),
                speakers: vec![info("u1"), info("u2")],
                translation_languages: vec![],
            },
            RoomSpeakers {
                meeting_no: String::new(),
                room_id: "r2".to_string(),
                speakers: vec![],
                translation_languages: vec![],
            },
        ];
        let desired = desired_speakers(rooms);
        assert_eq!(desired.len(), 2);
        assert!(desired.contains_key(&key("r1", "u1")));
        assert!(desired.contains_key(&key("r1", "u2")));
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn caption_stream_has_only_one_active_owner() {
        let url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
        let pool = connect_caption_pool(&url).await.unwrap();
        let key = CaptionStreamKey {
            room_id: "room".into(),
            meeting_no: uuid::Uuid::new_v4().to_string(),
            user_id: "user".into(),
            stream_id: "stream".into(),
        };
        let first = acquire_caption_lease(&pool, &key, "worker-a")
            .await
            .unwrap()
            .unwrap();
        assert!(acquire_caption_lease(&pool, &key, "worker-b")
            .await
            .unwrap()
            .is_none());
        release_caption_lease(&pool, &first).await;
        let second = acquire_caption_lease(&pool, &key, "worker-b")
            .await
            .unwrap()
            .unwrap();
        assert!(second.epoch > first.epoch);
        release_caption_lease(&pool, &second).await;
    }
}
