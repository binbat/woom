use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::model::{Caption, Message, Participant, Presence};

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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomEvent {
    pub room_id: String,
    pub revision: u64,
    pub payload: EventPayload,
}

impl RoomEvent {
    pub fn snapshot(room_id: &str, snapshot: Snapshot) -> Self {
        Self {
            room_id: room_id.to_string(),
            revision: snapshot.revision,
            payload: EventPayload::Snapshot(snapshot),
        }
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

#[derive(Clone, Default)]
pub struct EventBus {
    rooms: Arc<Mutex<HashMap<String, broadcast::Sender<RoomEvent>>>>,
}

impl EventBus {
    pub fn subscribe(&self, room_id: &str) -> broadcast::Receiver<RoomEvent> {
        let mut rooms = self.rooms.lock().expect("event bus lock poisoned");
        rooms
            .entry(room_id.to_string())
            .or_insert_with(|| broadcast::channel(EVENT_BUFFER).0)
            .subscribe()
    }

    pub fn publish(&self, event: RoomEvent) {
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
