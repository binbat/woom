use serde::{Deserialize, Serialize};
use serde_json::Value;

const SCREEN_STREAM_SUFFIX: &str = "-screen";

/// Screen share ids are minted as `{primary}-screen` so the WebApp can derive
/// its screen stream id before registering. The suffix is an id-format
/// contract only; code must never derive a stream's kind from it, use
/// [`ParticipantStream::kind`] / [`MediaSession::stream_kind`] instead.
pub fn screen_stream_id(stream_id: &str) -> String {
    format!("{stream_id}{SCREEN_STREAM_SUFFIX}")
}

/// Only for migrating legacy snapshots, whose sole kind encoding was the id
/// suffix. All other decisions read the stored kind.
fn legacy_id_was_screen(stream_id: &str) -> bool {
    stream_id.ends_with(SCREEN_STREAM_SUFFIX)
}

/// Kind of a participant media stream, recorded at registration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamKind {
    /// Camera/microphone audio-visual stream.
    #[default]
    Camera,
    /// Screen share registered via `register_screen`.
    Screen,
}

/// One media stream a participant owns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantStream {
    pub id: String,
    pub kind: StreamKind,
}

impl ParticipantStream {
    pub fn camera(id: String) -> Self {
        Self {
            id,
            kind: StreamKind::Camera,
        }
    }

    pub fn screen(id: String) -> Self {
        Self {
            id,
            kind: StreamKind::Screen,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaSession {
    pub user_id: String,
    pub stream_id: String,
    pub owner_stream_id: String,
    /// Session transport direction: "whip" (publish) or "whep" (subscribe).
    pub kind: String,
    /// Kind of the target participant stream (`whip` or `whep`), resolved from
    /// the participant registry when the session was created; non-participant
    /// streams (e.g. cable events) and rows predating this field keep the
    /// default.
    #[serde(default)]
    pub stream_kind: StreamKind,
    pub room_id: String,
    pub meeting_no: String,
    pub resource: String,
}

/// Persistent meeting room (the "number"). API responses use a separate view
/// so the password can be persisted without being exposed to clients.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Room {
    pub ai: woom_ai::Selection,
    pub room_id: String,
    pub owner: String,
    pub topic: String,
    pub password: String,
    pub locked: bool,
    /// user id of the designated presenter; empty means anyone may share
    pub presenter: String,
    /// bumped (millis) every time the owner mutes everyone; clients mute
    /// themselves when they see a newer value
    pub mute_all_at: i64,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiConfigRevision {
    pub version: u64,
    pub ai: woom_ai::Selection,
    pub changed_at_ms: i64,
}

/// One meeting instance ("one sitting") of a room. A room has at most one
/// ongoing meeting; when it ends it is archived as a `Record`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meeting {
    #[serde(default)]
    pub ai: woom_ai::Selection,
    #[serde(default)]
    pub ai_version: u64,
    #[serde(default)]
    pub ai_history: Vec<AiConfigRevision>,
    pub meeting_no: String,
    pub room_id: String,
    pub started_at: i64,
    pub duration_secs: Option<i64>,
    pub max_concurrent: usize,
    #[serde(default)]
    pub asr_keywords: Vec<String>,
    #[serde(default)]
    pub generated_asr_keywords: Vec<String>,
    /// When the owner last started audio/video recording; `None` means off.
    /// Defaults keep pre-recording data files loadable.
    #[serde(default)]
    pub recording_at: Option<i64>,
    /// When the owner last started retained audio-only recording.
    #[serde(default)]
    pub audio_recording_at: Option<i64>,
    /// When the owner last started temporary audio capture for AI minutes.
    #[serde(default)]
    pub minutes_recording_at: Option<i64>,
}

impl Meeting {
    pub fn merged_asr_keywords(&self) -> Vec<String> {
        woom_ai::normalize_keywords(
            self.asr_keywords
                .iter()
                .chain(&self.generated_asr_keywords)
                .cloned()
                .collect(),
        )
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Owner,
    #[default]
    Member,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Participant {
    pub user_id: String,
    pub name: String,
    pub role: Role,
    pub join_at: i64,
    pub leave_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<ParticipantStream>,
}

/// Ephemeral per-stream media state. This is signaling data with a TTL, not
/// part of the durable room state.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Presence {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub avatar: String,
    pub state: String,
    /// On time in milliseconds while the microphone is on; 0 while off.
    /// Server-stamped on off→on transitions and stable across heartbeats.
    pub audio_at: i64,
    /// Same as `audio_at`, for the camera.
    pub video_at: i64,
    /// Same as `audio_at`, for an active screen share; the share
    /// itself comes from the registered stream kind, never from the client.
    pub screen_at: i64,
}

/// One chat message inside a meeting.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Message {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub content: String,
    pub ts: i64,
}

/// One caption segment for a speaker. Partial segments are ephemeral: they
/// are broadcast over SSE but never persisted. Final segments are persisted
/// per meeting and archived into the meeting `Record` when it ends; a later
/// recognizer pass may revise a final segment with the same id.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Caption {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub text: String,
    /// Optional live translations keyed by target language code.
    #[serde(default)]
    pub translations: std::collections::HashMap<String, String>,
    /// Translation delivery time per language, independent of speech ordering.
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub translation_ts: std::collections::HashMap<String, i64>,
    /// Original speech time from the media worker; revisions keep this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    pub is_final: bool,
    pub ts: i64,
}

/// A participant currently publishing audio, as seen by the caption bot.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionSpeaker {
    pub user_id: String,
    pub stream_id: String,
    pub name: String,
}

/// A room with an ongoing meeting and the speakers the caption bot should
/// transcribe.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionRoom {
    pub room_id: String,
    pub meeting_no: String,
    pub speakers: Vec<CaptionSpeaker>,
    /// Unique target languages requested by active participants.
    #[serde(default)]
    pub translation_languages: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingMode {
    Audio,
    Video,
    Minutes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordingKind {
    Audio,
    #[default]
    Video,
}

/// One participant stream recorded during a meeting via the Live777
/// recorder. `record_dir` is the Live777 storage path prefix holding the
/// DASH manifest and segments.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecordingInfo {
    pub stream_id: String,
    /// Audio-only or audio/video; old entries default to video.
    pub kind: RecordingKind,
    /// Include this entry in automatic post-meeting transcription.
    #[serde(default)]
    pub minutes: bool,
    /// Temporary minutes audio is deleted after its transcript is persisted.
    #[serde(default)]
    pub transcription_only: bool,
    pub user_id: String,
    /// participant display name at recording start
    pub name: String,
    pub record_dir: String,
    pub started_at: i64,
    /// `None` while the recording is (or was believed) still in flight;
    /// Live777 finalizes the files asynchronously when a stream stops
    pub duration_secs: Option<i64>,
}

/// Every legacy-state migration runs through this one entry so load sites
/// never enumerate individual migrations.
pub(crate) fn migrate_legacy(value: &mut Value) {
    migrate_legacy_durations(value);
    migrate_legacy_streams(value);
}

fn migrate_legacy_durations(value: &mut Value) {
    if let Some(data) = value.get_mut("data") {
        migrate_data_durations(data);
    } else {
        migrate_data_durations(value);
    }
}

/// Legacy snapshots store `participant.streams` as bare id strings whose only
/// kind encoding was the `-screen` id suffix; rewrite them to typed entries.
fn migrate_legacy_streams(value: &mut Value) {
    if let Some(data) = value.get_mut("data") {
        migrate_participant_streams(data);
    } else {
        migrate_participant_streams(value);
    }
}

fn migrate_participant_streams(data: &mut Value) {
    let Some(participants) = data.get_mut("participants").and_then(Value::as_object_mut) else {
        return;
    };
    for entries in participants.values_mut().filter_map(Value::as_array_mut) {
        for participant in entries.iter_mut() {
            let Some(streams) = participant.get_mut("streams").and_then(Value::as_array_mut) else {
                continue;
            };
            for stream in streams.iter_mut() {
                if let Some(id) = stream.as_str() {
                    let kind = if legacy_id_was_screen(id) {
                        "screen"
                    } else {
                        "camera"
                    };
                    *stream = serde_json::json!({ "id": id, "kind": kind });
                }
            }
        }
    }
}

fn migrate_data_durations(data: &mut Value) {
    if let Some(records) = data.get_mut("records").and_then(Value::as_array_mut) {
        for record in records {
            migrate_duration(record);
            if let Some(entries) = record.get_mut("recordings").and_then(Value::as_array_mut) {
                for entry in entries {
                    migrate_duration(entry);
                }
            }
        }
    }
    if let Some(meetings) = data.get_mut("meetings").and_then(Value::as_object_mut) {
        for meeting in meetings.values_mut() {
            migrate_duration(meeting);
        }
    }
    if let Some(recordings) = data.get_mut("recordings").and_then(Value::as_object_mut) {
        for entries in recordings.values_mut().filter_map(Value::as_array_mut) {
            for entry in entries {
                migrate_duration(entry);
            }
        }
    }
}

fn migrate_duration(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let ended_at = object.get("endedAt").and_then(Value::as_i64);
    if !object.contains_key("durationSecs") {
        if let (Some(ended_at), Some(started_at)) =
            (ended_at, object.get("startedAt").and_then(Value::as_i64))
        {
            object.insert(
                "durationSecs".into(),
                Value::from(ended_at.saturating_sub(started_at).max(0)),
            );
        }
    }
    object.remove("endedAt");
}

/// Recording ASR chunk aligned to the meeting clock (milliseconds from start).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AudioTranscriptSegment {
    pub user_id: String,
    pub name: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// Archived meeting: the "meeting record" listed in history.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(default)]
    pub ai: woom_ai::Selection,
    #[serde(default)]
    pub ai_version: u64,
    #[serde(default)]
    pub ai_history: Vec<AiConfigRevision>,
    pub meeting_no: String,
    pub room_id: String,
    pub started_at: i64,
    pub duration_secs: i64,
    pub max_concurrent: usize,
    pub participants: Vec<Participant>,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub captions: Vec<Caption>,
    /// Streams recorded during this meeting; empty when never recording.
    #[serde(default)]
    pub recordings: Vec<RecordingInfo>,
    /// Set once any temporary minutes audio has been deleted. The saved
    /// transcript remains available, but regenerating it would lose speech.
    #[serde(default)]
    pub transcription_audio_deleted_at: Option<i64>,
    /// Cached LLM-generated minutes; empty means not yet generated.
    #[serde(default)]
    pub minutes: String,
    /// Cached LLM-polished transcript; empty means not yet generated.
    #[serde(default)]
    pub polished_transcript: String,
    /// ASR regenerated from the meeting's recorded audio.
    #[serde(default)]
    pub audio_transcript: String,
    #[serde(default)]
    pub audio_transcript_segments: Vec<AudioTranscriptSegment>,
    #[serde(default)]
    pub asr_keywords: Vec<String>,
    /// Bumped when the transcript source changes, including regeneration.
    #[serde(default)]
    pub transcript_revision: u64,
    /// idle, processing, completed, failed, or interrupted.
    #[serde(default)]
    pub audio_transcription_status: String,
    /// Safe user-facing error text; provider response bodies are never stored.
    #[serde(default)]
    pub audio_transcription_error: String,
}
