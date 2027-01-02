use std::collections::HashMap;
use std::fmt;
#[cfg(test)]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx_core::{query::query, row::Row};
use tokio::sync::RwLock;

use crate::events::{MeetingLifecycle, RoomEvent, Snapshot, SNAPSHOT_MESSAGE_LIMIT};
use crate::helper;
#[cfg(test)]
use crate::model::RecordingKind;
use crate::model::{
    migrate_legacy, screen_stream_id, Caption, CaptionRoom, CaptionSpeaker, MediaSession, Meeting,
    Message, Participant, ParticipantStream, Presence, Record, RecordingInfo, RecordingMode, Role,
    Room, StreamKind,
};

fn at_transition(existing: Option<i64>, on: bool, now: i64) -> i64 {
    if !on {
        return 0;
    }
    existing.filter(|stamp| *stamp > 0).unwrap_or(now)
}

pub const PRESENCE_TTL_SECS: u64 = 45;
pub const PARTICIPANT_TTL_SECS: u64 = 24 * 60 * 60;
pub const MAX_MESSAGES_PER_MEETING: usize = 500;
pub const MAX_CAPTIONS_PER_MEETING: usize = 2000;
const DATA_VERSION: u32 = 5;
const ROOM_ID_ATTEMPTS: usize = 16;

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_secs() as i64
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_millis() as i64
}

#[derive(Debug)]
pub enum StoreError {
    NotFound,
    NoMeeting,
    NotParticipant,
    Forbidden,
    Invalid(&'static str),
    Conflict(&'static str),
    InvalidData(String),
    RoomIdExhausted,
    Io(std::io::Error),
    Json(serde_json::Error),
    Database(sqlx_core::Error),
    Task(tokio::task::JoinError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "room not found"),
            Self::NoMeeting => write!(f, "no ongoing meeting"),
            Self::NotParticipant => write!(f, "not an active participant"),
            Self::Forbidden => write!(f, "forbidden"),
            Self::Conflict(message) => write!(f, "{message}"),
            Self::Invalid(message) => write!(f, "{message}"),
            Self::InvalidData(message) => write!(f, "invalid data file: {message}"),
            Self::RoomIdExhausted => write!(f, "could not allocate a unique room id"),
            Self::Io(error) => write!(f, "storage I/O error: {error}"),
            Self::Json(error) => write!(f, "storage JSON error: {error}"),
            Self::Database(error) => write!(f, "database error: {error}"),
            Self::Task(error) => write!(f, "storage task error: {error}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<sqlx_core::Error> for StoreError {
    fn from(error: sqlx_core::Error) -> Self {
        Self::Database(error)
    }
}

impl From<tokio::task::JoinError> for StoreError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Task(error)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Data {
    version: u32,
    rooms: HashMap<String, Room>,
    meetings: HashMap<String, Meeting>,
    current: HashMap<String, String>,
    participants: HashMap<String, Vec<Participant>>,
    messages: HashMap<String, Vec<Message>>,
    /// Final caption segments per ongoing meeting, moved into the `Record`
    /// when the meeting ends. Added in data version 2.
    captions: HashMap<String, Vec<Caption>>,
    /// Recording entries per ongoing meeting, moved into the `Record` when
    /// the meeting ends. Added after version 3 with a serde default, so old
    /// files load without a migration.
    recordings: HashMap<String, Vec<RecordingInfo>>,
    records: Vec<Record>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            version: DATA_VERSION,
            rooms: HashMap::new(),
            meetings: HashMap::new(),
            current: HashMap::new(),
            participants: HashMap::new(),
            messages: HashMap::new(),
            captions: HashMap::new(),
            recordings: HashMap::new(),
            records: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TimedPresence {
    value: Presence,
    updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TimedCaptionTranslation {
    language: String,
    updated_at: i64,
}

#[derive(Clone, Debug, Default)]
struct Inner {
    data: Data,
    presence: HashMap<String, HashMap<String, TimedPresence>>,
    /// Per-participant live caption translation preference, keyed by meeting
    /// number and user id. This is runtime state and is not persisted.
    caption_translations: HashMap<String, HashMap<String, TimedCaptionTranslation>>,
    last_seen: HashMap<(String, String), i64>,
    stream_last_seen: HashMap<(String, String), i64>,
    revisions: HashMap<String, u64>,
    media_sessions: HashMap<String, MediaSession>,
    pending_media_revocations: HashMap<String, MediaSession>,
    room_nodes: HashMap<String, String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StoredInner {
    data: Data,
    presence: HashMap<String, HashMap<String, TimedPresence>>,
    caption_translations: HashMap<String, HashMap<String, TimedCaptionTranslation>>,
    last_seen: Vec<(String, String, i64)>,
    stream_last_seen: Vec<(String, String, i64)>,
    revisions: HashMap<String, u64>,
    media_sessions: HashMap<String, MediaSession>,
    pending_media_revocations: HashMap<String, MediaSession>,
    room_nodes: HashMap<String, String>,
}

impl Default for StoredInner {
    fn default() -> Self {
        Inner::default().into()
    }
}

impl From<Inner> for StoredInner {
    fn from(inner: Inner) -> Self {
        Self {
            data: inner.data,
            presence: inner.presence,
            caption_translations: inner.caption_translations,
            last_seen: inner
                .last_seen
                .into_iter()
                .map(|((meeting, user), seen)| (meeting, user, seen))
                .collect(),
            stream_last_seen: inner
                .stream_last_seen
                .into_iter()
                .map(|((meeting, stream), seen)| (meeting, stream, seen))
                .collect(),
            revisions: inner.revisions,
            media_sessions: inner.media_sessions,
            pending_media_revocations: inner.pending_media_revocations,
            room_nodes: inner.room_nodes,
        }
    }
}

impl From<StoredInner> for Inner {
    fn from(stored: StoredInner) -> Self {
        Self {
            data: stored.data,
            presence: stored.presence,
            caption_translations: stored.caption_translations,
            last_seen: stored
                .last_seen
                .into_iter()
                .map(|(meeting, user, seen)| ((meeting, user), seen))
                .collect(),
            stream_last_seen: stored
                .stream_last_seen
                .into_iter()
                .map(|(meeting, stream, seen)| ((meeting, stream), seen))
                .collect(),
            revisions: stored.revisions,
            media_sessions: stored.media_sessions,
            pending_media_revocations: stored.pending_media_revocations,
            room_nodes: stored.room_nodes,
        }
    }
}

impl Inner {
    fn next_revision(&mut self, room_id: &str) -> u64 {
        let revision = self.revisions.entry(room_id.to_string()).or_default();
        *revision += 1;
        *revision
    }

    fn active_participant(&self, meeting_no: &str, user_id: &str) -> Option<&Participant> {
        self.data
            .participants
            .get(meeting_no)?
            .iter()
            .find(|participant| participant.user_id == user_id && participant.leave_at.is_none())
    }

    fn active_in_room(&self, room_id: &str, user_id: &str) -> bool {
        self.data
            .current
            .get(room_id)
            .is_some_and(|meeting_no| self.active_participant(meeting_no, user_id).is_some())
    }

    #[allow(clippy::too_many_arguments)]
    fn checked_caption(
        &self,
        room_id: &str,
        user_id: &str,
        segment_id: Option<String>,
        text: String,
        translations: HashMap<String, String>,
        is_final: bool,
        started_at_ms: Option<i64>,
    ) -> Result<(String, Caption), StoreError> {
        if !self.data.rooms.contains_key(room_id) {
            return Err(StoreError::NotFound);
        }
        let meeting_no = self
            .data
            .current
            .get(room_id)
            .cloned()
            .ok_or(StoreError::NoMeeting)?;
        let participant = self
            .active_participant(&meeting_no, user_id)
            .ok_or(StoreError::NotParticipant)?
            .clone();
        let caption = Caption {
            id: segment_id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            user_id: user_id.to_string(),
            name: participant.name,
            text,
            translation_ts: translations
                .keys()
                .map(|lang| (lang.clone(), now_secs()))
                .collect(),
            translations,
            started_at_ms,
            is_final,
            ts: now_secs(),
        };
        Ok((meeting_no, caption))
    }

    fn presence_for(&self, meeting_no: &str, now: i64) -> HashMap<String, Presence> {
        self.presence
            .get(meeting_no)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|(_, presence)| now - presence.updated_at < PRESENCE_TTL_SECS as i64)
                    .map(|(user_id, presence)| (user_id.clone(), presence.value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn room_state_at(&self, room_id: &str, now: i64) -> Option<RoomState> {
        let room = self.data.rooms.get(room_id)?.clone();
        let meeting = self
            .data
            .current
            .get(room_id)
            .and_then(|meeting_no| self.data.meetings.get(meeting_no))
            .cloned();
        let (streams, participants) = match &meeting {
            Some(meeting) => (
                self.presence_for(&meeting.meeting_no, now),
                self.data
                    .participants
                    .get(&meeting.meeting_no)
                    .cloned()
                    .unwrap_or_default(),
            ),
            None => (HashMap::new(), Vec::new()),
        };
        Some(RoomState {
            room,
            meeting,
            participants,
            streams,
        })
    }

    fn snapshot_at(&self, room_id: &str, revision: u64) -> Result<Snapshot, StoreError> {
        let state = self
            .room_state_at(room_id, now_secs())
            .ok_or(StoreError::NotFound)?;
        let messages = state
            .meeting
            .as_ref()
            .and_then(|meeting| self.data.messages.get(&meeting.meeting_no))
            .map(|messages| {
                messages
                    .iter()
                    .rev()
                    .take(SNAPSHOT_MESSAGE_LIMIT)
                    .rev()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        Ok(Snapshot {
            ai: state
                .meeting
                .as_ref()
                .map(|m| m.ai.clone())
                .unwrap_or_default(),
            ai_version: state.meeting.as_ref().map_or(0, |m| m.ai_version),
            kind: "snapshot".into(),
            revision,
            meeting_no: state
                .meeting
                .as_ref()
                .map(|meeting| meeting.meeting_no.clone()),
            streams: state.streams,
            presenter: state.room.presenter,
            locked: state.room.locked,
            participants: state.participants,
            messages,
            mute_all_at: state.room.mute_all_at,
            recording_at: state
                .meeting
                .as_ref()
                .and_then(|meeting| meeting.recording_at),
            audio_recording_at: state
                .meeting
                .as_ref()
                .and_then(|meeting| meeting.audio_recording_at),
            minutes_recording_at: state
                .meeting
                .and_then(|meeting| meeting.minutes_recording_at),
        })
    }

    fn end_meeting(
        &mut self,
        room_id: &str,
        meeting_no: &str,
        finished_at: i64,
    ) -> Option<MeetingLifecycle> {
        let meeting = self.data.meetings.get_mut(meeting_no)?;
        if meeting.duration_secs.is_some() {
            return None;
        }
        let duration_secs = finished_at.saturating_sub(meeting.started_at).max(0);
        meeting.duration_secs = Some(duration_secs);
        if self.data.current.get(room_id) == Some(&meeting_no.to_string()) {
            self.data.current.remove(room_id);
        }
        if let Some(participants) = self.data.participants.get_mut(meeting_no) {
            for participant in participants {
                if participant.leave_at.is_none() {
                    participant.leave_at = Some(finished_at);
                }
                for stream in participant.streams.drain(..) {
                    self.stream_last_seen
                        .remove(&(meeting_no.to_string(), stream.id));
                }
                self.last_seen
                    .remove(&(meeting_no.to_string(), participant.user_id.clone()));
            }
        }
        self.presence.remove(meeting_no);
        self.caption_translations.remove(meeting_no);
        let captions = self.data.captions.remove(meeting_no).unwrap_or_default();
        let mut recordings = self.data.recordings.remove(meeting_no).unwrap_or_default();
        for entry in &mut recordings {
            // Live777 finalizes the files asynchronously; the store only
            // tracks the meeting-side lifecycle, so open entries close with
            // the meeting.
            if entry.duration_secs.is_none() {
                entry.duration_secs = Some(finished_at.saturating_sub(entry.started_at).max(0));
            }
        }
        let meeting = self
            .data
            .meetings
            .get(meeting_no)
            .cloned()
            .expect("meeting exists");
        let lifecycle = MeetingLifecycle::ended(&meeting);
        if self
            .data
            .records
            .iter()
            .any(|record| record.meeting_no == meeting_no)
        {
            return Some(lifecycle);
        }
        let record = Record {
            ai: meeting.ai.clone(),
            ai_version: meeting.ai_version,
            ai_history: meeting.ai_history.clone(),
            meeting_no: meeting.meeting_no.clone(),
            room_id: room_id.to_string(),
            started_at: meeting.started_at,
            duration_secs,
            max_concurrent: meeting.max_concurrent,
            participants: self
                .data
                .participants
                .get(meeting_no)
                .cloned()
                .unwrap_or_default(),
            messages: self
                .data
                .messages
                .get(meeting_no)
                .cloned()
                .unwrap_or_default(),
            captions,
            recordings,
            transcription_audio_deleted_at: None,
            minutes: String::new(),
            polished_transcript: String::new(),
            audio_transcript: String::new(),
            audio_transcript_segments: Vec::new(),
            asr_keywords: meeting.merged_asr_keywords(),
            transcript_revision: 0,
            audio_transcription_status: "idle".to_string(),
            audio_transcription_error: String::new(),
        };
        self.data.records.push(record);
        Some(lifecycle)
    }
}

#[derive(Clone, Debug)]
pub struct RoomState {
    pub room: Room,
    pub meeting: Option<Meeting>,
    pub participants: Vec<Participant>,
    pub streams: HashMap<String, Presence>,
}

#[derive(Clone, Debug, Default)]
pub struct RoomPatch {
    pub topic: Option<String>,
    pub password: Option<String>,
    pub locked: Option<bool>,
    pub presenter: Option<String>,
}

#[derive(Clone, Debug)]
pub struct JoinResult {
    pub meeting_no: String,
    pub user_id: String,
    pub stream_id: String,
    pub role: Role,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct ScreenStreamResult {
    pub meeting_no: String,
    pub stream_id: String,
}

/// A generated artifact cached on an archived `Record`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordArtifact {
    Minutes,
    PolishedTranscript,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaGrant {
    pub room_id: String,
    pub meeting_no: String,
}

#[derive(Debug)]
pub struct Command<T> {
    pub value: T,
    pub event: Option<RoomEvent>,
}

enum JoinMode {
    Current,
    New,
    Existing(String),
}

enum Change {
    None,
    Persist,
    Runtime,
    Snapshot(String),
    MeetingSnapshot(String, MeetingLifecycle),
    Message(String, Message),
    Caption(String, Caption),
}

pub struct Store {
    inner: RwLock<Inner>,
    #[cfg(test)]
    data_file: Option<PathBuf>,
    pub(crate) postgres: Option<PgPool>,
    state_version: AtomicU64,
}

impl Store {
    pub fn memory() -> Self {
        Self {
            inner: RwLock::new(Inner::default()),
            #[cfg(test)]
            data_file: None,
            postgres: None,
            state_version: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if path == Path::new(":memory:") {
            return Ok(Self::memory());
        }

        let mut data = match tokio::fs::read(path).await {
            Ok(bytes) => {
                let mut value = serde_json::from_slice::<serde_json::Value>(&bytes)?;
                migrate_legacy(&mut value);
                serde_json::from_value::<Data>(value)?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(error) => return Err(error.into()),
        };
        if data.version != DATA_VERSION {
            match data.version {
                // Older data files predate some of the archived caption and
                // AI artifact fields; serde defaults fill them on load.
                1..=4 => data.version = DATA_VERSION,
                version => {
                    return Err(StoreError::InvalidData(format!(
                        "unsupported version {version}, expected {DATA_VERSION}"
                    )))
                }
            }
        }
        for record in &mut data.records {
            match record.audio_transcription_status.as_str() {
                "processing" => {
                    record.audio_transcription_status = "interrupted".to_string();
                    record.audio_transcription_error =
                        "Transcription stopped when the server restarted. Retry to continue."
                            .into();
                }
                "" => record.audio_transcription_status = "idle".to_string(),
                _ => {}
            }
        }
        for (room_id, meeting_no) in &data.current {
            let meeting = data
                .meetings
                .get(meeting_no)
                .ok_or_else(|| StoreError::InvalidData(format!("missing meeting {meeting_no}")))?;
            if meeting.room_id != *room_id
                || meeting.duration_secs.is_some()
                || !data.rooms.contains_key(room_id)
            {
                return Err(StoreError::InvalidData(format!(
                    "invalid current meeting {meeting_no} for room {room_id}"
                )));
            }
        }

        let now = now_secs();
        let mut inner = Inner {
            data,
            ..Inner::default()
        };
        let active_meetings: Vec<String> = inner.data.current.values().cloned().collect();
        for meeting_no in active_meetings {
            if let Some(participants) = inner.data.participants.get_mut(&meeting_no) {
                for participant in participants
                    .iter_mut()
                    .filter(|participant| participant.leave_at.is_none())
                {
                    if participant.streams.is_empty() {
                        participant
                            .streams
                            .push(ParticipantStream::camera(participant.user_id.clone()));
                    }
                    inner
                        .last_seen
                        .insert((meeting_no.clone(), participant.user_id.clone()), now);
                    for stream in &participant.streams {
                        inner
                            .stream_last_seen
                            .insert((meeting_no.clone(), stream.id.clone()), now);
                    }
                }
            }
        }
        Ok(Self {
            inner: RwLock::new(inner),
            #[cfg(test)]
            data_file: Some(path.to_path_buf()),
            postgres: None,
            state_version: AtomicU64::new(0),
        })
    }

    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let pool = sqlx::PgPoolOptions::new()
            .max_connections(16)
            .connect(database_url)
            .await?;
        let mut transaction = pool.begin().await?;
        query("SELECT pg_advisory_xact_lock(hashtext('woom-schema-v2'))")
            .execute(&mut *transaction)
            .await?;
        query(
            "CREATE TABLE IF NOT EXISTS woom_state (
                id SMALLINT PRIMARY KEY CHECK (id = 1),
                version BIGINT NOT NULL,
                payload JSONB NOT NULL
            )",
        )
        .execute(&mut *transaction)
        .await?;
        query(
            "CREATE TABLE IF NOT EXISTS woom_outbox (
                sequence BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                room_id TEXT NOT NULL,
                revision BIGINT NOT NULL,
                event JSONB NOT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                UNIQUE (room_id, revision)
            )",
        )
        .execute(&mut *transaction)
        .await?;
        query("CREATE INDEX IF NOT EXISTS woom_outbox_room_idx ON woom_outbox (room_id, revision)")
            .execute(&mut *transaction)
            .await?;
        Self::ensure_execution_schema(&mut transaction).await?;
        let initial = serde_json::to_value(StoredInner::default())?;
        query("INSERT INTO woom_state (id, version, payload) VALUES (1, 1, $1) ON CONFLICT (id) DO NOTHING")
            .bind(initial)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        let store = Self {
            inner: RwLock::new(Inner::default()),
            #[cfg(test)]
            data_file: None,
            postgres: Some(pool),
            state_version: AtomicU64::new(0),
        };
        store.refresh().await?;
        Ok(store)
    }

    pub fn is_shared(&self) -> bool {
        self.postgres.is_some()
    }

    pub async fn refresh(&self) -> Result<(), StoreError> {
        let Some(pool) = &self.postgres else {
            return Ok(());
        };
        // Check the version first and only fetch the (potentially large) payload
        // when it differs from the in-memory state.
        let row = query("SELECT version FROM woom_state WHERE id = 1")
            .fetch_one(pool)
            .await?;
        let version = row.get::<i64, _>("version") as u64;
        if self.state_version.load(Ordering::Acquire) == version {
            return Ok(());
        }
        let row = query("SELECT version, payload FROM woom_state WHERE id = 1")
            .fetch_one(pool)
            .await?;
        let version = row.get::<i64, _>("version") as u64;
        let mut payload = row.get("payload");
        migrate_legacy(&mut payload);
        let stored: StoredInner = serde_json::from_value(payload)?;
        let mut guard = self.inner.write().await;
        // Apply only when the snapshot we read is strictly newer than the
        // in-memory state. A concurrent `postgres_command` may have advanced the
        // in-memory version past `version` while we waited for the write lock;
        // `!=` would then roll the in-memory state back to a stale snapshot.
        // `state_version < version` skips that regression.
        if self.state_version.load(Ordering::Acquire) < version {
            *guard = stored.into();
            self.state_version.store(version, Ordering::Release);
        }
        Ok(())
    }

    pub async fn outbox_latest_sequence(&self) -> Result<i64, StoreError> {
        let Some(pool) = &self.postgres else {
            return Ok(0);
        };
        let row = query("SELECT COALESCE(MAX(sequence), 0) AS sequence FROM woom_outbox")
            .fetch_one(pool)
            .await?;
        Ok(row.get("sequence"))
    }

    pub async fn outbox_after(
        &self,
        sequence: i64,
        limit: i64,
    ) -> Result<Vec<(i64, RoomEvent)>, StoreError> {
        let Some(pool) = &self.postgres else {
            return Ok(Vec::new());
        };
        let rows = query(
            "SELECT sequence, event FROM woom_outbox WHERE sequence > $1 ORDER BY sequence LIMIT $2",
        )
        .bind(sequence)
        .bind(limit.clamp(1, 1000))
        .fetch_all(pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let sequence = row.get("sequence");
                let mut event: RoomEvent = serde_json::from_value(row.get("event"))?;
                event.sequence = Some(sequence);
                Ok((sequence, event))
            })
            .collect()
    }

    async fn persist(&self, data: Data) -> Result<(), StoreError> {
        #[cfg(test)]
        {
            let Some(path) = self.data_file.clone() else {
                return Ok(());
            };
            tokio::task::spawn_blocking(move || write_atomic(&path, &data)).await??;
        }
        #[cfg(not(test))]
        let _ = data;
        Ok(())
    }

    fn apply_change(
        next: &mut Inner,
        change: Change,
    ) -> Result<(Option<RoomEvent>, bool), StoreError> {
        let event = match change {
            Change::None => return Ok((None, false)),
            Change::Persist | Change::Runtime => None,
            Change::Snapshot(room_id) => {
                let revision = next.next_revision(&room_id);
                Some(RoomEvent::snapshot(
                    &room_id,
                    next.snapshot_at(&room_id, revision)?,
                ))
            }
            Change::MeetingSnapshot(room_id, meeting) => {
                let revision = next.next_revision(&room_id);
                Some(
                    RoomEvent::snapshot(&room_id, next.snapshot_at(&room_id, revision)?)
                        .with_meeting(Some(meeting)),
                )
            }
            Change::Message(room_id, message) => {
                let revision = next.next_revision(&room_id);
                Some(RoomEvent::message(&room_id, revision, message))
            }
            Change::Caption(room_id, caption) => {
                let revision = next.next_revision(&room_id);
                Some(RoomEvent::caption(&room_id, revision, caption))
            }
        };
        Ok((event, true))
    }

    async fn postgres_command<T, F>(&self, command: F) -> Result<T, StoreError>
    where
        F: FnOnce(&mut Inner) -> Result<(T, Vec<RoomEvent>, bool), StoreError>,
    {
        let pool = self.postgres.as_ref().expect("postgres backend").clone();
        let mut guard = self.inner.write().await;
        let mut transaction = pool.begin().await?;
        let row = query("SELECT version, payload FROM woom_state WHERE id = 1 FOR UPDATE")
            .fetch_one(&mut *transaction)
            .await?;
        let mut payload = row.get("payload");
        migrate_legacy(&mut payload);
        let stored: StoredInner = serde_json::from_value(payload)?;
        let mut next = Inner::from(stored);
        let (value, events, changed) = command(&mut next)?;
        if !changed {
            transaction.rollback().await?;
            return Ok(value);
        }
        let payload = serde_json::to_value(StoredInner::from(next.clone()))?;
        let row = query(
            "UPDATE woom_state SET version = version + 1, payload = $1 WHERE id = 1 RETURNING version",
        )
        .bind(payload)
        .fetch_one(&mut *transaction)
        .await?;
        let version = row.get::<i64, _>("version") as u64;
        for event in &events {
            query("INSERT INTO woom_outbox (room_id, revision, event) VALUES ($1, $2, $3)")
                .bind(&event.room_id)
                .bind(event.revision as i64)
                .bind(serde_json::to_value(event)?)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        *guard = next;
        self.state_version.store(version, Ordering::Release);
        Ok(value)
    }

    async fn persistent_command<T, F>(&self, command: F) -> Result<Command<T>, StoreError>
    where
        F: FnOnce(&mut Inner) -> Result<(T, Change), StoreError>,
    {
        if self.postgres.is_some() {
            return self
                .postgres_command(move |next| {
                    let (value, change) = command(next)?;
                    let (event, changed) = Self::apply_change(next, change)?;
                    Ok((
                        Command {
                            value,
                            event: event.clone(),
                        },
                        event.into_iter().collect(),
                        changed,
                    ))
                })
                .await;
        }
        let mut guard = self.inner.write().await;
        let mut next = guard.clone();
        let (value, change) = command(&mut next)?;
        let (event, changed) = Self::apply_change(&mut next, change)?;
        if !changed {
            return Ok(Command { value, event: None });
        }
        self.persist(next.data.clone()).await?;
        *guard = next;
        Ok(Command { value, event })
    }

    pub async fn media_session(&self, path: &str) -> Option<MediaSession> {
        self.inner.read().await.media_sessions.get(path).cloned()
    }

    pub async fn media_sessions(&self) -> Vec<MediaSession> {
        self.inner
            .read()
            .await
            .media_sessions
            .values()
            .cloned()
            .collect()
    }

    pub async fn media_session_entries(&self) -> Vec<(String, MediaSession)> {
        self.inner
            .read()
            .await
            .media_sessions
            .iter()
            .map(|(path, session)| (path.clone(), session.clone()))
            .collect()
    }

    pub async fn room_has_media_sessions(&self, room_id: &str) -> bool {
        self.inner
            .read()
            .await
            .media_sessions
            .values()
            .any(|session| session.room_id == room_id)
    }

    pub async fn register_media_session(
        &self,
        path: String,
        session: MediaSession,
    ) -> Result<Vec<MediaSession>, StoreError> {
        self.persistent_command(move |inner| {
            let mut replaced = Vec::new();
            inner.media_sessions.retain(|existing_path, existing| {
                let replace = *existing_path != path
                    && existing.room_id == session.room_id
                    && existing.user_id == session.user_id
                    && existing.stream_id == session.stream_id
                    && existing.owner_stream_id == session.owner_stream_id
                    && existing.kind == session.kind;
                if replace {
                    replaced.push(existing.clone());
                }
                !replace
            });
            inner.pending_media_revocations.remove(&session.resource);
            inner.media_sessions.insert(path, session);
            Ok((replaced, Change::Runtime))
        })
        .await
        .map(|command| command.value)
    }

    pub async fn remove_media_session(&self, path: &str, expected: &MediaSession) {
        let _ = self
            .persistent_command(|inner| {
                if inner.media_sessions.get(path) == Some(expected) {
                    inner.media_sessions.remove(path);
                }
                Ok(((), Change::Runtime))
            })
            .await;
    }

    pub async fn delete_media_sessions(
        &self,
        user_id: &str,
        stream_id: &str,
        kind: &str,
        owner_stream_id: &str,
    ) {
        let _ = self
            .persistent_command(|inner| {
                inner.media_sessions.retain(|_, session| {
                    session.user_id != user_id
                        || session.stream_id != stream_id
                        || session.kind != kind
                        || (!owner_stream_id.is_empty()
                            && session.owner_stream_id != owner_stream_id)
                });
                Ok(((), Change::Runtime))
            })
            .await;
    }

    pub async fn take_media_sessions(
        &self,
        room_id: &str,
        user_id: Option<&str>,
        owner_stream_id: Option<&str>,
    ) -> Result<Vec<MediaSession>, StoreError> {
        self.persistent_command(move |inner| {
            let mut removed = Vec::new();
            inner.media_sessions.retain(|_, session| {
                let matches = session.room_id == room_id
                    && user_id.is_none_or(|id| id == session.user_id)
                    && owner_stream_id.is_none_or(|id| id == session.owner_stream_id);
                if matches {
                    removed.push(session.clone());
                }
                !matches
            });
            Ok((removed, Change::Runtime))
        })
        .await
        .map(|command| command.value)
    }

    pub async fn pending_media_revocations(&self) -> Vec<MediaSession> {
        self.inner
            .read()
            .await
            .pending_media_revocations
            .values()
            .cloned()
            .collect()
    }

    pub async fn queue_media_revocation(&self, session: MediaSession) {
        let _ = self
            .persistent_command(move |inner| {
                inner
                    .pending_media_revocations
                    .insert(session.resource.clone(), session);
                Ok(((), Change::Runtime))
            })
            .await;
    }

    pub async fn complete_media_revocation(&self, session: &MediaSession) {
        let _ = self
            .persistent_command(move |inner| {
                if inner.pending_media_revocations.get(&session.resource) == Some(session) {
                    inner.pending_media_revocations.remove(&session.resource);
                }
                Ok(((), Change::Runtime))
            })
            .await;
    }

    pub async fn room_nodes(&self) -> HashMap<String, String> {
        self.inner.read().await.room_nodes.clone()
    }

    pub async fn publisher_loads(&self) -> HashMap<String, usize> {
        let inner = self.inner.read().await;
        let mut loads = HashMap::new();
        for (room_id, alias) in &inner.room_nodes {
            let count = inner
                .media_sessions
                .values()
                .filter(|session| session.kind == "whip" && session.room_id == *room_id)
                .map(|session| &session.stream_id)
                .collect::<std::collections::HashSet<_>>()
                .len();
            *loads.entry(alias.clone()).or_insert(0) += count;
        }
        loads
    }

    pub async fn assign_room_node(
        &self,
        room_id: &str,
        expected: Option<String>,
        alias: String,
    ) -> Result<Option<String>, StoreError> {
        self.persistent_command(move |inner| {
            let current = inner.room_nodes.get(room_id).cloned();
            if current != expected {
                return Ok((current, Change::None));
            }
            if current.as_deref() == Some(alias.as_str()) {
                return Ok((current, Change::None));
            }
            inner.room_nodes.insert(room_id.to_string(), alias);
            Ok((inner.room_nodes.get(room_id).cloned(), Change::Runtime))
        })
        .await
        .map(|command| command.value)
    }

    pub async fn release_room_node(&self, room_id: &str, expected: Option<&str>) {
        let _ = self
            .persistent_command(move |inner| {
                if expected.is_none_or(|alias| {
                    inner
                        .room_nodes
                        .get(room_id)
                        .is_some_and(|node| node == alias)
                }) {
                    inner.room_nodes.remove(room_id);
                }
                Ok(((), Change::Runtime))
            })
            .await;
    }

    async fn insert_room(&self, room: Room) -> Result<bool, StoreError> {
        let command = self
            .persistent_command(move |inner| {
                if inner.data.rooms.contains_key(&room.room_id) {
                    return Ok((false, Change::None));
                }
                inner.data.rooms.insert(room.room_id.clone(), room.clone());
                Ok((true, Change::Persist))
            })
            .await?;
        Ok(command.value)
    }

    #[cfg(test)]
    pub async fn create_room(&self, owner: &str) -> Result<Room, StoreError> {
        self.create_room_with_ai(owner, Default::default()).await
    }

    pub async fn create_room_with_ai(
        &self,
        owner: &str,
        ai: woom_ai::Selection,
    ) -> Result<Room, StoreError> {
        self.create_room_with_settings(owner, ai, String::new(), String::new())
            .await
    }

    pub async fn create_room_with_settings(
        &self,
        owner: &str,
        ai: woom_ai::Selection,
        topic: String,
        password: String,
    ) -> Result<Room, StoreError> {
        for _ in 0..ROOM_ID_ATTEMPTS {
            let room = Room {
                ai: ai.clone(),
                room_id: helper::add_split_symbol(&helper::gen_number_secret(9)),
                owner: owner.to_string(),
                topic: topic.clone(),
                password: password.clone(),
                created_at: now_secs(),
                ..Room::default()
            };
            let room_id = room.room_id.clone();
            if self.insert_room(room).await? {
                let state = self
                    .room_state(&room_id)
                    .await
                    .ok_or(StoreError::NotFound)?;
                return Ok(state.room);
            }
        }
        Err(StoreError::RoomIdExhausted)
    }

    pub async fn room_state(&self, room_id: &str) -> Option<RoomState> {
        self.inner.read().await.room_state_at(room_id, now_secs())
    }

    pub async fn meeting_room_id(&self, meeting_no: &str) -> Option<String> {
        self.inner
            .read()
            .await
            .data
            .meetings
            .get(meeting_no)
            .map(|meeting| meeting.room_id.clone())
    }

    pub async fn snapshot(&self, room_id: &str) -> Result<Snapshot, StoreError> {
        let inner = self.inner.read().await;
        let revision = inner.revisions.get(room_id).copied().unwrap_or_default();
        inner.snapshot_at(room_id, revision)
    }

    pub async fn is_active(&self, room_id: &str, user_id: &str) -> bool {
        self.inner.read().await.active_in_room(room_id, user_id)
    }

    pub async fn require_active(&self, room_id: &str, user_id: &str) -> Result<(), StoreError> {
        let inner = self.inner.read().await;
        if !inner.data.rooms.contains_key(room_id) {
            return Err(StoreError::NotFound);
        }
        if !inner.active_in_room(room_id, user_id) {
            return Err(StoreError::NotParticipant);
        }
        Ok(())
    }

    pub async fn owns_stream(
        &self,
        room_id: &str,
        meeting_no: &str,
        user_id: &str,
        stream_id: &str,
    ) -> bool {
        let inner = self.inner.read().await;
        if inner.data.current.get(room_id).map(String::as_str) != Some(meeting_no) {
            return false;
        }
        inner
            .active_participant(meeting_no, user_id)
            .is_some_and(|participant| participant.streams.iter().any(|s| s.id == stream_id))
    }

    pub async fn whip_authorization(&self, user_id: &str, stream_id: &str) -> Option<MediaGrant> {
        let inner = self.inner.read().await;
        inner.data.current.iter().find_map(|(room_id, meeting_no)| {
            inner
                .active_participant(meeting_no, user_id)
                .is_some_and(|participant| participant.streams.iter().any(|s| s.id == stream_id))
                .then(|| MediaGrant {
                    room_id: room_id.clone(),
                    meeting_no: meeting_no.clone(),
                })
        })
    }

    /// Kind of a registered participant stream. Policy decisions read this
    /// instead of parsing the stream id.
    pub async fn stream_kind(&self, room_id: &str, stream_id: &str) -> Option<StreamKind> {
        let inner = self.inner.read().await;
        let meeting_no = inner.data.current.get(room_id)?;
        inner
            .data
            .participants
            .get(meeting_no)?
            .iter()
            .filter(|participant| participant.leave_at.is_none())
            .flat_map(|participant| participant.streams.iter())
            .find(|stream| stream.id == stream_id)
            .map(|stream| stream.kind)
    }

    pub async fn whep_authorization(&self, user_id: &str, target_id: &str) -> Option<MediaGrant> {
        let inner = self.inner.read().await;
        inner.data.current.iter().find_map(|(room_id, meeting_no)| {
            let caller_active = inner.active_participant(meeting_no, user_id).is_some();
            let target_active =
                inner
                    .data
                    .participants
                    .get(meeting_no)
                    .is_some_and(|participants| {
                        participants.iter().any(|participant| {
                            participant.leave_at.is_none()
                                && participant.streams.iter().any(|s| s.id == target_id)
                        })
                    });
            (caller_active && target_active).then(|| MediaGrant {
                room_id: room_id.clone(),
                meeting_no: meeting_no.clone(),
            })
        })
    }

    /// WHEP grant for a room's `{room_id}-events` cable stream: any active
    /// participant of the room's current meeting may subscribe. The grant
    /// carries the current meeting number, so a meeting turnover invalidates
    /// existing sessions via `take_invalid_media_sessions`.
    pub async fn whep_events_authorization(
        &self,
        user_id: &str,
        stream_id: &str,
    ) -> Option<MediaGrant> {
        let room_id = crate::cable::events_room_id(stream_id)?;
        let inner = self.inner.read().await;
        let meeting_no = inner.data.current.get(room_id)?.clone();
        inner
            .active_participant(&meeting_no, user_id)
            .is_some()
            .then_some(MediaGrant {
                room_id: room_id.to_string(),
                meeting_no,
            })
    }

    pub async fn join(
        &self,
        room_id: &str,
        user_id: &str,
        name: Option<String>,
        password: Option<&str>,
    ) -> Result<Command<JoinResult>, StoreError> {
        self.join_mode(room_id, user_id, name, password, JoinMode::Current)
            .await
    }

    pub async fn start_meeting(
        &self,
        room_id: &str,
        user_id: &str,
        name: Option<String>,
    ) -> Result<Command<JoinResult>, StoreError> {
        self.join_mode(room_id, user_id, name, None, JoinMode::New)
            .await
    }

    pub async fn join_instance(
        &self,
        room_id: &str,
        meeting_no: &str,
        user_id: &str,
        name: Option<String>,
        password: Option<&str>,
    ) -> Result<Command<JoinResult>, StoreError> {
        self.join_mode(
            room_id,
            user_id,
            name,
            password,
            JoinMode::Existing(meeting_no.to_string()),
        )
        .await
    }

    async fn join_mode(
        &self,
        room_id: &str,
        user_id: &str,
        name: Option<String>,
        password: Option<&str>,
        mode: JoinMode,
    ) -> Result<Command<JoinResult>, StoreError> {
        self.persistent_command(|inner| {
            let room = inner
                .data
                .rooms
                .get(room_id)
                .cloned()
                .ok_or(StoreError::NotFound)?;
            let current = inner.data.current.get(room_id).cloned();
            match &mode {
                JoinMode::New if current.is_some() => {
                    return Err(StoreError::Conflict("meeting already active"));
                }
                JoinMode::Existing(expected) if current.as_deref() != Some(expected) => {
                    return Err(StoreError::NoMeeting);
                }
                _ => {}
            }
            let already_active = inner.active_in_room(room_id, user_id);
            let is_owner = room.owner == user_id;
            if !already_active
                && !is_owner
                && (room.locked
                    || (!room.password.is_empty() && password != Some(room.password.as_str())))
            {
                return Err(StoreError::Forbidden);
            }

            let now = now_secs();
            let mut started = None;
            let meeting_no = match current {
                Some(meeting_no) => meeting_no,
                None => {
                    let meeting_no = uuid::Uuid::new_v4().to_string();
                    let meeting = Meeting {
                        ai: room.ai.clone(),
                        ai_version: 1,
                        ai_history: vec![crate::model::AiConfigRevision {
                            version: 1,
                            ai: room.ai.clone(),
                            changed_at_ms: woom_usage::now_ms(),
                        }],
                        meeting_no: meeting_no.clone(),
                        room_id: room_id.to_string(),
                        started_at: now,
                        duration_secs: None,
                        max_concurrent: 0,
                        asr_keywords: Vec::new(),
                        generated_asr_keywords: Vec::new(),
                        recording_at: None,
                        audio_recording_at: None,
                        minutes_recording_at: None,
                    };
                    started = Some(MeetingLifecycle::started(&meeting));
                    inner
                        .data
                        .current
                        .insert(room_id.to_string(), meeting_no.clone());
                    inner.data.meetings.insert(meeting_no.clone(), meeting);
                    meeting_no
                }
            };
            let role = if is_owner { Role::Owner } else { Role::Member };
            let name = name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| user_id.to_string());
            let stream_id = uuid::Uuid::new_v4().to_string();
            let participants = inner
                .data
                .participants
                .entry(meeting_no.clone())
                .or_default();
            if let Some(participant) = participants
                .iter_mut()
                .find(|participant| participant.user_id == user_id)
            {
                participant.leave_at = None;
                participant.name = name.clone();
                participant.role = role.clone();
                if !participant.streams.iter().any(|s| s.id == stream_id) {
                    participant
                        .streams
                        .push(ParticipantStream::camera(stream_id.clone()));
                }
            } else {
                participants.push(Participant {
                    user_id: user_id.to_string(),
                    name: name.clone(),
                    role: role.clone(),
                    join_at: now,
                    leave_at: None,
                    streams: vec![ParticipantStream::camera(stream_id.clone())],
                });
            }
            inner
                .last_seen
                .insert((meeting_no.clone(), user_id.to_string()), now);
            inner
                .stream_last_seen
                .insert((meeting_no.clone(), stream_id.clone()), now);
            let active = participants
                .iter()
                .filter(|participant| participant.leave_at.is_none())
                .count();
            if let Some(meeting) = inner.data.meetings.get_mut(&meeting_no) {
                meeting.max_concurrent = meeting.max_concurrent.max(active);
            }
            let result = JoinResult {
                meeting_no,
                user_id: user_id.to_string(),
                stream_id,
                role,
                name,
            };
            let change = started.map_or_else(
                || Change::Snapshot(room_id.to_string()),
                |meeting| Change::MeetingSnapshot(room_id.to_string(), meeting),
            );
            Ok((result, change))
        })
        .await
    }

    pub async fn register_screen(
        &self,
        room_id: &str,
        user_id: &str,
        primary_stream_id: &str,
    ) -> Result<Command<ScreenStreamResult>, StoreError> {
        self.persistent_command(|inner| {
            let room = inner
                .data
                .rooms
                .get(room_id)
                .cloned()
                .ok_or(StoreError::NotFound)?;
            if !room.presenter.is_empty() && room.presenter != user_id && room.owner != user_id {
                return Err(StoreError::Forbidden);
            }
            let meeting_no = inner
                .data
                .current
                .get(room_id)
                .cloned()
                .ok_or(StoreError::NoMeeting)?;
            let stream_id = screen_stream_id(primary_stream_id);
            let participants = inner
                .data
                .participants
                .get_mut(&meeting_no)
                .ok_or(StoreError::NoMeeting)?;
            let participant = participants
                .iter_mut()
                .find(|participant| {
                    participant.user_id == user_id && participant.leave_at.is_none()
                })
                .ok_or(StoreError::NotParticipant)?;
            match participant
                .streams
                .iter()
                .find(|stream| stream.id == primary_stream_id)
                .map(|stream| stream.kind)
            {
                None => return Err(StoreError::NotParticipant),
                Some(StreamKind::Screen) => {
                    return Err(StoreError::Invalid(
                        "a screen stream cannot own another screen stream",
                    ));
                }
                Some(StreamKind::Camera) => {}
            }
            if !participant.streams.iter().any(|s| s.id == stream_id) {
                participant
                    .streams
                    .push(ParticipantStream::screen(stream_id.clone()));
            }
            let now = now_secs();
            inner
                .last_seen
                .insert((meeting_no.clone(), user_id.to_string()), now);
            inner
                .stream_last_seen
                .insert((meeting_no.clone(), stream_id.clone()), now);
            Ok((
                ScreenStreamResult {
                    meeting_no,
                    stream_id,
                },
                Change::Snapshot(room_id.to_string()),
            ))
        })
        .await
    }

    pub async fn leave(
        &self,
        room_id: &str,
        user_id: &str,
        stream_id: Option<&str>,
    ) -> Result<Command<()>, StoreError> {
        self.persistent_command(|inner| {
            if !inner.data.rooms.contains_key(room_id) {
                return Err(StoreError::NotFound);
            }
            let Some(meeting_no) = inner.data.current.get(room_id).cloned() else {
                return Ok(((), Change::None));
            };
            if inner.active_participant(&meeting_no, user_id).is_none() {
                return Ok(((), Change::None));
            }
            let now = now_secs();
            let stream_id = stream_id.filter(|sid| !sid.is_empty());
            let mut removed_streams = Vec::new();
            let mut participant_left = false;
            if let Some(sid) = stream_id {
                if let Some(participants) = inner.data.participants.get_mut(&meeting_no) {
                    if let Some(participant) = participants
                        .iter_mut()
                        .find(|participant| participant.user_id == user_id)
                    {
                        let before = participant.streams.len();
                        participant.streams.retain(|s| s.id != sid);
                        if participant.streams.len() == before {
                            return Ok(((), Change::None));
                        }
                        removed_streams.push(sid.to_string());
                        if participant.streams.is_empty() {
                            participant.leave_at = Some(now);
                            participant_left = true;
                        }
                    }
                }
            } else if let Some(participants) = inner.data.participants.get_mut(&meeting_no) {
                if let Some(participant) = participants
                    .iter_mut()
                    .find(|participant| participant.user_id == user_id)
                {
                    removed_streams.extend(participant.streams.drain(..).map(|stream| stream.id));
                    participant.leave_at = Some(now);
                    participant_left = true;
                }
            }
            for sid in &removed_streams {
                inner
                    .stream_last_seen
                    .remove(&(meeting_no.clone(), sid.clone()));
                if let Some(presence) = inner.presence.get_mut(&meeting_no) {
                    presence.remove(sid);
                }
            }
            if participant_left {
                inner
                    .last_seen
                    .remove(&(meeting_no.clone(), user_id.to_string()));
                if let Some(presence) = inner.presence.get_mut(&meeting_no) {
                    presence.remove(user_id);
                }
                if let Some(translations) = inner.caption_translations.get_mut(&meeting_no) {
                    translations.remove(user_id);
                }
                let has_active =
                    inner
                        .data
                        .participants
                        .get(&meeting_no)
                        .is_some_and(|participants| {
                            participants
                                .iter()
                                .any(|participant| participant.leave_at.is_none())
                        });
                // Any participant, including the room owner, may leave without
                // ending the meeting; it ends when the last participant leaves.
                let meeting = if has_active {
                    None
                } else {
                    inner.end_meeting(room_id, &meeting_no, now)
                };
                let change = meeting.map_or_else(
                    || Change::Snapshot(room_id.to_string()),
                    |meeting| Change::MeetingSnapshot(room_id.to_string(), meeting),
                );
                return Ok(((), change));
            }
            Ok(((), Change::Snapshot(room_id.to_string())))
        })
        .await
    }

    pub async fn end(&self, room_id: &str, user_id: &str) -> Result<Command<()>, StoreError> {
        self.persistent_command(|inner| {
            let room = inner.data.rooms.get(room_id).ok_or(StoreError::NotFound)?;
            if room.owner != user_id {
                return Err(StoreError::Forbidden);
            }
            let Some(meeting_no) = inner.data.current.get(room_id).cloned() else {
                return Ok(((), Change::None));
            };
            let meeting = inner.end_meeting(room_id, &meeting_no, now_secs());
            let change = meeting.map_or_else(
                || Change::Snapshot(room_id.to_string()),
                |meeting| Change::MeetingSnapshot(room_id.to_string(), meeting),
            );
            Ok(((), change))
        })
        .await
    }

    pub async fn end_instance(&self, meeting_no: &str) -> Result<Command<()>, StoreError> {
        self.persistent_command(|inner| {
            let Some(meeting) = inner.data.meetings.get(meeting_no) else {
                return Err(StoreError::NotFound);
            };
            if meeting.duration_secs.is_some() {
                return Ok(((), Change::None));
            }
            let room_id = meeting.room_id.clone();
            if inner.data.current.get(&room_id).map(String::as_str) != Some(meeting_no) {
                return Err(StoreError::NoMeeting);
            }
            let meeting = inner.end_meeting(&room_id, meeting_no, now_secs());
            let change = meeting.map_or_else(
                || Change::Snapshot(room_id.clone()),
                |meeting| Change::MeetingSnapshot(room_id.clone(), meeting),
            );
            Ok(((), change))
        })
        .await
    }

    pub async fn kick(
        &self,
        room_id: &str,
        owner_id: &str,
        target_id: &str,
    ) -> Result<Command<()>, StoreError> {
        self.persistent_command(|inner| {
            let room = inner.data.rooms.get(room_id).ok_or(StoreError::NotFound)?;
            if room.owner != owner_id {
                return Err(StoreError::Forbidden);
            }
            if target_id == owner_id {
                return Err(StoreError::Invalid("cannot remove yourself"));
            }
            let Some(meeting_no) = inner.data.current.get(room_id).cloned() else {
                return Ok(((), Change::None));
            };
            let Some(target) = inner.active_participant(&meeting_no, target_id) else {
                return Ok(((), Change::None));
            };
            if target.role == Role::Owner {
                return Err(StoreError::Forbidden);
            }
            let now = now_secs();
            let mut removed_streams = Vec::new();
            if let Some(participants) = inner.data.participants.get_mut(&meeting_no) {
                if let Some(participant) = participants
                    .iter_mut()
                    .find(|participant| participant.user_id == target_id)
                {
                    removed_streams.extend(participant.streams.drain(..).map(|stream| stream.id));
                    participant.leave_at = Some(now);
                }
            }
            for sid in removed_streams {
                inner
                    .stream_last_seen
                    .remove(&(meeting_no.clone(), sid.clone()));
                if let Some(presence) = inner.presence.get_mut(&meeting_no) {
                    presence.remove(&sid);
                }
            }
            inner
                .last_seen
                .remove(&(meeting_no.clone(), target_id.to_string()));
            if let Some(presence) = inner.presence.get_mut(&meeting_no) {
                presence.remove(target_id);
            }
            if let Some(translations) = inner.caption_translations.get_mut(&meeting_no) {
                translations.remove(target_id);
            }
            let has_active = inner
                .data
                .participants
                .get(&meeting_no)
                .is_some_and(|participants| {
                    participants
                        .iter()
                        .any(|participant| participant.leave_at.is_none())
                });
            let meeting = if has_active {
                None
            } else {
                inner.end_meeting(room_id, &meeting_no, now)
            };
            let change = meeting.map_or_else(
                || Change::Snapshot(room_id.to_string()),
                |meeting| Change::MeetingSnapshot(room_id.to_string(), meeting),
            );
            Ok(((), change))
        })
        .await
    }

    pub async fn update_room(
        &self,
        room_id: &str,
        owner_id: &str,
        patch: RoomPatch,
    ) -> Result<Command<Room>, StoreError> {
        self.persistent_command(|inner| {
            let room = inner
                .data
                .rooms
                .get_mut(room_id)
                .ok_or(StoreError::NotFound)?;
            if room.owner != owner_id {
                return Err(StoreError::Forbidden);
            }
            if let Some(topic) = patch.topic {
                room.topic = topic;
            }
            if let Some(password) = patch.password {
                room.password = password;
            }
            if let Some(locked) = patch.locked {
                room.locked = locked;
            }
            if let Some(presenter) = patch.presenter {
                room.presenter = presenter;
            }
            Ok((room.clone(), Change::Snapshot(room_id.to_string())))
        })
        .await
    }

    pub async fn mute(&self, room_id: &str, owner_id: &str) -> Result<Command<()>, StoreError> {
        self.persistent_command(|inner| {
            let room = inner
                .data
                .rooms
                .get_mut(room_id)
                .ok_or(StoreError::NotFound)?;
            if room.owner != owner_id {
                return Err(StoreError::Forbidden);
            }
            room.mute_all_at = now_millis();
            Ok(((), Change::Snapshot(room_id.to_string())))
        })
        .await
    }

    pub async fn heartbeat(
        &self,
        room_id: &str,
        meeting_no: &str,
        user_id: &str,
        stream_id: &str,
    ) -> Result<Command<()>, StoreError> {
        self.persistent_command(|inner| {
            if inner.data.current.get(room_id).map(String::as_str) != Some(meeting_no) {
                return Err(StoreError::NoMeeting);
            }
            let owns_stream = inner
                .active_participant(meeting_no, user_id)
                .is_some_and(|participant| participant.streams.iter().any(|s| s.id == stream_id));
            if !owns_stream {
                return Err(StoreError::NotParticipant);
            }
            let now = now_secs();
            inner
                .last_seen
                .insert((meeting_no.to_string(), user_id.to_string()), now);
            inner
                .stream_last_seen
                .insert((meeting_no.to_string(), stream_id.to_string()), now);
            let mut connected = false;
            if let Some(presence) = inner
                .presence
                .get_mut(meeting_no)
                .and_then(|entries| entries.get_mut(stream_id))
            {
                presence.updated_at = now;
                if presence.value.state != "connected" {
                    presence.value.state = "connected".into();
                    connected = true;
                }
            }
            Ok((
                (),
                if connected {
                    Change::Snapshot(room_id.to_string())
                } else {
                    Change::Runtime
                },
            ))
        })
        .await
    }

    pub async fn set_presence(
        &self,
        room_id: &str,
        user_id: &str,
        stream_id: Option<&str>,
        audio: bool,
        video: bool,
        mut presence: Presence,
    ) -> Result<Command<()>, StoreError> {
        self.persistent_command(move |inner| {
            let room = inner.data.rooms.get(room_id).ok_or(StoreError::NotFound)?;
            let meeting_no = inner
                .data
                .current
                .get(room_id)
                .cloned()
                .ok_or(StoreError::NoMeeting)?;
            let participant = inner
                .active_participant(&meeting_no, user_id)
                .ok_or(StoreError::NotParticipant)?;
            let target_stream = match stream_id.filter(|sid| !sid.is_empty()) {
                Some(sid) => {
                    if !participant.streams.iter().any(|s| s.id == sid) {
                        return Err(StoreError::NotParticipant);
                    }
                    sid.to_string()
                }
                // Clients announcing no stream id get their camera stream,
                // never a screen share.
                None => participant
                    .streams
                    .iter()
                    .rev()
                    .find(|s| s.kind == StreamKind::Camera)
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| user_id.to_string()),
            };
            // Screen semantics follow the kind recorded at registration; the
            // client-reported presence flag is not trusted.
            let screen = participant
                .streams
                .iter()
                .find(|s| s.id == target_stream)
                .is_some_and(|s| s.kind == StreamKind::Screen);
            if screen
                && !room.presenter.is_empty()
                && room.presenter != user_id
                && room.owner != user_id
            {
                return Err(StoreError::Forbidden);
            }
            presence.user_id = user_id.to_string();
            let now = now_secs();
            let now_ms = woom_usage::now_ms();
            let stream_presence = inner.presence.entry(meeting_no.clone()).or_default();
            // Stamps are server-side: an off→on transition mints `now`, `on`
            // heartbeats keep the first stamp, and off clears to 0.
            let existing = stream_presence.get(&target_stream);
            presence.audio_at =
                at_transition(existing.map(|entry| entry.value.audio_at), audio, now_ms);
            presence.video_at =
                at_transition(existing.map(|entry| entry.value.video_at), video, now_ms);
            // Screen semantics follow the kind recorded at registration, and
            // same-millisecond shares must not tie.
            let next_screen_at = stream_presence
                .values()
                .map(|entry| entry.value.screen_at)
                .max()
                .unwrap_or(0)
                .saturating_add(1)
                .max(now_ms);
            presence.screen_at = if screen {
                at_transition(
                    existing.map(|entry| entry.value.screen_at),
                    true,
                    next_screen_at,
                )
            } else {
                0
            };
            stream_presence.insert(
                target_stream.clone(),
                TimedPresence {
                    value: presence,
                    updated_at: now,
                },
            );
            inner
                .last_seen
                .insert((meeting_no.clone(), user_id.to_string()), now);
            inner
                .stream_last_seen
                .insert((meeting_no, target_stream), now);
            Ok(((), Change::Snapshot(room_id.to_string())))
        })
        .await
    }

    #[cfg(test)]
    pub async fn caption(
        &self,
        room_id: &str,
        user_id: &str,
        segment_id: Option<String>,
        text: String,
        is_final: bool,
    ) -> Result<Command<Caption>, StoreError> {
        self.caption_translated(room_id, user_id, segment_id, text, HashMap::new(), is_final)
            .await
    }

    #[cfg(test)]
    pub async fn caption_translated(
        &self,
        room_id: &str,
        user_id: &str,
        segment_id: Option<String>,
        text: String,
        translations: HashMap<String, String>,
        is_final: bool,
    ) -> Result<Command<Caption>, StoreError> {
        self.caption_translated_at(
            room_id,
            user_id,
            segment_id,
            text,
            translations,
            is_final,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn caption_translated_at(
        &self,
        room_id: &str,
        user_id: &str,
        segment_id: Option<String>,
        text: String,
        translations: HashMap<String, String>,
        is_final: bool,
        started_at_ms: Option<i64>,
    ) -> Result<Command<Caption>, StoreError> {
        if !is_final {
            return self
                .persistent_command(|inner| {
                    let (_, caption) = inner.checked_caption(
                        room_id,
                        user_id,
                        segment_id,
                        text,
                        translations,
                        false,
                        started_at_ms,
                    )?;
                    Ok((
                        caption.clone(),
                        Change::Caption(room_id.to_string(), caption),
                    ))
                })
                .await;
        }
        self.persistent_command(|inner| {
            let (meeting_no, mut caption) = inner.checked_caption(
                room_id,
                user_id,
                segment_id,
                text,
                translations,
                true,
                started_at_ms,
            )?;
            let captions = inner.data.captions.entry(meeting_no).or_default();
            if let Some(existing) = captions
                .iter_mut()
                .find(|existing| existing.id == caption.id && existing.user_id == caption.user_id)
            {
                // A later second-pass recognizer may refine an already-final
                // live segment. Keep it in place in the archived transcript.
                // Translations are valid only for the text they were made from.
                caption.started_at_ms = existing.started_at_ms.or(caption.started_at_ms);
                caption.ts = existing.ts;
                if caption.text == existing.text {
                    for (language, translation) in &existing.translations {
                        caption
                            .translations
                            .entry(language.clone())
                            .or_insert_with(|| translation.clone());
                        if let Some(ts) = existing.translation_ts.get(language) {
                            caption
                                .translation_ts
                                .entry(language.clone())
                                .or_insert(*ts);
                        }
                    }
                }
                *existing = caption.clone();
            } else {
                captions.push(caption.clone());
            }
            // Sessions drain concurrently, so final arrival order is not
            // speech order. Stable sorting preserves legacy untimed ties.
            captions.sort_by_key(|c| c.started_at_ms.unwrap_or(c.ts.saturating_mul(1000)));
            if captions.len() > MAX_CAPTIONS_PER_MEETING {
                let overflow = captions.len() - MAX_CAPTIONS_PER_MEETING;
                captions.drain(..overflow);
            }
            Ok((
                caption.clone(),
                Change::Caption(room_id.to_string(), caption),
            ))
        })
        .await
    }

    /// Attach translations to the same final caption only if its text has not
    /// changed since translation started. This prevents slow provider results
    /// from replacing a newer second-pass correction.
    pub async fn update_caption_translations(
        &self,
        room_id: &str,
        user_id: &str,
        segment_id: &str,
        expected_text: &str,
        translations: HashMap<String, String>,
    ) -> Result<Command<Option<Caption>>, StoreError> {
        let room_id = room_id.to_string();
        let user_id = user_id.to_string();
        let segment_id = segment_id.to_string();
        let expected_text = expected_text.to_string();
        self.persistent_command(move |inner| {
            let Some(meeting_no) = inner.data.current.get(&room_id).cloned() else {
                return Ok((None, Change::None));
            };
            let Some(captions) = inner.data.captions.get_mut(&meeting_no) else {
                return Ok((None, Change::None));
            };
            let Some(caption) = captions.iter_mut().find(|caption| {
                caption.id == segment_id
                    && caption.user_id == user_id
                    && caption.text == expected_text
                    && caption.is_final
            }) else {
                return Ok((None, Change::None));
            };
            for (language, text) in translations {
                caption.translation_ts.insert(language.clone(), now_secs());
                caption.translations.insert(language, text);
            }
            let caption = caption.clone();
            Ok((Some(caption.clone()), Change::Caption(room_id, caption)))
        })
        .await
    }

    pub async fn caption_rooms(&self) -> Vec<CaptionRoom> {
        let inner = self.inner.read().await;
        let now = now_secs();
        let mut rooms = inner
            .data
            .current
            .iter()
            .map(|(room_id, meeting_no)| {
                let presence = inner.presence_for(meeting_no, now);
                let speakers = inner
                    .data
                    .participants
                    .get(meeting_no)
                    .map(|participants| {
                        participants
                            .iter()
                            .filter(|participant| participant.leave_at.is_none())
                            .flat_map(|participant| {
                                participant
                                    .streams
                                    .iter()
                                    .filter(|stream| {
                                        stream.kind == StreamKind::Camera
                                            && presence
                                                .get(stream.id.as_str())
                                                .is_some_and(|presence| presence.audio_at > 0)
                                    })
                                    .map(|stream| CaptionSpeaker {
                                        user_id: participant.user_id.clone(),
                                        stream_id: stream.id.clone(),
                                        name: participant.name.clone(),
                                    })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                CaptionRoom {
                    room_id: room_id.clone(),
                    meeting_no: meeting_no.clone(),
                    speakers,
                    translation_languages: inner
                        .caption_translations
                        .get(meeting_no)
                        .into_iter()
                        .flat_map(|preferences| {
                            preferences
                                .values()
                                .filter(|preference| {
                                    now - preference.updated_at < PRESENCE_TTL_SECS as i64
                                })
                                .map(|preference| preference.language.clone())
                        })
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                }
            })
            .collect::<Vec<_>>();
        rooms.sort_by(|a, b| a.room_id.cmp(&b.room_id));
        rooms
    }

    pub async fn keyword_context(&self, room_id: &str) -> Option<(Meeting, String)> {
        let inner = self.inner.read().await;
        let no = inner.data.current.get(room_id)?;
        let meeting = inner.data.meetings.get(no)?.clone();
        let text = inner
            .data
            .captions
            .get(no)
            .into_iter()
            .flatten()
            .rev()
            .take(50)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Some((
            meeting,
            text.chars()
                .rev()
                .take(8000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
        ))
    }

    pub async fn set_ai(
        &self,
        room_id: &str,
        user: &str,
        meeting_no: &str,
        expected_version: u64,
        ai: woom_ai::Selection,
    ) -> Result<Command<()>, StoreError> {
        self.persistent_command(|inner| {
            if !inner.active_in_room(room_id, user) {
                return Err(StoreError::Forbidden);
            }
            let room = inner
                .data
                .rooms
                .get_mut(room_id)
                .ok_or(StoreError::NotFound)?;
            if room.owner != user {
                return Err(StoreError::Forbidden);
            }
            if inner.data.current.get(room_id).map(String::as_str) != Some(meeting_no) {
                return Err(StoreError::NoMeeting);
            }
            let meeting = inner
                .data
                .meetings
                .get_mut(meeting_no)
                .ok_or(StoreError::NoMeeting)?;
            if meeting.ai_version != expected_version {
                return Err(StoreError::Conflict(
                    "AI settings changed; reload and retry",
                ));
            }
            if meeting.ai == ai {
                return Ok(((), Change::None));
            }
            meeting.ai = ai.clone();
            meeting.ai_version += 1;
            meeting.ai_history.push(crate::model::AiConfigRevision {
                version: meeting.ai_version,
                ai: ai.clone(),
                changed_at_ms: woom_usage::now_ms(),
            });
            room.ai = ai;
            Ok(((), Change::Snapshot(room_id.into())))
        })
        .await
    }

    pub async fn set_asr_keywords(
        &self,
        room_id: &str,
        meeting_no: &str,
        user: Option<&str>,
        words: Vec<String>,
    ) -> Result<(), StoreError> {
        self.persistent_command(|inner| {
            let room = inner.data.rooms.get(room_id).ok_or(StoreError::NotFound)?;
            if user.is_some_and(|u| u != room.owner) {
                return Err(StoreError::Forbidden);
            }
            if inner.data.current.get(room_id).map(String::as_str) != Some(meeting_no) {
                return Err(StoreError::NoMeeting);
            }
            let meeting = inner
                .data
                .meetings
                .get_mut(meeting_no)
                .ok_or(StoreError::NoMeeting)?;
            if user.is_some() {
                meeting.asr_keywords = woom_ai::normalize_keywords(words);
            } else {
                meeting.generated_asr_keywords = woom_ai::normalize_keywords(words);
            }
            Ok(((), Change::Persist))
        })
        .await?;
        Ok(())
    }

    /// Updates a participant's ephemeral live-translation preference.
    /// Disabled preferences are removed; the bot sees only the unique target
    /// languages still requested in the meeting.
    pub async fn set_caption_translation(
        &self,
        room_id: &str,
        user_id: &str,
        enabled: bool,
        language: &str,
    ) -> Result<(), StoreError> {
        if enabled && !matches!(language, "en" | "zh-CN") {
            return Err(StoreError::Invalid(
                "unsupported caption translation language",
            ));
        }
        self.persistent_command(|inner| {
            if !inner.data.rooms.contains_key(room_id) {
                return Err(StoreError::NotFound);
            }
            let meeting_no = inner
                .data
                .current
                .get(room_id)
                .cloned()
                .ok_or(StoreError::NoMeeting)?;
            if inner.active_participant(&meeting_no, user_id).is_none() {
                return Err(StoreError::NotParticipant);
            }
            let preferences = inner
                .caption_translations
                .entry(meeting_no.clone())
                .or_default();
            if enabled {
                preferences.insert(
                    user_id.to_string(),
                    TimedCaptionTranslation {
                        language: language.to_string(),
                        updated_at: now_secs(),
                    },
                );
            } else {
                preferences.remove(user_id);
                if preferences.is_empty() {
                    inner.caption_translations.remove(&meeting_no);
                }
            }
            inner
                .last_seen
                .insert((meeting_no, user_id.to_string()), now_secs());
            Ok(((), Change::Runtime))
        })
        .await?;
        Ok(())
    }

    pub async fn add_message(
        &self,
        room_id: &str,
        user_id: &str,
        content: String,
    ) -> Result<Command<Message>, StoreError> {
        self.persistent_command(|inner| {
            if !inner.data.rooms.contains_key(room_id) {
                return Err(StoreError::NotFound);
            }
            let meeting_no = inner
                .data
                .current
                .get(room_id)
                .cloned()
                .ok_or(StoreError::NoMeeting)?;
            let participant = inner
                .active_participant(&meeting_no, user_id)
                .ok_or(StoreError::NotParticipant)?
                .clone();
            let message = Message {
                id: uuid::Uuid::new_v4().to_string(),
                user_id: user_id.to_string(),
                name: participant.name,
                content,
                ts: now_secs(),
            };
            let messages = inner.data.messages.entry(meeting_no).or_default();
            messages.push(message.clone());
            if messages.len() > MAX_MESSAGES_PER_MEETING {
                let overflow = messages.len() - MAX_MESSAGES_PER_MEETING;
                messages.drain(..overflow);
            }
            Ok((
                message.clone(),
                Change::Message(room_id.to_string(), message),
            ))
        })
        .await
    }

    pub async fn records_for_user(&self, user_id: &str) -> Vec<Record> {
        self.inner
            .read()
            .await
            .data
            .records
            .iter()
            .filter(|record| {
                record
                    .participants
                    .iter()
                    .any(|participant| participant.user_id == user_id)
            })
            .cloned()
            .collect()
    }

    pub async fn records_for_room(
        &self,
        room_id: &str,
        owner_id: &str,
    ) -> Result<Vec<Record>, StoreError> {
        let inner = self.inner.read().await;
        let room = inner.data.rooms.get(room_id).ok_or(StoreError::NotFound)?;
        if room.owner != owner_id {
            return Err(StoreError::Forbidden);
        }
        Ok(inner
            .data
            .records
            .iter()
            .filter(|record| record.room_id == room_id)
            .cloned()
            .collect())
    }

    /// One archived record visible to the room owner or to any participant of
    /// that meeting (the `/user/records` visibility rule).
    pub async fn record_for_minutes(
        &self,
        room_id: &str,
        meeting_no: &str,
        user_id: &str,
    ) -> Result<Record, StoreError> {
        let inner = self.inner.read().await;
        let room = inner.data.rooms.get(room_id).ok_or(StoreError::NotFound)?;
        let record = inner
            .data
            .records
            .iter()
            .find(|record| record.room_id == room_id && record.meeting_no == meeting_no)
            .ok_or(StoreError::NotFound)?;
        let visible = room.owner == user_id
            || record
                .participants
                .iter()
                .any(|participant| participant.user_id == user_id);
        if !visible {
            return Err(StoreError::Forbidden);
        }
        Ok(record.clone())
    }

    /// Cache a generated artifact (minutes, polished transcript) on an
    /// archived record. Records are read-side state, so this persists
    /// without broadcasting any SSE event.
    pub async fn save_record_artifact(
        &self,
        room_id: &str,
        meeting_no: &str,
        artifact: RecordArtifact,
        content: String,
        expected_revision: u64,
    ) -> Result<(), StoreError> {
        self.persistent_command(|inner| {
            let record = inner
                .data
                .records
                .iter_mut()
                .find(|record| record.room_id == room_id && record.meeting_no == meeting_no)
                .ok_or(StoreError::NotFound)?;
            if record.transcript_revision != expected_revision {
                return Err(StoreError::Invalid(
                    "transcript changed; regenerate the artifact",
                ));
            }
            match artifact {
                RecordArtifact::Minutes => record.minutes = content,
                RecordArtifact::PolishedTranscript => record.polished_transcript = content,
            }
            Ok(((), Change::Persist))
        })
        .await?;
        Ok(())
    }

    pub async fn update_audio_transcription(
        &self,
        room_id: &str,
        meeting_no: &str,
        status: &str,
        transcript: Option<String>,
        error: Option<String>,
        segments: Option<Vec<crate::model::AudioTranscriptSegment>>,
    ) -> Result<(), StoreError> {
        self.persistent_command(|inner| {
            let record = inner
                .data
                .records
                .iter_mut()
                .find(|record| record.room_id == room_id && record.meeting_no == meeting_no)
                .ok_or(StoreError::NotFound)?;
            record.audio_transcription_status = status.to_string();
            if let Some(transcript) = transcript.as_ref() {
                if record.audio_transcript != *transcript {
                    record.transcript_revision += 1;
                    record.minutes.clear();
                    record.polished_transcript.clear();
                }
                record.audio_transcript = transcript.clone();
                record.audio_transcript_segments = segments.clone().unwrap_or_default();
            }
            record.audio_transcription_error = error.clone().unwrap_or_default();
            Ok(((), Change::Persist))
        })
        .await?;
        Ok(())
    }

    /// Every archived record across all rooms, newest first. Admin-only
    /// visibility: no owner/participant filtering is applied.
    pub async fn all_records(&self) -> Vec<Record> {
        let mut records = self.inner.read().await.data.records.clone();
        records.sort_by_key(|record| std::cmp::Reverse(record.started_at));
        records
    }

    /// The current topic of a room that still exists (records outlive rooms).
    pub async fn room_topic(&self, room_id: &str) -> Option<String> {
        self.inner
            .read()
            .await
            .data
            .rooms
            .get(room_id)
            .map(|room| room.topic.clone())
    }

    /// A meeting is reportable while it is running or after it is archived.
    pub async fn meeting_exists(&self, meeting_no: &str) -> bool {
        let inner = self.inner.read().await;
        inner
            .data
            .current
            .values()
            .any(|current| current == meeting_no)
            || inner
                .data
                .records
                .iter()
                .any(|record| record.meeting_no == meeting_no)
    }

    /// One archived record looked up by its globally unique meeting number,
    /// without any visibility check (admin-only).
    pub async fn record_by_meeting_no(&self, meeting_no: &str) -> Result<Record, StoreError> {
        self.inner
            .read()
            .await
            .data
            .records
            .iter()
            .find(|record| record.meeting_no == meeting_no)
            .cloned()
            .ok_or(StoreError::NotFound)
    }

    /// Permanently remove an archived record. Like artifact saving, this is
    /// read-side state: it persists without broadcasting any SSE event.
    pub async fn delete_record(&self, meeting_no: &str) -> Result<(), StoreError> {
        self.persistent_command(|inner| {
            let before = inner.data.records.len();
            inner
                .data
                .records
                .retain(|record| record.meeting_no != meeting_no);
            if inner.data.records.len() == before {
                return Err(StoreError::NotFound);
            }
            Ok(((), Change::Persist))
        })
        .await?;
        Ok(())
    }

    /// Switch a recording mode on or off. Owner-only and requires an ongoing
    /// meeting. A snapshot is published even for an idempotent toggle.
    pub async fn set_recording(
        &self,
        room_id: &str,
        owner_id: &str,
        on: bool,
    ) -> Result<Command<bool>, StoreError> {
        self.set_recording_mode(room_id, owner_id, RecordingMode::Video, on)
            .await
    }

    pub async fn set_audio_recording(
        &self,
        room_id: &str,
        owner_id: &str,
        on: bool,
    ) -> Result<Command<bool>, StoreError> {
        self.set_recording_mode(room_id, owner_id, RecordingMode::Audio, on)
            .await
    }

    pub async fn set_minutes_recording(
        &self,
        room_id: &str,
        owner_id: &str,
        on: bool,
    ) -> Result<Command<bool>, StoreError> {
        self.set_recording_mode(room_id, owner_id, RecordingMode::Minutes, on)
            .await
    }

    async fn set_recording_mode(
        &self,
        room_id: &str,
        owner_id: &str,
        mode: RecordingMode,
        on: bool,
    ) -> Result<Command<bool>, StoreError> {
        self.persistent_command(|inner| {
            let room = inner.data.rooms.get(room_id).ok_or(StoreError::NotFound)?;
            if room.owner != owner_id {
                return Err(StoreError::Forbidden);
            }
            let meeting_no = inner
                .data
                .current
                .get(room_id)
                .cloned()
                .ok_or(StoreError::NoMeeting)?;
            let meeting = inner
                .data
                .meetings
                .get_mut(&meeting_no)
                .ok_or(StoreError::NoMeeting)?;
            let recording_at = match mode {
                RecordingMode::Audio => &mut meeting.audio_recording_at,
                RecordingMode::Video => &mut meeting.recording_at,
                RecordingMode::Minutes => &mut meeting.minutes_recording_at,
            };
            let changed = on != recording_at.is_some();
            if changed {
                *recording_at = on.then_some(now_secs());
            }
            Ok((changed, Change::Snapshot(room_id.to_string())))
        })
        .await
    }

    /// The recording entries of an ongoing meeting (read-side, for the
    /// recorder supervisor's dedupe check).
    pub async fn meeting_recordings(&self, meeting_no: &str) -> Vec<RecordingInfo> {
        self.inner
            .read()
            .await
            .data
            .recordings
            .get(meeting_no)
            .cloned()
            .unwrap_or_default()
    }

    /// Ongoing meetings currently flagged as recording: (room_id, meeting_no).
    pub async fn recording_meetings(&self) -> Vec<(String, String)> {
        let inner = self.inner.read().await;
        inner
            .data
            .current
            .iter()
            .filter_map(|(room_id, meeting_no)| {
                inner
                    .data
                    .meetings
                    .get(meeting_no)
                    .filter(|meeting| {
                        meeting.recording_at.is_some()
                            || meeting.audio_recording_at.is_some()
                            || meeting.minutes_recording_at.is_some()
                    })
                    .map(|_| (room_id.clone(), meeting_no.clone()))
            })
            .collect()
    }

    /// True when any recording entry references this stream in this meeting,
    /// whether the meeting is still ongoing (open map) or already archived.
    pub async fn stream_recording_exists(&self, meeting_no: &str, stream_id: &str) -> bool {
        let inner = self.inner.read().await;
        let ongoing = inner
            .data
            .recordings
            .get(meeting_no)
            .is_some_and(|entries| entries.iter().any(|entry| entry.stream_id == stream_id));
        ongoing
            || inner.data.records.iter().any(|record| {
                record.meeting_no == meeting_no
                    && record
                        .recordings
                        .iter()
                        .any(|entry| entry.stream_id == stream_id)
            })
    }

    /// Note that one stream of this meeting is being recorded by Live777.
    /// Idempotent per stream and recording kind while its entry is still open.
    pub async fn add_recording_entry(
        &self,
        meeting_no: &str,
        entry: RecordingInfo,
    ) -> Result<(), StoreError> {
        self.persistent_command(|inner| {
            let entries = inner
                .data
                .recordings
                .entry(meeting_no.to_string())
                .or_default();
            let already_open = entries.iter().any(|open| {
                open.stream_id == entry.stream_id
                    && open.kind == entry.kind
                    && open.minutes == entry.minutes
                    && open.transcription_only == entry.transcription_only
                    && open.duration_secs.is_none()
            });
            if !already_open {
                entries.push(entry);
            }
            Ok(((), Change::Persist))
        })
        .await?;
        Ok(())
    }

    /// Close the open recording entry of one stream (its publisher left or
    /// was revoked mid-meeting). No-op once the meeting is archived.
    pub async fn finish_recording_entry(
        &self,
        meeting_no: &str,
        stream_id: &str,
        finished_at: i64,
    ) -> Result<(), StoreError> {
        self.persistent_command(|inner| {
            if let Some(entries) = inner.data.recordings.get_mut(meeting_no) {
                for entry in entries
                    .iter_mut()
                    .filter(|entry| entry.stream_id == stream_id && entry.duration_secs.is_none())
                {
                    entry.duration_secs = Some(finished_at.saturating_sub(entry.started_at).max(0));
                }
            }
            Ok(((), Change::Persist))
        })
        .await?;
        Ok(())
    }

    pub async fn delete_transcription_recording(
        &self,
        meeting_no: &str,
        record_dir: &str,
        deleted_at: i64,
    ) -> Result<bool, StoreError> {
        self.persistent_command(|inner| {
            let record = inner
                .data
                .records
                .iter_mut()
                .find(|record| record.meeting_no == meeting_no)
                .ok_or(StoreError::NotFound)?;
            if record.audio_transcription_status != "completed" {
                return Ok((false, Change::None));
            }
            let before = record.recordings.len();
            record
                .recordings
                .retain(|entry| entry.record_dir != record_dir || !entry.transcription_only);
            if record.recordings.len() == before {
                return Ok((false, Change::None));
            }
            record.transcription_audio_deleted_at = Some(deleted_at);
            Ok((true, Change::Persist))
        })
        .await
        .map(|command| command.value)
    }

    /// Remove one recording entry from an archived record (admin). Only the
    /// WOOM-side metadata is removed; the Live777 files are cleaned up
    /// out-of-band.
    pub async fn delete_recording_entry(
        &self,
        meeting_no: &str,
        record_dir: &str,
    ) -> Result<(), StoreError> {
        self.persistent_command(|inner| {
            let record = inner
                .data
                .records
                .iter_mut()
                .find(|record| record.meeting_no == meeting_no)
                .ok_or(StoreError::NotFound)?;
            let before = record.recordings.len();
            record
                .recordings
                .retain(|entry| entry.record_dir != record_dir);
            if record.recordings.len() == before {
                return Err(StoreError::NotFound);
            }
            Ok(((), Change::Persist))
        })
        .await?;
        Ok(())
    }

    async fn postgres_sweep(
        &self,
        now: i64,
        presence_ttl_secs: u64,
        participant_ttl_secs: u64,
    ) -> Result<Vec<RoomEvent>, StoreError> {
        self.postgres_command(|next| {
            let current = next.data.current.clone();
            let mut changed_rooms = Vec::new();
            let mut lifecycles = HashMap::new();
            for (room_id, meeting_no) in current {
                let mut changed = false;
                if let Some(entries) = next.presence.get_mut(&meeting_no) {
                    let before = entries.len();
                    entries
                        .retain(|_, presence| now - presence.updated_at < presence_ttl_secs as i64);
                    changed |= entries.len() != before;
                }
                let mut stale_streams = Vec::new();
                let mut stale = Vec::new();
                if let Some(participants) = next.data.participants.get_mut(&meeting_no) {
                    for participant in participants.iter_mut().filter(|p| p.leave_at.is_none()) {
                        if !participant.streams.is_empty() {
                            let before = participant.streams.len();
                            let mut kept = Vec::with_capacity(before);
                            for stream in participant.streams.drain(..) {
                                let is_stale = next
                                    .stream_last_seen
                                    .get(&(meeting_no.clone(), stream.id.clone()))
                                    .is_some_and(|last_seen| {
                                        now - *last_seen >= participant_ttl_secs as i64
                                    });
                                if is_stale {
                                    stale_streams.push(stream.id.clone());
                                } else {
                                    kept.push(stream);
                                }
                            }
                            participant.streams = kept;
                            changed |= participant.streams.len() != before;
                            if participant.streams.is_empty() {
                                stale.push(participant.user_id.clone());
                            }
                        } else if next
                            .last_seen
                            .get(&(meeting_no.clone(), participant.user_id.clone()))
                            .is_some_and(|last_seen| {
                                now - *last_seen >= participant_ttl_secs as i64
                            })
                        {
                            stale.push(participant.user_id.clone());
                        }
                    }
                }
                for sid in stale_streams {
                    next.stream_last_seen
                        .remove(&(meeting_no.clone(), sid.clone()));
                    if let Some(entries) = next.presence.get_mut(&meeting_no) {
                        entries.remove(&sid);
                    }
                }
                if !stale.is_empty() {
                    changed = true;
                    if let Some(participants) = next.data.participants.get_mut(&meeting_no) {
                        for participant in participants
                            .iter_mut()
                            .filter(|participant| stale.contains(&participant.user_id))
                        {
                            participant.leave_at = Some(now);
                        }
                    }
                    for user_id in stale {
                        next.last_seen
                            .remove(&(meeting_no.clone(), user_id.clone()));
                        if let Some(entries) = next.presence.get_mut(&meeting_no) {
                            entries.remove(&user_id);
                        }
                        if let Some(entries) = next.caption_translations.get_mut(&meeting_no) {
                            entries.remove(&user_id);
                        }
                    }
                }
                let has_active =
                    next.data
                        .participants
                        .get(&meeting_no)
                        .is_some_and(|participants| {
                            participants
                                .iter()
                                .any(|participant| participant.leave_at.is_none())
                        });
                if !has_active {
                    if let Some(meeting) = next.end_meeting(&room_id, &meeting_no, now) {
                        lifecycles.insert(room_id.clone(), meeting);
                    }
                    changed = true;
                }
                if changed {
                    changed_rooms.push(room_id);
                }
            }
            let mut events = Vec::with_capacity(changed_rooms.len());
            for room_id in changed_rooms {
                let revision = next.next_revision(&room_id);
                events.push(
                    RoomEvent::snapshot(&room_id, next.snapshot_at(&room_id, revision)?)
                        .with_meeting(lifecycles.remove(&room_id)),
                );
            }
            let changed = !events.is_empty();
            Ok((events.clone(), events, changed))
        })
        .await
    }

    pub async fn sweep(
        &self,
        now: i64,
        presence_ttl_secs: u64,
        participant_ttl_secs: u64,
    ) -> Result<Vec<RoomEvent>, StoreError> {
        if self.postgres.is_some() {
            return self
                .postgres_sweep(now, presence_ttl_secs, participant_ttl_secs)
                .await;
        }
        let mut guard = self.inner.write().await;
        let mut next = guard.clone();
        let current = next.data.current.clone();
        let mut changed_rooms = Vec::new();
        let mut lifecycles = HashMap::new();
        let mut persistent = false;

        for (room_id, meeting_no) in current {
            let mut changed = false;
            if let Some(entries) = next.presence.get_mut(&meeting_no) {
                let before = entries.len();
                entries.retain(|_, presence| now - presence.updated_at < presence_ttl_secs as i64);
                changed |= entries.len() != before;
            }

            let mut stale_streams = Vec::new();
            let mut stale = Vec::new();
            if let Some(participants) = next.data.participants.get_mut(&meeting_no) {
                for participant in participants.iter_mut().filter(|p| p.leave_at.is_none()) {
                    if !participant.streams.is_empty() {
                        let before = participant.streams.len();
                        let mut kept = Vec::with_capacity(before);
                        for stream in participant.streams.drain(..) {
                            let is_stale = next
                                .stream_last_seen
                                .get(&(meeting_no.clone(), stream.id.clone()))
                                .is_some_and(|last_seen| {
                                    now - *last_seen >= participant_ttl_secs as i64
                                });
                            if is_stale {
                                stale_streams.push(stream.id.clone());
                            } else {
                                kept.push(stream);
                            }
                        }
                        participant.streams = kept;
                        if participant.streams.len() != before {
                            persistent = true;
                            changed = true;
                        }
                        if participant.streams.is_empty() {
                            stale.push(participant.user_id.clone());
                        }
                    } else if next
                        .last_seen
                        .get(&(meeting_no.clone(), participant.user_id.clone()))
                        .is_some_and(|last_seen| now - *last_seen >= participant_ttl_secs as i64)
                    {
                        stale.push(participant.user_id.clone());
                    }
                }
            }
            for sid in stale_streams {
                next.stream_last_seen
                    .remove(&(meeting_no.clone(), sid.clone()));
                if let Some(entries) = next.presence.get_mut(&meeting_no) {
                    entries.remove(&sid);
                }
            }
            if !stale.is_empty() {
                persistent = true;
                changed = true;
                if let Some(participants) = next.data.participants.get_mut(&meeting_no) {
                    for participant in participants
                        .iter_mut()
                        .filter(|participant| stale.contains(&participant.user_id))
                    {
                        participant.leave_at = Some(now);
                    }
                }
                for user_id in stale {
                    next.last_seen
                        .remove(&(meeting_no.clone(), user_id.clone()));
                    if let Some(entries) = next.presence.get_mut(&meeting_no) {
                        entries.remove(&user_id);
                    }
                    if let Some(entries) = next.caption_translations.get_mut(&meeting_no) {
                        entries.remove(&user_id);
                    }
                }
            }

            let has_active = next
                .data
                .participants
                .get(&meeting_no)
                .is_some_and(|participants| {
                    participants
                        .iter()
                        .any(|participant| participant.leave_at.is_none())
                });
            if !has_active {
                if let Some(meeting) = next.end_meeting(&room_id, &meeting_no, now) {
                    lifecycles.insert(room_id.clone(), meeting);
                }
                persistent = true;
                changed = true;
            }
            if changed {
                changed_rooms.push(room_id);
            }
        }

        if changed_rooms.is_empty() {
            return Ok(Vec::new());
        }
        let mut events = Vec::with_capacity(changed_rooms.len());
        for room_id in changed_rooms {
            let revision = next.next_revision(&room_id);
            events.push(
                RoomEvent::snapshot(&room_id, next.snapshot_at(&room_id, revision)?)
                    .with_meeting(lifecycles.remove(&room_id)),
            );
        }
        if persistent {
            self.persist(next.data.clone()).await?;
        }
        *guard = next;
        Ok(events)
    }
}

#[cfg(test)]
fn sync_directory(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(directory)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

#[cfg(test)]
fn write_atomic(path: &Path, data: &Data) -> Result<(), StoreError> {
    write_atomic_with_sync(path, data, sync_directory)
}

#[cfg(test)]
fn write_atomic_with_sync<F>(path: &Path, data: &Data, sync: F) -> Result<(), StoreError>
where
    F: FnOnce(&Path) -> std::io::Result<()>,
{
    let bytes = serde_json::to_vec_pretty(data)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent)?;
    }
    let directory = parent.unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("woom.json");
    let temporary = directory.join(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));

    let result = (|| -> Result<(), StoreError> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        std::io::Write::flush(&mut file)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        if let Err(error) = sync(directory) {
            tracing::warn!(
                "data file rename committed but directory sync for {} failed: {error}",
                directory.display()
            );
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("woom-store-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn data_file(&self) -> PathBuf {
            self.0.join("woom.json")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            if self.0.is_dir() {
                let _ = std::fs::remove_dir_all(&self.0);
            } else {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    async fn room_with_owner(store: &Store) -> String {
        store.create_room("owner").await.unwrap().room_id
    }

    fn legacy_duration_data() -> serde_json::Value {
        serde_json::json!({
            "version": 4,
            "rooms": {
                "123-456-789": {
                    "roomId": "123-456-789",
                    "owner": "owner",
                    "topic": "",
                    "password": "",
                    "locked": false,
                    "presenter": "",
                    "muteAllAt": 0,
                    "createdAt": 1
                }
            },
            "meetings": {
                "ended": {
                    "meetingNo": "ended",
                    "roomId": "123-456-789",
                    "startedAt": 10,
                    "endedAt": 25,
                    "maxConcurrent": 2
                },
                "active": {
                    "meetingNo": "active",
                    "roomId": "123-456-789",
                    "startedAt": 20,
                    "endedAt": null,
                    "maxConcurrent": 1
                },
                "alreadyMigrated": {
                    "meetingNo": "alreadyMigrated",
                    "roomId": "123-456-789",
                    "startedAt": 30,
                    "durationSecs": 12,
                    "endedAt": 999,
                    "maxConcurrent": 1
                }
            },
            "current": { "123-456-789": "active" },
            "participants": {
                "ended": [],
                "active": [{
                    "userId": "owner",
                    "name": "Owner",
                    "role": "owner",
                    "joinAt": 20,
                    "leaveAt": null
                }]
            },
            "messages": {},
            "recordings": {
                "ended": [{
                    "streamId": "camera",
                    "kind": "video",
                    "userId": "owner",
                    "name": "Owner",
                    "recordDir": "camera/1",
                    "startedAt": 11,
                    "endedAt": 19
                }],
                "active": [{
                    "streamId": "screen",
                    "kind": "video",
                    "userId": "owner",
                    "name": "Owner",
                    "recordDir": "screen/1",
                    "startedAt": 21,
                    "endedAt": null
                }]
            },
            "records": [{
                "meetingNo": "archived",
                "roomId": "123-456-789",
                "startedAt": 2,
                "endedAt": 8,
                "maxConcurrent": 1,
                "participants": [],
                "messages": [],
                "recordings": [{
                    "streamId": "old",
                    "kind": "video",
                    "userId": "owner",
                    "name": "Owner",
                    "recordDir": "old/1",
                    "startedAt": 3,
                    "endedAt": 7
                }]
            }]
        })
    }

    async fn assert_legacy_durations(store: &Store) {
        let guard = store.inner.read().await;
        assert_eq!(guard.data.meetings["ended"].duration_secs, Some(15));
        assert_eq!(guard.data.meetings["active"].duration_secs, None);
        assert_eq!(
            guard.data.meetings["alreadyMigrated"].duration_secs,
            Some(12)
        );
        assert_eq!(guard.data.recordings["ended"][0].duration_secs, Some(8));
        assert_eq!(guard.data.recordings["active"][0].duration_secs, None);
        assert_eq!(guard.data.records[0].duration_secs, 6);
        assert_eq!(guard.data.records[0].recordings[0].duration_secs, Some(4));
    }

    #[tokio::test]
    async fn legacy_ended_at_fields_are_migrated_on_open() {
        let directory = TestDir::new();
        let path = directory.data_file();
        tokio::fs::write(
            &path,
            serde_json::to_vec_pretty(&legacy_duration_data()).unwrap(),
        )
        .await
        .unwrap();

        let store = Store::open(&path).await.unwrap();
        assert_legacy_durations(&store).await;

        store.create_room("owner").await.unwrap();
        let on_disk: serde_json::Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        assert_eq!(on_disk["meetings"]["ended"]["durationSecs"], 15);
        assert!(on_disk["meetings"]["ended"].get("endedAt").is_none());
        assert_eq!(on_disk["meetings"]["alreadyMigrated"]["durationSecs"], 12);
        assert!(on_disk["meetings"]["alreadyMigrated"]
            .get("endedAt")
            .is_none());
        assert_eq!(
            on_disk["meetings"]["active"]["durationSecs"],
            serde_json::Value::Null
        );
        assert!(on_disk["meetings"]["active"].get("endedAt").is_none());
        assert_eq!(on_disk["recordings"]["ended"][0]["durationSecs"], 8);
        assert!(on_disk["recordings"]["ended"][0].get("endedAt").is_none());
        assert_eq!(on_disk["records"][0]["durationSecs"], 6);
        assert!(on_disk["records"][0].get("endedAt").is_none());
        assert_eq!(on_disk["records"][0]["recordings"][0]["durationSecs"], 4);
        assert!(on_disk["records"][0]["recordings"][0]
            .get("endedAt")
            .is_none());
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn postgres_legacy_ended_at_fields_are_migrated_on_refresh() {
        let url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
        let store = Store::connect(&url).await.unwrap();
        let mut payload = serde_json::to_value(StoredInner::default()).unwrap();
        payload["data"] = legacy_duration_data();
        query("UPDATE woom_state SET payload = $1, version = version + 1 WHERE id = 1")
            .bind(payload)
            .execute(store.postgres.as_ref().unwrap())
            .await
            .unwrap();
        store.refresh().await.unwrap();
        assert_legacy_durations(&store).await;

        store.create_room("owner").await.unwrap();
        let row = query("SELECT payload FROM woom_state WHERE id = 1")
            .fetch_one(store.postgres.as_ref().unwrap())
            .await
            .unwrap();
        let stored: serde_json::Value = row.get("payload");
        let stored_data = &stored["data"];
        assert_eq!(stored_data["meetings"]["ended"]["durationSecs"], 15);
        assert!(stored_data["meetings"]["ended"].get("endedAt").is_none());
        assert_eq!(
            stored_data["meetings"]["alreadyMigrated"]["durationSecs"],
            12
        );
        assert!(stored_data["meetings"]["alreadyMigrated"]
            .get("endedAt")
            .is_none());
        assert_eq!(
            stored_data["meetings"]["active"]["durationSecs"],
            serde_json::Value::Null
        );
        assert!(stored_data["meetings"]["active"].get("endedAt").is_none());
        assert_eq!(stored_data["recordings"]["ended"][0]["durationSecs"], 8);
        assert!(stored_data["recordings"]["ended"][0]
            .get("endedAt")
            .is_none());
        assert_eq!(stored_data["records"][0]["durationSecs"], 6);
        assert!(stored_data["records"][0].get("endedAt").is_none());
        assert_eq!(
            stored_data["records"][0]["recordings"][0]["durationSecs"],
            4
        );
        assert!(stored_data["records"][0]["recordings"][0]
            .get("endedAt")
            .is_none());
    }

    #[tokio::test]
    async fn ai_settings_and_audit_survive_restart_and_archive() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let store = Store::open(&path).await.unwrap();
        let room = store
            .create_room_with_ai(
                "owner",
                woom_ai::Selection {
                    correction: "off".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .join(&room.room_id, "owner", None, None)
            .await
            .unwrap();
        let meeting = store
            .room_state(&room.room_id)
            .await
            .unwrap()
            .meeting
            .unwrap();
        store
            .set_ai(
                &room.room_id,
                "owner",
                &meeting.meeting_no,
                1,
                Default::default(),
            )
            .await
            .unwrap();
        drop(store);
        let store = Store::open(&path).await.unwrap();
        let current = store
            .room_state(&room.room_id)
            .await
            .unwrap()
            .meeting
            .unwrap();
        assert_eq!(current.ai_version, 2);
        assert_eq!(current.ai_history.len(), 2);
        assert_eq!(current.ai_history[0].ai.correction, "off");
        store.end(&room.room_id, "owner").await.unwrap();
        drop(store);
        let store = Store::open(&path).await.unwrap();
        let record = store
            .record_by_meeting_no(&meeting.meeting_no)
            .await
            .unwrap();
        assert_eq!(record.ai_version, 2);
        assert_eq!(record.ai_history.len(), 2);
        assert_eq!(record.ai, current.ai);
    }

    #[tokio::test]
    async fn concurrent_first_join_creates_one_meeting() {
        let store = Arc::new(Store::memory());
        let room_id = room_with_owner(&store).await;
        let mut tasks = Vec::new();
        for index in 0..24 {
            let store = store.clone();
            let room_id = room_id.clone();
            tasks.push(tokio::spawn(async move {
                store
                    .join(&room_id, &format!("user-{index}"), None, None)
                    .await
                    .unwrap()
                    .value
                    .meeting_no
            }));
        }
        let mut meeting_nos = Vec::new();
        for task in tasks {
            meeting_nos.push(task.await.unwrap());
        }
        meeting_nos.sort();
        meeting_nos.dedup();
        assert_eq!(meeting_nos.len(), 1);
        let inner = store.inner.read().await;
        assert_eq!(inner.data.meetings.len(), 1);
        assert_eq!(inner.data.meetings[&meeting_nos[0]].max_concurrent, 24);
    }

    #[tokio::test]
    async fn end_leave_and_kick_are_idempotent_and_archive_once() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        store.join(&room_id, "owner", None, None).await.unwrap();
        store.join(&room_id, "guest", None, None).await.unwrap();
        store.kick(&room_id, "owner", "guest").await.unwrap();
        assert!(store
            .kick(&room_id, "owner", "guest")
            .await
            .unwrap()
            .event
            .is_none());
        store.leave(&room_id, "guest", None).await.unwrap();
        store.end(&room_id, "owner").await.unwrap();
        assert!(store.end(&room_id, "owner").await.unwrap().event.is_none());
        assert_eq!(
            store
                .records_for_room(&room_id, "owner")
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(store.snapshot(&room_id).await.unwrap().meeting_no.is_none());
    }

    #[tokio::test]
    async fn meeting_lifecycles_include_durations_for_leave_kick_and_timeout() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let started = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .event
            .unwrap()
            .meeting
            .unwrap();
        assert_eq!(started.kind, crate::events::MeetingLifecycleKind::Started);
        assert!(started.duration_secs.is_none());

        let ended = store
            .leave(&room_id, "owner", None)
            .await
            .unwrap()
            .event
            .unwrap()
            .meeting
            .unwrap();
        assert_eq!(ended.kind, crate::events::MeetingLifecycleKind::Ended);
        let duration = ended.duration_secs.unwrap();
        assert!(duration >= 0);
        assert_eq!(
            store
                .record_by_meeting_no(&ended.meeting_id)
                .await
                .unwrap()
                .duration_secs,
            duration
        );

        store.join(&room_id, "owner", None, None).await.unwrap();
        store.join(&room_id, "guest", None, None).await.unwrap();
        store.leave(&room_id, "owner", None).await.unwrap();
        let kicked = store
            .kick(&room_id, "owner", "guest")
            .await
            .unwrap()
            .event
            .unwrap()
            .meeting
            .unwrap();
        assert_eq!(kicked.kind, crate::events::MeetingLifecycleKind::Ended);
        assert!(kicked.duration_secs.is_some());

        store.join(&room_id, "owner", None, None).await.unwrap();
        let events = store.sweep(now_secs() + 3601, 45, 3600).await.unwrap();
        let timed_out = events
            .into_iter()
            .find_map(|event| event.meeting)
            .expect("timeout should end the meeting");
        assert_eq!(timed_out.kind, crate::events::MeetingLifecycleKind::Ended);
        assert!(timed_out.duration_secs.is_some());
    }

    #[tokio::test]
    async fn owner_leaves_and_rejoins_without_ending_the_meeting() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        store.join(&room_id, "owner", None, None).await.unwrap();
        store.join(&room_id, "guest", None, None).await.unwrap();

        // The owner leaving does not end the meeting; it runs without a
        // manager until the owner returns.
        let event = store
            .leave(&room_id, "owner", None)
            .await
            .unwrap()
            .event
            .unwrap();
        assert!(event.meeting.is_none());
        assert!(store.snapshot(&room_id).await.unwrap().meeting_no.is_some());

        let rejoined = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        assert_eq!(rejoined.role, Role::Owner);
        assert!(store.snapshot(&room_id).await.unwrap().meeting_no.is_some());

        // The meeting ends when the last participant leaves.
        store.leave(&room_id, "owner", None).await.unwrap();
        let ended = store
            .leave(&room_id, "guest", None)
            .await
            .unwrap()
            .event
            .unwrap()
            .meeting
            .unwrap();
        assert_eq!(ended.kind, crate::events::MeetingLifecycleKind::Ended);
        let record = store.record_by_meeting_no(&ended.meeting_id).await.unwrap();
        assert_eq!(record.participants.len(), 2);
        assert!(record.participants.iter().all(|p| p.leave_at.is_some()));
    }

    #[tokio::test]
    async fn owner_timeout_keeps_the_meeting_running() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let owner = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        store.join(&room_id, "guest", None, None).await.unwrap();

        // Backdate the owner's stream so only the owner sweeps out.
        store
            .inner
            .write()
            .await
            .stream_last_seen
            .insert((owner.meeting_no.clone(), owner.stream_id.clone()), 0);
        let events = store.sweep(now_secs(), 45, 60).await.unwrap();
        assert!(events.iter().all(|event| event.meeting.is_none()));
        assert!(store.snapshot(&room_id).await.unwrap().meeting_no.is_some());
    }

    #[tokio::test]
    async fn field_updates_and_mute_do_not_overwrite_each_other() {
        let store = Arc::new(Store::memory());
        let room_id = room_with_owner(&store).await;
        let first = {
            let store = store.clone();
            let room_id = room_id.clone();
            tokio::spawn(async move {
                store
                    .update_room(
                        &room_id,
                        "owner",
                        RoomPatch {
                            topic: Some("topic".to_string()),
                            password: Some("password".to_string()),
                            ..RoomPatch::default()
                        },
                    )
                    .await
            })
        };
        let second = {
            let store = store.clone();
            let room_id = room_id.clone();
            tokio::spawn(async move {
                store
                    .update_room(
                        &room_id,
                        "owner",
                        RoomPatch {
                            locked: Some(true),
                            presenter: Some("presenter".to_string()),
                            ..RoomPatch::default()
                        },
                    )
                    .await
            })
        };
        let mute = {
            let store = store.clone();
            let room_id = room_id.clone();
            tokio::spawn(async move { store.mute(&room_id, "owner").await })
        };
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        mute.await.unwrap().unwrap();
        let room = store.room_state(&room_id).await.unwrap().room;
        assert_eq!(room.topic, "topic");
        assert_eq!(room.password, "password");
        assert!(room.locked);
        assert_eq!(room.presenter, "presenter");
        assert!(room.mute_all_at > 0);
    }

    #[tokio::test]
    async fn concurrent_join_and_end_never_reopen_an_ended_meeting() {
        for _ in 0..16 {
            let store = Arc::new(Store::memory());
            let room_id = room_with_owner(&store).await;
            store.join(&room_id, "owner", None, None).await.unwrap();
            let barrier = Arc::new(tokio::sync::Barrier::new(3));
            let joining = {
                let store = store.clone();
                let room_id = room_id.clone();
                let barrier = barrier.clone();
                tokio::spawn(async move {
                    barrier.wait().await;
                    store.join(&room_id, "guest", None, None).await.unwrap();
                })
            };
            let ending = {
                let store = store.clone();
                let room_id = room_id.clone();
                let barrier = barrier.clone();
                tokio::spawn(async move {
                    barrier.wait().await;
                    store.end(&room_id, "owner").await.unwrap();
                })
            };
            barrier.wait().await;
            joining.await.unwrap();
            ending.await.unwrap();

            let inner = store.inner.read().await;
            let mut ended = 0;
            for (meeting_no, meeting) in &inner.data.meetings {
                let is_current = inner.data.current.get(&room_id) == Some(meeting_no);
                assert_eq!(is_current, meeting.duration_secs.is_none());
                if meeting.duration_secs.is_some() {
                    ended += 1;
                    assert!(inner.data.participants[meeting_no]
                        .iter()
                        .all(|participant| participant.leave_at.is_some()));
                }
            }
            assert_eq!(inner.data.records.len(), ended);
        }
    }

    #[tokio::test]
    async fn screen_presence_keeps_first_started_stamp() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let joined = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        let screen = store
            .register_screen(&room_id, "owner", &joined.stream_id)
            .await
            .unwrap()
            .value
            .stream_id;
        let sharing = Presence::default;

        store
            .set_presence(&room_id, "owner", Some(&screen), false, false, sharing())
            .await
            .unwrap();
        let started = store.snapshot(&room_id).await.unwrap().streams[&screen].screen_at;
        assert!(started > 0, "screen share is stamped");

        // heartbeats keep the first stamp
        store
            .set_presence(&room_id, "owner", Some(&screen), false, false, sharing())
            .await
            .unwrap();
        assert_eq!(
            store.snapshot(&room_id).await.unwrap().streams[&screen].screen_at,
            started
        );

        // stopping the share (the screen stream leaves) clears the stamp
        store.leave(&room_id, "owner", Some(&screen)).await.unwrap();
        assert!(!store
            .snapshot(&room_id)
            .await
            .unwrap()
            .streams
            .contains_key(&screen));

        // sharing again starts a fresh stamp
        store
            .register_screen(&room_id, "owner", &joined.stream_id)
            .await
            .unwrap();
        store
            .set_presence(&room_id, "owner", Some(&screen), false, false, sharing())
            .await
            .unwrap();
        let restarted = store.snapshot(&room_id).await.unwrap().streams[&screen].screen_at;
        assert!(restarted >= started);

        // a second simultaneous share gets a strictly newer stamp even within
        // the same millisecond, and heartbeats on the earlier share keep its stamp
        let guest = store
            .join(&room_id, "guest", None, None)
            .await
            .unwrap()
            .value;
        let guest_screen = store
            .register_screen(&room_id, "guest", &guest.stream_id)
            .await
            .unwrap()
            .value
            .stream_id;
        store
            .set_presence(
                &room_id,
                "guest",
                Some(&guest_screen),
                false,
                false,
                sharing(),
            )
            .await
            .unwrap();
        let guest_started =
            store.snapshot(&room_id).await.unwrap().streams[&guest_screen].screen_at;
        assert!(guest_started > restarted);
        store
            .set_presence(&room_id, "owner", Some(&screen), false, false, sharing())
            .await
            .unwrap();
        assert_eq!(
            store.snapshot(&room_id).await.unwrap().streams[&screen].screen_at,
            restarted
        );
    }

    #[tokio::test]
    async fn presence_screen_flag_is_derived_from_registered_kind() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let joined = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        let screen = store
            .register_screen(&room_id, "owner", &joined.stream_id)
            .await
            .unwrap()
            .value
            .stream_id;

        // A camera stream gets no share stamp.
        store
            .set_presence(
                &room_id,
                "owner",
                Some(&joined.stream_id),
                false,
                false,
                Presence::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            store.snapshot(&room_id).await.unwrap().streams[&joined.stream_id].screen_at,
            0
        );

        // A screen stream is reported as sharing without any client flag.
        store
            .set_presence(
                &room_id,
                "owner",
                Some(&screen),
                false,
                false,
                Presence::default(),
            )
            .await
            .unwrap();
        let presence = store.snapshot(&room_id).await.unwrap().streams[&screen].clone();
        assert!(presence.screen_at > 0);
    }

    #[tokio::test]
    async fn presence_stamps_audio_video_transitions() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let joined = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        let stream = joined.stream_id.as_str();
        let stamps = async || {
            let presence = store.snapshot(&room_id).await.unwrap().streams[stream].clone();
            (presence.audio_at, presence.video_at)
        };

        store
            .set_presence(
                &room_id,
                "owner",
                Some(stream),
                true,
                false,
                Presence::default(),
            )
            .await
            .unwrap();
        let (audio_on, video_off) = stamps().await;
        assert!(audio_on > 0 && video_off == 0);

        // heartbeats keep the first stamp
        store
            .set_presence(
                &room_id,
                "owner",
                Some(stream),
                true,
                true,
                Presence::default(),
            )
            .await
            .unwrap();
        let (audio_kept, video_on) = stamps().await;
        assert_eq!(audio_kept, audio_on);
        assert!(video_on > 0);

        // turning off clears the stamp
        store
            .set_presence(
                &room_id,
                "owner",
                Some(stream),
                false,
                true,
                Presence::default(),
            )
            .await
            .unwrap();
        let (audio_off, video_kept) = stamps().await;
        assert_eq!(audio_off, 0);
        assert_eq!(video_kept, video_on);

        // turning back on mints a fresh stamp
        store
            .set_presence(
                &room_id,
                "owner",
                Some(stream),
                true,
                true,
                Presence::default(),
            )
            .await
            .unwrap();
        let (audio_again, _) = stamps().await;
        assert!(audio_again >= audio_on);
    }

    #[tokio::test]
    async fn presenter_gate_uses_registered_kind_not_client_flag() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let guest = store
            .join(&room_id, "guest", None, None)
            .await
            .unwrap()
            .value;
        let screen = store
            .register_screen(&room_id, "guest", &guest.stream_id)
            .await
            .unwrap()
            .value
            .stream_id;
        // The owner appoints a presenter after the guest's share exists.
        store
            .update_room(
                &room_id,
                "owner",
                RoomPatch {
                    presenter: Some("owner".to_string()),
                    ..RoomPatch::default()
                },
            )
            .await
            .unwrap();
        // Claiming the screen stream is not a screen must not bypass the gate.
        let result = store
            .set_presence(
                &room_id,
                "guest",
                Some(&screen),
                false,
                false,
                Presence::default(),
            )
            .await;
        assert!(matches!(result, Err(StoreError::Forbidden)));
    }

    #[tokio::test]
    async fn caption_rooms_excludes_screen_streams_even_with_claimed_audio() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let joined = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        let screen = store
            .register_screen(&room_id, "owner", &joined.stream_id)
            .await
            .unwrap()
            .value
            .stream_id;
        store
            .set_presence(
                &room_id,
                "owner",
                Some(&joined.stream_id),
                true,
                false,
                Presence::default(),
            )
            .await
            .unwrap();
        store
            .set_presence(
                &room_id,
                "owner",
                Some(&screen),
                true,
                false,
                Presence::default(),
            )
            .await
            .unwrap();
        assert!(store.snapshot(&room_id).await.unwrap().streams[&screen].audio_at > 0);
        let rooms = store.caption_rooms().await;
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].speakers.len(), 1);
        assert_eq!(rooms[0].speakers[0].stream_id, joined.stream_id);
    }

    #[tokio::test]
    async fn presence_without_stream_id_targets_camera_not_trailing_screen() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let joined = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        let screen = store
            .register_screen(&room_id, "owner", &joined.stream_id)
            .await
            .unwrap()
            .value
            .stream_id;
        store
            .set_presence(
                &room_id,
                "owner",
                Some(&screen),
                false,
                true,
                Presence::default(),
            )
            .await
            .unwrap();
        store
            .set_presence(&room_id, "owner", None, true, false, Presence::default())
            .await
            .unwrap();
        let streams = store.snapshot(&room_id).await.unwrap().streams;
        assert!(streams[&joined.stream_id].audio_at > 0);
        assert_eq!(streams[&joined.stream_id].screen_at, 0);
        assert_eq!(streams[&screen].audio_at, 0);
        assert!(streams[&screen].screen_at > 0);
    }

    #[tokio::test]
    async fn presence_expiry_is_separate_from_participant_reaping() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        store.join(&room_id, "owner", None, None).await.unwrap();
        store
            .set_presence(&room_id, "owner", None, false, false, Presence::default())
            .await
            .unwrap();
        let now = now_secs();
        let events = store.sweep(now + 46, 45, 3600).await.unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].snapshot_ref().unwrap().streams.is_empty());
        assert!(store.is_active(&room_id, "owner").await);
        let events = store.sweep(now + 3601, 45, 3600).await.unwrap();
        assert_eq!(events.len(), 1);
        assert!(!store.is_active(&room_id, "owner").await);
        assert_eq!(
            store
                .records_for_room(&room_id, "owner")
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn persistence_survives_restart_but_presence_does_not() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let store = Store::open(&path).await.unwrap();
        let room_id = room_with_owner(&store).await;
        store
            .update_room(
                &room_id,
                "owner",
                RoomPatch {
                    password: Some("secret".to_string()),
                    ..RoomPatch::default()
                },
            )
            .await
            .unwrap();
        store.join(&room_id, "owner", None, None).await.unwrap();
        store
            .set_presence(&room_id, "owner", None, false, false, Presence::default())
            .await
            .unwrap();
        let before_heartbeat = tokio::fs::read(&path).await.unwrap();
        store
            .set_presence(&room_id, "owner", None, false, false, Presence::default())
            .await
            .unwrap();
        assert_eq!(before_heartbeat, tokio::fs::read(&path).await.unwrap());
        store
            .add_message(&room_id, "owner", "hello".to_string())
            .await
            .unwrap();
        drop(store);

        let reopened = Store::open(&path).await.unwrap();
        let state = reopened.room_state(&room_id).await.unwrap();
        assert_eq!(state.room.password, "secret");
        assert!(state.meeting.is_some());
        assert!(state.streams.is_empty());
        assert!(reopened.is_active(&room_id, "owner").await);
        assert_eq!(
            reopened.snapshot(&room_id).await.unwrap().messages[0].content,
            "hello"
        );
        reopened.end(&room_id, "owner").await.unwrap();
        drop(reopened);

        let reopened = Store::open(&path).await.unwrap();
        let state = reopened.room_state(&room_id).await.unwrap();
        assert!(state.meeting.is_none());
        let records = reopened.records_for_room(&room_id, "owner").await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].messages[0].content, "hello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn corrupt_and_unknown_version_files_fail_fast() {
        let directory = TestDir::new();
        let path = directory.data_file();
        tokio::fs::write(&path, b"not json").await.unwrap();
        assert!(matches!(Store::open(&path).await, Err(StoreError::Json(_))));
        for version in [0, DATA_VERSION + 1, 99] {
            let bytes = format!(r#"{{"version":{version}}}"#);
            tokio::fs::write(&path, bytes.as_bytes()).await.unwrap();
            assert!(
                matches!(Store::open(&path).await, Err(StoreError::InvalidData(_))),
                "version {version} must be rejected"
            );
        }
        for version in [1, 2, 3, DATA_VERSION] {
            let bytes = format!(r#"{{"version":{version}}}"#);
            tokio::fs::write(&path, bytes.as_bytes()).await.unwrap();
            assert!(
                Store::open(&path).await.is_ok(),
                "version {version} must be accepted"
            );
        }
    }

    #[tokio::test]
    async fn version_one_files_are_upgraded_and_captions_default_to_empty() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let version_one = serde_json::json!({
            "version": 1,
            "rooms": {
                "123-456-789": {
                    "roomId": "123-456-789",
                    "owner": "owner",
                    "topic": "",
                    "password": "",
                    "locked": false,
                    "presenter": "",
                    "muteAllAt": 0,
                    "createdAt": 1
                }
            },
            "records": [{
                "meetingNo": "meeting-1",
                "roomId": "123-456-789",
                "startedAt": 1,
                "durationSecs": 1,
                "maxConcurrent": 1,
                "participants": [{
                    "userId": "owner",
                    "name": "owner",
                    "role": "owner",
                    "joinAt": 1,
                    "leaveAt": 2
                }],
                "messages": [{
                    "id": "message-1",
                    "userId": "owner",
                    "name": "owner",
                    "content": "hello",
                    "ts": 1
                }]
            }]
        });
        tokio::fs::write(&path, serde_json::to_vec_pretty(&version_one).unwrap())
            .await
            .unwrap();

        let store = Store::open(&path).await.unwrap();
        assert!(store.inner.read().await.data.captions.is_empty());
        let records = store
            .records_for_room("123-456-789", "owner")
            .await
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].messages[0].content, "hello");
        assert!(records[0].captions.is_empty());
        assert!(records[0].minutes.is_empty());
        assert!(records[0].polished_transcript.is_empty());
        assert_eq!(records[0].audio_transcription_status, "idle");
        assert!(records[0].audio_transcript.is_empty());

        store.create_room("owner").await.unwrap();
        let on_disk: serde_json::Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        assert_eq!(on_disk["version"], DATA_VERSION);
    }

    #[tokio::test]
    async fn version_two_files_are_upgraded_preserving_captions() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let version_two = serde_json::json!({
            "version": 2,
            "rooms": {
                "123-456-789": {
                    "roomId": "123-456-789",
                    "owner": "owner",
                    "topic": "",
                    "password": "",
                    "locked": false,
                    "presenter": "",
                    "muteAllAt": 0,
                    "createdAt": 1
                }
            },
            "captions": {},
            "records": [{
                "meetingNo": "meeting-1",
                "roomId": "123-456-789",
                "startedAt": 1,
                "durationSecs": 1,
                "maxConcurrent": 1,
                "participants": [{
                    "userId": "owner",
                    "name": "owner",
                    "role": "owner",
                    "joinAt": 1,
                    "leaveAt": 2
                }],
                "messages": [],
                "captions": [{
                    "id": "segment-1",
                    "userId": "owner",
                    "name": "owner",
                    "text": "hello world",
                    "isFinal": true,
                    "ts": 1
                }]
            }]
        });
        tokio::fs::write(&path, serde_json::to_vec_pretty(&version_two).unwrap())
            .await
            .unwrap();

        let store = Store::open(&path).await.unwrap();
        let records = store
            .records_for_room("123-456-789", "owner")
            .await
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].captions.len(), 1);
        assert_eq!(records[0].captions[0].text, "hello world");
        assert!(records[0].minutes.is_empty());
        assert!(records[0].polished_transcript.is_empty());

        store.create_room("owner").await.unwrap();
        let on_disk: serde_json::Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        assert_eq!(on_disk["version"], DATA_VERSION);
    }

    #[tokio::test]
    async fn record_artifacts_are_saved_and_survive_reopen() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let store = Store::open(&path).await.unwrap();
        let room_id = room_with_owner(&store).await;
        let meeting_no = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value
            .meeting_no;
        store.end(&room_id, "owner").await.unwrap();

        assert!(matches!(
            store
                .save_record_artifact(
                    &room_id,
                    "no-such-meeting",
                    RecordArtifact::Minutes,
                    "minutes".to_string(),
                    0,
                )
                .await,
            Err(StoreError::NotFound)
        ));
        store
            .save_record_artifact(
                &room_id,
                &meeting_no,
                RecordArtifact::Minutes,
                "first minutes".to_string(),
                0,
            )
            .await
            .unwrap();
        store
            .save_record_artifact(
                &room_id,
                &meeting_no,
                RecordArtifact::Minutes,
                "better minutes".to_string(),
                0,
            )
            .await
            .unwrap();
        store
            .save_record_artifact(
                &room_id,
                &meeting_no,
                RecordArtifact::PolishedTranscript,
                "polished transcript".to_string(),
                0,
            )
            .await
            .unwrap();
        store
            .update_audio_transcription(
                &room_id,
                &meeting_no,
                "completed",
                Some("audio transcript".to_string()),
                None,
                None,
            )
            .await
            .unwrap();
        let records = store.records_for_room(&room_id, "owner").await.unwrap();
        assert!(records[0].minutes.is_empty());
        assert!(records[0].polished_transcript.is_empty());
        assert_eq!(records[0].audio_transcription_status, "completed");
        assert_eq!(records[0].audio_transcript, "audio transcript");
        drop(store);

        let reopened = Store::open(&path).await.unwrap();
        let records = reopened.records_for_room(&room_id, "owner").await.unwrap();
        assert!(records[0].minutes.is_empty());
        assert!(records[0].polished_transcript.is_empty());
        assert_eq!(records[0].audio_transcription_status, "completed");
        assert_eq!(records[0].audio_transcript, "audio transcript");
    }

    #[tokio::test]
    async fn transcript_updates_invalidate_artifacts_and_reject_inflight_old_generations() {
        let store = Store::memory();
        let room = room_with_owner(&store).await;
        let no = store
            .join(&room, "owner", None, None)
            .await
            .unwrap()
            .value
            .meeting_no;
        store.end(&room, "owner").await.unwrap();
        store
            .save_record_artifact(&room, &no, RecordArtifact::Minutes, "old minutes".into(), 0)
            .await
            .unwrap();
        store
            .save_record_artifact(
                &room,
                &no,
                RecordArtifact::PolishedTranscript,
                "old cleanup".into(),
                0,
            )
            .await
            .unwrap();
        store
            .update_audio_transcription(
                &room,
                &no,
                "completed",
                Some("better transcript".into()),
                None,
                None,
            )
            .await
            .unwrap();
        let record = store.record_for_minutes(&room, &no, "owner").await.unwrap();
        assert_eq!(record.transcript_revision, 1);
        assert!(record.minutes.is_empty() && record.polished_transcript.is_empty());
        assert!(store
            .save_record_artifact(
                &room,
                &no,
                RecordArtifact::Minutes,
                "late old result".into(),
                0
            )
            .await
            .is_err());
        store
            .save_record_artifact(&room, &no, RecordArtifact::Minutes, "new minutes".into(), 1)
            .await
            .unwrap();
        store
            .update_audio_transcription(&room, &no, "processing", None, None, None)
            .await
            .unwrap();
        store
            .update_audio_transcription(
                &room,
                &no,
                "failed",
                None,
                Some("retry failed".into()),
                None,
            )
            .await
            .unwrap();
        let record = store.record_for_minutes(&room, &no, "owner").await.unwrap();
        assert_eq!(record.audio_transcript, "better transcript");
        assert_eq!(record.minutes, "new minutes");
        assert_eq!(record.transcript_revision, 1);
    }

    #[tokio::test]
    async fn delete_record_removes_permanently_and_survives_reopen() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let store = Store::open(&path).await.unwrap();
        let room_id = room_with_owner(&store).await;
        let first = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value
            .meeting_no;
        store.end(&room_id, "owner").await.unwrap();
        let second = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value
            .meeting_no;
        store.end(&room_id, "owner").await.unwrap();

        let all = store.all_records().await;
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|record| record.meeting_no == first));
        assert!(all.iter().any(|record| record.meeting_no == second));
        assert!(all
            .windows(2)
            .all(|pair| pair[0].started_at >= pair[1].started_at));
        assert_eq!(
            store.record_by_meeting_no(&first).await.unwrap().meeting_no,
            first
        );
        assert!(matches!(
            store.record_by_meeting_no("no-such-meeting").await,
            Err(StoreError::NotFound)
        ));

        store.delete_record(&first).await.unwrap();
        assert!(matches!(
            store.delete_record(&first).await,
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            store.record_by_meeting_no(&first).await,
            Err(StoreError::NotFound)
        ));
        assert_eq!(
            store
                .record_by_meeting_no(&second)
                .await
                .unwrap()
                .meeting_no,
            second
        );
        drop(store);

        let reopened = Store::open(&path).await.unwrap();
        let all = reopened.all_records().await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].meeting_no, second);
    }

    #[tokio::test]
    async fn recording_entries_archive_with_the_meeting() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let store = Store::open(&path).await.unwrap();
        let room_id = room_with_owner(&store).await;
        let meeting_no = store
            .join(&room_id, "owner", None, None)
            .await
            .unwrap()
            .value
            .meeting_no;

        // Only the owner can toggle recording, and only during a meeting.
        assert!(matches!(
            store.set_recording(&room_id, "someone-else", true).await,
            Err(StoreError::Forbidden)
        ));
        let command = store.set_recording(&room_id, "owner", true).await.unwrap();
        assert!(command.value);
        assert!(command.event.is_some());
        // Toggling to the current state still publishes but reports no change.
        assert!(
            !store
                .set_recording(&room_id, "owner", true)
                .await
                .unwrap()
                .value
        );
        assert!(store
            .snapshot(&room_id)
            .await
            .unwrap()
            .recording_at
            .is_some());

        // Entries dedupe per open stream and recording kind.
        let entry = |stream: &str| RecordingInfo {
            stream_id: stream.to_string(),
            kind: RecordingKind::Video,
            minutes: false,
            transcription_only: false,
            user_id: "owner".to_string(),
            name: "owner".to_string(),
            record_dir: format!("{stream}/1762842203"),
            started_at: 1,
            duration_secs: None,
        };
        store
            .add_recording_entry(&meeting_no, entry("s1"))
            .await
            .unwrap();
        store
            .add_recording_entry(&meeting_no, entry("s1"))
            .await
            .unwrap();
        store
            .add_recording_entry(&meeting_no, entry("s2"))
            .await
            .unwrap();
        assert_eq!(store.meeting_recordings(&meeting_no).await.len(), 2);

        // Stopping recording closes open entries; the flag clears.
        store.set_recording(&room_id, "owner", false).await.unwrap();
        for stream in ["s1", "s2"] {
            store
                .finish_recording_entry(&meeting_no, stream, now_secs())
                .await
                .unwrap();
        }
        assert!(store
            .meeting_recordings(&meeting_no)
            .await
            .iter()
            .all(|entry| entry.duration_secs.is_some()));
        assert!(store
            .snapshot(&room_id)
            .await
            .unwrap()
            .recording_at
            .is_none());

        // Archiving moves the entries onto the record.
        store.end(&room_id, "owner").await.unwrap();
        assert!(store.meeting_recordings(&meeting_no).await.is_empty());
        let record = store.record_by_meeting_no(&meeting_no).await.unwrap();
        assert_eq!(record.recordings.len(), 2);
        assert!(record
            .recordings
            .iter()
            .all(|entry| entry.duration_secs.is_some()));
        drop(store);

        let reopened = Store::open(&path).await.unwrap();
        let record = reopened.record_by_meeting_no(&meeting_no).await.unwrap();
        assert_eq!(record.recordings.len(), 2);
        assert_eq!(record.recordings[0].record_dir, "s1/1762842203");

        // Admin deletion removes individual entries from the archive.
        reopened
            .delete_recording_entry(&meeting_no, "s1/1762842203")
            .await
            .unwrap();
        assert!(matches!(
            reopened
                .delete_recording_entry(&meeting_no, "s1/1762842203")
                .await,
            Err(StoreError::NotFound)
        ));
        let record = reopened.record_by_meeting_no(&meeting_no).await.unwrap();
        assert_eq!(record.recordings.len(), 1);
        assert_eq!(record.recordings[0].record_dir, "s2/1762842203");
    }

    #[tokio::test]
    async fn final_captions_are_persisted_and_archived_partials_are_not() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let store = Store::open(&path).await.unwrap();
        let room_id = room_with_owner(&store).await;
        store.join(&room_id, "owner", None, None).await.unwrap();

        let before = tokio::fs::read(&path).await.unwrap();
        let partial = store
            .caption(&room_id, "owner", None, "draft".to_string(), false)
            .await
            .unwrap();
        assert!(partial.event.is_some());
        assert_eq!(before, tokio::fs::read(&path).await.unwrap());
        assert!(store.inner.read().await.data.captions.is_empty());

        let final_segment = store
            .caption_translated(
                &room_id,
                "owner",
                Some("segment-1".to_string()),
                "hello world".to_string(),
                HashMap::from([("en".to_string(), "hello world translation".to_string())]),
                true,
            )
            .await
            .unwrap();
        let event = final_segment.event.unwrap();
        assert!(event.payload_json().contains("\"type\":\"caption\""));
        let persisted = String::from_utf8(tokio::fs::read(&path).await.unwrap()).unwrap();
        assert!(persisted.contains("hello world"));

        let unchanged = store
            .caption(
                &room_id,
                "owner",
                Some("segment-1".to_string()),
                "hello world".to_string(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            unchanged.value.translations["en"],
            "hello world translation"
        );

        let corrected = store
            .caption(
                &room_id,
                "owner",
                Some("segment-1".to_string()),
                "hello corrected world".to_string(),
                true,
            )
            .await
            .unwrap();
        assert!(corrected.value.translations.is_empty());
        let stale = store
            .update_caption_translations(
                &room_id,
                "owner",
                "segment-1",
                "hello world",
                HashMap::from([("en".to_string(), "stale translation".to_string())]),
            )
            .await
            .unwrap();
        assert!(stale.value.is_none());
        assert!(stale.event.is_none());
        store
            .update_caption_translations(
                &room_id,
                "owner",
                "segment-1",
                "hello corrected world",
                HashMap::from([("en".to_string(), "corrected translation".to_string())]),
            )
            .await
            .unwrap();

        store.end(&room_id, "owner").await.unwrap();
        assert!(store.inner.read().await.data.captions.is_empty());
        let records = store.records_for_room(&room_id, "owner").await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].captions.len(), 1);
        assert_eq!(records[0].captions[0].id, "segment-1");
        assert_eq!(records[0].captions[0].text, "hello corrected world");
        assert_eq!(
            records[0].captions[0]
                .translations
                .get("en")
                .map(String::as_str),
            Some("corrected translation")
        );
        assert!(records[0].captions[0].is_final);
        drop(store);

        let reopened = Store::open(&path).await.unwrap();
        let records = reopened.records_for_room(&room_id, "owner").await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].captions.len(), 1);
        assert_eq!(records[0].captions[0].text, "hello corrected world");
    }

    #[tokio::test]
    async fn final_captions_are_capped_per_meeting_draining_oldest() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        store.join(&room_id, "owner", None, None).await.unwrap();
        for index in 0..MAX_CAPTIONS_PER_MEETING + 3 {
            store
                .caption(&room_id, "owner", None, format!("caption-{index}"), true)
                .await
                .unwrap();
        }
        store.leave(&room_id, "owner", None).await.unwrap();
        let records = store.records_for_room(&room_id, "owner").await.unwrap();
        assert_eq!(records.len(), 1);
        let captions = &records[0].captions;
        assert_eq!(captions.len(), MAX_CAPTIONS_PER_MEETING);
        assert_eq!(captions[0].text, "caption-3");
        assert_eq!(
            captions[MAX_CAPTIONS_PER_MEETING - 1].text,
            format!("caption-{}", MAX_CAPTIONS_PER_MEETING + 2)
        );
    }

    #[test]
    fn directory_sync_failure_after_rename_is_a_committed_write() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let mut sync_called = false;
        write_atomic_with_sync(&path, &Data::default(), |_| {
            sync_called = true;
            Err(std::io::Error::other("injected directory sync failure"))
        })
        .unwrap();
        assert!(sync_called);
        let data = serde_json::from_slice::<Data>(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(data.version, DATA_VERSION);
    }

    #[tokio::test]
    async fn failed_persistence_does_not_commit_memory() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let store = Store::open(&path).await.unwrap();
        let room_id = room_with_owner(&store).await;
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&directory.0).unwrap();
        std::fs::write(&directory.0, b"not a directory").unwrap();
        let result = store.join(&room_id, "owner", None, None).await;
        assert!(result.is_err());
        assert!(store.room_state(&room_id).await.unwrap().meeting.is_none());
    }

    #[tokio::test]
    async fn open_seeds_streams_for_legacy_active_participants() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let legacy = serde_json::json!({
            "version": DATA_VERSION,
            "rooms": {
                "123-456-789": {
                    "roomId": "123-456-789",
                    "owner": "owner",
                    "topic": "",
                    "password": "",
                    "locked": false,
                    "presenter": "",
                    "muteAllAt": 0,
                    "createdAt": 1
                }
            },
            "meetings": {
                "m1": {
                    "meetingNo": "m1",
                    "roomId": "123-456-789",
                    "startedAt": 1,
                    "durationSecs": null,
                    "maxConcurrent": 1
                }
            },
            "current": { "123-456-789": "m1" },
            "participants": {
                "m1": [
                    {
                        "userId": "owner",
                        "name": "Owner",
                        "role": "owner",
                        "joinAt": 1,
                        "leaveAt": null
                    }
                ]
            },
            "messages": {},
            "records": []
        });
        tokio::fs::write(&path, serde_json::to_vec(&legacy).unwrap())
            .await
            .unwrap();
        let store = Store::open(&path).await.unwrap();
        let state = store.room_state("123-456-789").await.unwrap();
        assert_eq!(
            state.participants[0].streams,
            vec![ParticipantStream::camera("owner".to_string())]
        );
        assert_eq!(
            store
                .whip_authorization("owner", "owner")
                .await
                .unwrap()
                .room_id,
            "123-456-789"
        );
    }

    #[tokio::test]
    async fn legacy_string_streams_migrate_to_typed_kinds() {
        let directory = TestDir::new();
        let path = directory.data_file();
        let legacy = serde_json::json!({
            "version": DATA_VERSION,
            "rooms": {
                "123-456-789": {
                    "roomId": "123-456-789",
                    "owner": "owner",
                    "topic": "",
                    "password": "",
                    "locked": false,
                    "presenter": "",
                    "muteAllAt": 0,
                    "createdAt": 1
                }
            },
            "meetings": {
                "m1": {
                    "meetingNo": "m1",
                    "roomId": "123-456-789",
                    "startedAt": 1,
                    "durationSecs": null,
                    "maxConcurrent": 1
                }
            },
            "current": { "123-456-789": "m1" },
            "participants": {
                "m1": [{
                    "userId": "owner",
                    "name": "Owner",
                    "role": "owner",
                    "joinAt": 1,
                    "leaveAt": null,
                    "streams": ["owner", "owner-screen"]
                }]
            },
            "messages": {},
            "records": []
        });
        tokio::fs::write(&path, serde_json::to_vec(&legacy).unwrap())
            .await
            .unwrap();
        let store = Store::open(&path).await.unwrap();
        let state = store.room_state("123-456-789").await.unwrap();
        assert_eq!(
            state.participants[0].streams,
            vec![
                ParticipantStream::camera("owner".to_string()),
                ParticipantStream::screen("owner-screen".to_string())
            ]
        );
    }

    #[tokio::test]
    async fn insert_if_absent_never_overwrites_a_room() {
        let store = Store::memory();
        let room_id = room_with_owner(&store).await;
        let replacement = Room {
            room_id: room_id.clone(),
            owner: "attacker".to_string(),
            ..Room::default()
        };
        assert!(!store.insert_room(replacement).await.unwrap());
        assert_eq!(
            store.room_state(&room_id).await.unwrap().room.owner,
            "owner"
        );
    }

    #[tokio::test]
    async fn publisher_loads_count_unique_streams_per_node() {
        let store = Store::memory();
        let session = |room: &str, stream: &str| MediaSession {
            user_id: "owner".into(),
            stream_id: stream.into(),
            owner_stream_id: stream.into(),
            kind: "whip".into(),
            stream_kind: StreamKind::Camera,
            room_id: room.into(),
            meeting_no: "meeting".into(),
            resource: format!("/session/{stream}"),
        };
        store
            .register_media_session("/session/a1".into(), session("room-a", "stream-a"))
            .await
            .unwrap();
        store
            .register_media_session("/session/a2".into(), session("room-a", "stream-a"))
            .await
            .unwrap();
        store
            .register_media_session("/session/b".into(), session("room-a", "stream-b"))
            .await
            .unwrap();
        store
            .register_media_session("/session/c".into(), session("room-b", "stream-c"))
            .await
            .unwrap();
        store
            .assign_room_node("room-a", None, "node-a".into())
            .await
            .unwrap();
        store
            .assign_room_node("room-b", None, "node-a".into())
            .await
            .unwrap();
        assert_eq!(store.publisher_loads().await["node-a"], 3);
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn postgres_replicas_share_commands_and_transactional_outbox() {
        let url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
        let first = Arc::new(Store::connect(&url).await.unwrap());
        let second = Arc::new(Store::connect(&url).await.unwrap());
        let room = first.create_room("owner").await.unwrap();
        second.refresh().await.unwrap();
        assert_eq!(
            second.room_state(&room.room_id).await.unwrap().room.owner,
            "owner"
        );
        // Anchor the replay cursor before the test's own writes: a database
        // that already holds outbox rows must not push them out of the
        // 1000-row window read below.
        let outbox_base = second.outbox_latest_sequence().await.unwrap();
        let meeting = first
            .join(&room.room_id, "owner", None, None)
            .await
            .unwrap()
            .value;
        second.refresh().await.unwrap();
        assert!(second.is_active(&room.room_id, "owner").await);
        first
            .add_message(&room.room_id, "owner", "shared".into())
            .await
            .unwrap();
        second.refresh().await.unwrap();
        first
            .caption(
                &room.room_id,
                "owner",
                Some("partial-1".into()),
                "partial".into(),
                false,
            )
            .await
            .unwrap();
        second.refresh().await.unwrap();
        let snapshot = second.snapshot(&room.room_id).await.unwrap();
        assert_eq!(snapshot.meeting_no, Some(meeting.meeting_no.clone()));
        assert!(snapshot.messages.iter().any(|m| m.content == "shared"));
        let session = MediaSession {
            user_id: "owner".into(),
            stream_id: "owner".into(),
            owner_stream_id: "owner".into(),
            kind: "whip".into(),
            stream_kind: StreamKind::Camera,
            room_id: room.room_id.clone(),
            meeting_no: meeting.meeting_no,
            resource: "/session/shared?resource=whip".into(),
        };
        first
            .register_media_session("/session/shared".into(), session.clone())
            .await
            .unwrap();
        second.refresh().await.unwrap();
        assert_eq!(second.media_session("/session/shared").await, Some(session));
        assert_eq!(
            first
                .assign_room_node(&room.room_id, None, "node-a".into())
                .await
                .unwrap(),
            Some("node-a".into())
        );
        assert_eq!(
            second
                .assign_room_node(&room.room_id, None, "node-b".into())
                .await
                .unwrap(),
            Some("node-a".into())
        );
        let events = second.outbox_after(outbox_base, 1000).await.unwrap();
        assert!(events.iter().any(|(_, event)| {
            event.room_id == room.room_id
                && matches!(&event.payload, crate::events::EventPayload::Message(message) if message.message.content == "shared")
        }));
        assert!(events.iter().any(|(_, event)| {
            event.room_id == room.room_id
                && matches!(&event.payload, crate::events::EventPayload::Caption(caption) if caption.caption.text == "partial")
        }));
    }
}
