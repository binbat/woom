use crate::Record;
use serde::{Serialize, Serializer};
use std::collections::BTreeMap;

fn decimal<S: Serializer>(value: &u128, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrafficUsage {
    #[serde(serialize_with = "decimal")]
    pub ingress_bytes: u128,
    #[serde(serialize_with = "decimal")]
    pub egress_bytes: u128,
    #[serde(serialize_with = "decimal")]
    pub total_bytes: u128,
    #[serde(serialize_with = "decimal")]
    pub turn_client_ingress_bytes: u128,
    #[serde(serialize_with = "decimal")]
    pub turn_client_egress_bytes: u128,
}

impl TrafficUsage {
    fn is_zero(&self) -> bool {
        self.ingress_bytes == 0
            && self.egress_bytes == 0
            && self.turn_client_ingress_bytes == 0
            && self.turn_client_egress_bytes == 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    #[serde(serialize_with = "decimal")]
    pub input: u128,
    #[serde(serialize_with = "decimal")]
    pub output: u128,
    #[serde(serialize_with = "decimal")]
    pub total: u128,
    #[serde(serialize_with = "decimal")]
    pub cached_input: u128,
    #[serde(serialize_with = "decimal")]
    pub uncached_input: u128,
}

impl TokenUsage {
    fn is_zero(&self) -> bool {
        self.input == 0 && self.output == 0 && self.cached_input == 0 && self.uncached_input == 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionUsage {
    #[serde(serialize_with = "decimal")]
    pub active_ms: u128,
    pub sessions: u64,
    pub active_sessions: u64,
}

impl CaptionUsage {
    fn is_zero(&self) -> bool {
        self.active_ms == 0 && self.sessions == 0 && self.active_sessions == 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AsrUsage {
    #[serde(serialize_with = "decimal")]
    pub processed_audio_ms: u128,
    #[serde(serialize_with = "decimal")]
    pub submitted_audio_ms: u128,
}

impl AsrUsage {
    fn is_zero(&self) -> bool {
        self.processed_audio_ms == 0 && self.submitted_audio_ms == 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub traffic: TrafficUsage,
    pub tokens: TokenUsage,
    pub realtime_captions: CaptionUsage,
    pub asr: AsrUsage,
}

impl UsageTotals {
    fn is_zero(&self) -> bool {
        self.traffic.is_zero()
            && self.tokens.is_zero()
            && self.realtime_captions.is_zero()
            && self.asr.is_zero()
    }

    fn add(&mut self, record: &Record) {
        let measurement = |name: &str| record.measurements.get(name).copied().map(u128::from);
        if record.category == "media" && record.feature == "media" {
            if let Some(value) = measurement("sfu.transport.ingress.bytes") {
                self.traffic.ingress_bytes += value;
                self.traffic.total_bytes += value;
            }
            if let Some(value) = measurement("sfu.transport.egress.bytes") {
                self.traffic.egress_bytes += value;
                self.traffic.total_bytes += value;
            }
        }
        if record.feature == "turn" {
            if let Some(value) = measurement("turn.client.ingress.bytes") {
                self.traffic.turn_client_ingress_bytes += value;
            }
            if let Some(value) = measurement("turn.client.egress.bytes") {
                self.traffic.turn_client_egress_bytes += value;
            }
        }
        if record.category == "ai" {
            if let Some(value) = measurement("input.tokens") {
                self.tokens.input += value;
                self.tokens.total += value;
            }
            if let Some(value) = measurement("output.tokens") {
                self.tokens.output += value;
                self.tokens.total += value;
            }
            if let Some(value) = measurement("input.cached.tokens") {
                self.tokens.cached_input += value;
            }
            if let Some(value) = measurement("input.uncached.tokens") {
                self.tokens.uncached_input += value;
            }
        }
        if record.feature == "realtime_asr" {
            if let Some(value) = measurement("caption.active.ms") {
                self.realtime_captions.active_ms += value;
                self.realtime_captions.sessions += 1;
                self.realtime_captions.active_sessions += u64::from(record.status == "active");
            }
        }
        if matches!(
            record.feature.as_str(),
            "realtime_asr" | "caption_correction" | "transcription"
        ) {
            if let Some(value) = measurement("audio.input.ms") {
                self.asr.processed_audio_ms += value;
            }
            if let Some(value) = measurement("audio.submitted.ms") {
                self.asr.submitted_audio_ms += value;
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantUsage {
    pub participant_id: String,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptUsage {
    pub id: String,
    pub feature: String,
    pub provider: String,
    pub model: String,
    pub status: String,
    pub completeness: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingUsage {
    pub meeting_no: String,
    #[serde(flatten)]
    pub totals: UsageTotals,
    pub participants: Vec<ParticipantUsage>,
    pub attempts: Vec<AttemptUsage>,
    pub record_count: u64,
    pub incomplete_records: u64,
    pub observed_at_ms: i64,
}

/// The audit list is a bounded view; totals and counts still cover every record.
const MAX_ATTEMPTS: usize = 100;

impl MeetingUsage {
    pub fn from_records(meeting_no: String, records: Vec<Record>) -> Self {
        let mut meeting = Self {
            meeting_no: meeting_no.clone(),
            ..Default::default()
        };
        let mut latest = BTreeMap::<&str, &Record>::new();
        for record in records.iter().filter(|record| {
            record.context.resource_id == meeting_no
                    // liveman's scope marker is diagnostic only; the allocation
                    // records carry the TURN usage.
                    && !record.id.starts_with("turn-scope:")
        }) {
            if latest
                .get(record.id.as_str())
                .is_none_or(|old| old.revision < record.revision)
            {
                latest.insert(&record.id, record);
            }
        }
        let mut participants = BTreeMap::<String, UsageTotals>::new();
        for record in latest.into_values() {
            meeting.record_count += 1;
            meeting.incomplete_records += u64::from(record.completeness != "complete");
            meeting.observed_at_ms = meeting.observed_at_ms.max(record.observed_at_ms);
            if meeting.attempts.len() < MAX_ATTEMPTS {
                meeting.attempts.push(AttemptUsage {
                    id: record.id.clone(),
                    feature: record.feature.clone(),
                    provider: record.provider.clone(),
                    model: record.model.clone(),
                    status: record.status.clone(),
                    completeness: record.completeness.clone(),
                });
            }
            meeting.totals.add(record);
            let participant = participants
                .entry(record.context.participant_id.clone())
                .or_default();
            participant.add(record);
        }
        meeting.participants = participants
            .into_iter()
            .filter(|(_, totals)| !totals.is_zero())
            .map(|(participant_id, totals)| ParticipantUsage {
                participant_id,
                totals,
            })
            .collect();
        meeting
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Context;

    fn record(id: &str, category: &str, feature: &str) -> Record {
        Record {
            id: id.into(),
            revision: 1,
            context: Context {
                resource_id: "meeting-1".into(),
                participant_id: "speaker-1".into(),
                ..Default::default()
            },
            category: category.into(),
            feature: feature.into(),
            status: "completed".into(),
            completeness: "complete".into(),
            ..Default::default()
        }
    }

    #[test]
    fn meeting_totals_use_disjoint_metrics_and_decimal_strings() {
        let mut media = record("media", "media", "media");
        media
            .measurements
            .insert("sfu.transport.ingress.bytes".into(), 100);
        media
            .measurements
            .insert("sfu.transport.egress.bytes".into(), 250);
        media
            .measurements
            .insert("sfu.rtp.egress.payload_bytes".into(), 999);
        let mut turn = record("turn", "turn", "turn");
        turn.measurements
            .insert("turn.client.ingress.bytes".into(), 40);
        turn.measurements
            .insert("turn.client.egress.bytes".into(), 60);
        turn.measurements
            .insert("turn.peer.ingress.bytes".into(), 999);
        let mut text = record("text", "ai", "minutes");
        text.measurements.insert("input.tokens".into(), 100);
        text.measurements.insert("output.tokens".into(), 30);
        text.measurements.insert("input.cached.tokens".into(), 25);
        text.measurements.insert("input.uncached.tokens".into(), 75);
        text.measurements.insert("input.audio.tokens".into(), 999);
        let mut captions = record("captions", "ai", "realtime_asr");
        captions
            .measurements
            .insert("caption.active.ms".into(), 12_345);
        captions
            .measurements
            .insert("audio.input.ms".into(), 10_000);
        captions
            .measurements
            .insert("audio.submitted.ms".into(), 10_020);
        let mut correction = record("correction", "ai", "caption_correction");
        correction
            .measurements
            .insert("audio.input.ms".into(), 2_000);
        correction
            .measurements
            .insert("audio.submitted.ms".into(), 2_080);
        let mut translation = record("translation", "ai", "translation");
        translation
            .measurements
            .insert("audio.input.ms".into(), 999);

        let report = MeetingUsage::from_records(
            "meeting-1".into(),
            vec![media, turn, text, captions, correction, translation],
        );
        assert_eq!(report.totals.traffic.ingress_bytes, 100);
        assert_eq!(report.totals.traffic.egress_bytes, 250);
        assert_eq!(report.totals.traffic.total_bytes, 350);
        assert_eq!(report.totals.traffic.turn_client_ingress_bytes, 40);
        assert_eq!(report.totals.traffic.turn_client_egress_bytes, 60);
        assert_eq!(report.totals.tokens.input, 100);
        assert_eq!(report.totals.tokens.output, 30);
        assert_eq!(report.totals.tokens.total, 130);
        assert_eq!(report.totals.tokens.cached_input, 25);
        assert_eq!(report.totals.tokens.uncached_input, 75);
        assert_eq!(report.totals.realtime_captions.active_ms, 12_345);
        assert_eq!(report.totals.realtime_captions.sessions, 1);
        assert_eq!(report.totals.asr.processed_audio_ms, 12_000);
        assert_eq!(report.totals.asr.submitted_audio_ms, 12_100);
        assert_eq!(report.participants.len(), 1);
        assert_eq!(report.participants[0].totals.tokens.total, 130);

        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["meetingNo"], "meeting-1");
        assert_eq!(json["traffic"]["totalBytes"], "350");
        assert_eq!(json["tokens"]["total"], "130");
        assert_eq!(json["realtimeCaptions"]["activeMs"], "12345");
        assert_eq!(json["asr"]["processedAudioMs"], "12000");
    }

    #[test]
    fn concurrent_pages_keep_only_the_highest_record_revision() {
        let mut old = record("media", "media", "media");
        old.measurements
            .insert("sfu.transport.ingress.bytes".into(), 100);
        let mut current = old.clone();
        current.revision = 2;
        current
            .measurements
            .insert("sfu.transport.ingress.bytes".into(), 160);
        let report = MeetingUsage::from_records("meeting-1".into(), vec![old, current]);
        assert_eq!(report.totals.traffic.ingress_bytes, 160);
        assert_eq!(report.record_count, 1);
        assert_eq!(report.attempts.len(), 1);
    }

    #[test]
    fn totals_do_not_wrap_at_the_u64_boundary() {
        let mut first = record("media-1", "media", "media");
        first
            .measurements
            .insert("sfu.transport.ingress.bytes".into(), u64::MAX);
        let mut second = record("media-2", "media", "media");
        second
            .measurements
            .insert("sfu.transport.ingress.bytes".into(), u64::MAX);
        let report = MeetingUsage::from_records("meeting-1".into(), vec![first, second]);
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["traffic"]["ingressBytes"], "36893488147419103230");
    }

    #[test]
    fn audit_attempts_are_bounded_and_scope_markers_are_diagnostic_only() {
        let mut records: Vec<Record> = (0..MAX_ATTEMPTS + 5)
            .map(|index| record(&format!("attempt-{index}"), "ai", "minutes"))
            .collect();
        let mut marker = record("turn-scope:scope-1", "turn", "turn");
        marker.completeness = "pending".into();
        records.push(marker);
        let report = MeetingUsage::from_records("meeting-1".into(), records);
        assert_eq!(report.attempts.len(), MAX_ATTEMPTS);
        assert_eq!(report.record_count, (MAX_ATTEMPTS + 5) as u64);
        assert_eq!(report.incomplete_records, 0);
        assert!(report.attempts.iter().all(|attempt| {
            attempt.feature == "minutes" && !attempt.id.starts_with("turn-scope:")
        }));
    }

    #[test]
    fn latest_journal_revision_replaces_cumulative_measurements() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let journal = crate::Journal::open(":memory:").unwrap();
            let mut current = record("media", "media", "media");
            current
                .measurements
                .insert("sfu.transport.ingress.bytes".into(), 100);
            journal.import(vec![current.clone()], None).await.unwrap();
            current.revision = 2;
            current
                .measurements
                .insert("sfu.transport.ingress.bytes".into(), 160);
            journal.import(vec![current], None).await.unwrap();
            let (records, truncated) = journal.records("meeting-1".into(), 1000).await.unwrap();
            assert!(!truncated);
            let report = MeetingUsage::from_records("meeting-1".into(), records);
            assert_eq!(report.totals.traffic.ingress_bytes, 160);
            assert_eq!(report.record_count, 1);
        });
    }
}
