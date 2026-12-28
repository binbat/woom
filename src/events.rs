use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::model::{Caption, Meeting, Message, Participant, Presence};

pub const SNAPSHOT_MESSAGE_LIMIT: usize = 50;
const EVENT_BUFFER: usize = 64;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub ai: woom_ai::Selection,
    pub ai_version: u64,
    #[serde(rename = "type")]
    pub kind: String,
    pub revision: u64,
    pub meeting_no: Option<String>,
    pub streams: HashMap<String, Presence>,
    pub presenter: String,
    pub locked: bool,
    pub participants: Vec<Participant>,
    pub messages: Vec<Message>,
    pub mute_all_at: i64,
    /// Set while the owner is recording meeting audio/video.
    pub recording_at: Option<i64>,
    /// Set while the owner is retaining an audio-only recording.
    pub audio_recording_at: Option<i64>,
    /// Set while temporary audio is being captured for AI minutes.
    pub minutes_recording_at: Option<i64>,
}

impl Snapshot {
    pub fn is_active(&self, user_id: &str) -> bool {
        self.meeting_no.is_some()
            && self
                .participants
                .iter()
                .any(|participant| participant.user_id == user_id && participant.leave_at.is_none())
    }

    pub fn ended(revision: u64) -> Self {
        Self {
            ai: Default::default(),
            ai_version: 0,
            kind: "snapshot".into(),
            revision,
            meeting_no: None,
            streams: HashMap::new(),
            presenter: String::new(),
            locked: false,
            participants: Vec::new(),
            messages: Vec::new(),
            mute_all_at: 0,
            recording_at: None,
            audio_recording_at: None,
            minutes_recording_at: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageEvent {
    #[serde(rename = "type")]
    pub kind: String,
    pub revision: u64,
    pub message: Message,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionEvent {
    #[serde(rename = "type")]
    pub kind: String,
    pub revision: u64,
    pub caption: Caption,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EventPayload {
    Snapshot(Snapshot),
    Message(MessageEvent),
    Caption(CaptionEvent),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum MeetingLifecycleKind {
    Started,
    Ended,
}

impl MeetingLifecycleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "meeting.started",
            Self::Ended => "meeting.ended",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingLifecycle {
    #[serde(rename = "type")]
    pub kind: MeetingLifecycleKind,
    pub meeting_id: String,
    pub started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<i64>,
}

impl MeetingLifecycle {
    pub fn started(meeting: &Meeting) -> Self {
        Self {
            kind: MeetingLifecycleKind::Started,
            meeting_id: meeting.meeting_no.clone(),
            started_at: meeting.started_at,
            duration_secs: None,
        }
    }

    pub fn ended(meeting: &Meeting) -> Self {
        Self {
            kind: MeetingLifecycleKind::Ended,
            meeting_id: meeting.meeting_no.clone(),
            started_at: meeting.started_at,
            duration_secs: meeting.duration_secs,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomEvent {
    pub room_id: String,
    pub revision: u64,
    pub payload: EventPayload,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting: Option<MeetingLifecycle>,
    #[serde(default, skip_serializing)]
    pub sequence: Option<i64>,
}

impl RoomEvent {
    pub fn snapshot(room_id: &str, snapshot: Snapshot) -> Self {
        Self {
            room_id: room_id.to_string(),
            revision: snapshot.revision,
            payload: EventPayload::Snapshot(snapshot),
            meeting: None,
            sequence: None,
        }
    }

    pub fn with_meeting(mut self, meeting: Option<MeetingLifecycle>) -> Self {
        self.meeting = meeting;
        self
    }

    pub fn message(room_id: &str, revision: u64, message: Message) -> Self {
        Self {
            room_id: room_id.to_string(),
            revision,
            payload: EventPayload::Message(MessageEvent {
                kind: "message".into(),
                revision,
                message,
            }),
            meeting: None,
            sequence: None,
        }
    }

    pub fn caption(room_id: &str, revision: u64, caption: Caption) -> Self {
        Self {
            room_id: room_id.to_string(),
            revision,
            payload: EventPayload::Caption(CaptionEvent {
                kind: "caption".into(),
                revision,
                caption,
            }),
            meeting: None,
            sequence: None,
        }
    }

    pub fn payload_json(&self) -> String {
        match &self.payload {
            EventPayload::Snapshot(snapshot) => serde_json::to_string(snapshot),
            EventPayload::Message(message) => serde_json::to_string(message),
            EventPayload::Caption(caption) => serde_json::to_string(caption),
        }
        .unwrap_or_else(|_| "{}".to_string())
    }

    pub fn snapshot_ref(&self) -> Option<&Snapshot> {
        match &self.payload {
            EventPayload::Snapshot(snapshot) => Some(snapshot),
            EventPayload::Message(_) | EventPayload::Caption(_) => None,
        }
    }
}

#[derive(Clone)]
pub struct EventBus {
    rooms: Arc<Mutex<HashMap<String, broadcast::Sender<RoomEvent>>>>,
    all: broadcast::Sender<RoomEvent>,
    sequence: Arc<AtomicI64>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self {
            rooms: Arc::new(Mutex::new(HashMap::new())),
            all: broadcast::channel(EVENT_BUFFER).0,
            sequence: Arc::new(AtomicI64::new(0)),
        }
    }
}

impl EventBus {
    pub fn subscribe(&self, room_id: &str) -> broadcast::Receiver<RoomEvent> {
        let mut rooms = self.rooms.lock().expect("event bus lock poisoned");
        rooms
            .entry(room_id.to_string())
            .or_insert_with(|| broadcast::channel(EVENT_BUFFER).0)
            .subscribe()
    }

    pub fn subscribe_all(&self) -> broadcast::Receiver<RoomEvent> {
        self.all.subscribe()
    }

    pub fn current_sequence(&self) -> i64 {
        self.sequence.load(Ordering::Acquire)
    }

    pub fn publish(&self, mut event: RoomEvent) {
        let sequence = event.sequence.unwrap_or_else(|| {
            self.sequence
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1)
        });
        self.sequence.fetch_max(sequence, Ordering::AcqRel);
        event.sequence = Some(sequence);
        let _ = self.all.send(event.clone());
        let sender = self
            .rooms
            .lock()
            .expect("event bus lock poisoned")
            .get(&event.room_id)
            .cloned();
        if let Some(sender) = sender {
            let _ = sender.send(event);
        }
    }

    #[cfg(test)]
    pub fn room_count(&self) -> usize {
        self.rooms.lock().expect("event bus lock poisoned").len()
    }
}

pub fn new_bus() -> EventBus {
    EventBus::default()
}
