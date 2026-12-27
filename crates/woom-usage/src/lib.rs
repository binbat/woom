//! Meeting resource attribution and auditable standard costs. No charging.
use anyhow::{ensure, Context as _, Result};
pub use live777_usage::{now_ms, Context, PathUsage};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

mod journal;
mod meeting;
mod postgres_journal;
mod sqlite_journal;
pub use journal::Journal;
pub use meeting::{
    AsrUsage, AttemptUsage, CaptionUsage, MeetingUsage, ParticipantUsage, TokenUsage, TrafficUsage,
    UsageTotals,
};

pub const CONTEXT_HEADER: &str = "x-live777-usage";

pub fn load_rates(path: Option<&str>) -> Result<Vec<Rate>> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let rates: Vec<Rate> = serde_json::from_slice(&std::fs::read(path)?)?;
    for rate in &rates {
        rate.validate()?;
    }
    let mut keys = std::collections::HashSet::new();
    for rate in &rates {
        ensure!(
            keys.insert((&rate.provider, &rate.model, &rate.feature, &rate.metric)),
            "duplicate rate selector"
        );
    }
    Ok(rates)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rate {
    pub id: String,
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub feature: String,
    pub metric: String,
    pub currency: String,
    pub unit_quantity: u64,
    /// Billionths of one currency unit, never floating point.
    pub unit_cost_nanos: u64,
}

impl Rate {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_empty() && self.unit_quantity > 0,
            "invalid rate identity or unit quantity"
        );
        ensure!(
            self.currency.len() == 3 && self.currency.bytes().all(|b| b.is_ascii_uppercase()),
            "currency must be a three-letter uppercase code"
        );
        Ok(())
    }

    fn matches(&self, record: &Record) -> bool {
        self.provider == record.provider
            && (self.model.is_empty() || self.model == record.model)
            && (self.feature.is_empty() || self.feature == record.feature)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostLine {
    pub rate: Rate,
    pub quantity: u64,
    /// Decimal integer string to avoid JSON/JavaScript integer precision loss.
    pub amount_nanos: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Record {
    pub id: String,
    pub revision: u64,
    pub context: Context,
    pub category: String,
    pub feature: String,
    pub provider: String,
    pub model: String,
    pub provider_request_id: String,
    pub node_id: String,
    pub boot_id: String,
    pub session_id: String,
    pub stream_id: String,
    pub role: String,
    pub cascade_source: Option<String>,
    pub cascade_target: Option<String>,
    pub started_at_ms: i64,
    pub observed_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub status: String,
    pub completeness: String,
    pub accounting_boundary: String,
    pub measurements: BTreeMap<String, u64>,
    pub paths: Vec<PathUsage>,
    /// Only an allowlisted usage object; never prompts, audio or credentials.
    pub provider_usage: serde_json::Value,
    /// Frozen on the first measurement; an empty list means unpriced, not free.
    pub rates: Vec<Rate>,
    pub costs: Vec<CostLine>,
    pub cost_status: String,
}

impl Record {
    pub fn price(&mut self) {
        self.costs.clear();
        for rate in &self.rates {
            if let Some(quantity) = self.measurements.get(&rate.metric) {
                let numerator = u128::from(*quantity) * u128::from(rate.unit_cost_nanos);
                let amount = numerator.div_ceil(u128::from(rate.unit_quantity.max(1)));
                self.costs.push(CostLine {
                    rate: rate.clone(),
                    quantity: *quantity,
                    amount_nanos: amount.to_string(),
                });
            }
        }
        self.cost_status = if self.costs.is_empty() {
            "unpriced"
        } else if self.completeness != "complete"
            || self
                .rates
                .iter()
                .any(|r| !self.measurements.contains_key(&r.metric))
        {
            "incomplete"
        } else {
            "standard"
        }
        .into();
    }

    pub fn freeze_rates(&mut self, rates: &[Rate]) {
        let mut selected = BTreeMap::<String, Rate>::new();
        for rate in rates.iter().filter(|r| r.matches(self)) {
            let specificity =
                |r: &Rate| usize::from(!r.model.is_empty()) + usize::from(!r.feature.is_empty());
            if selected
                .get(&rate.metric)
                .is_none_or(|old| specificity(rate) > specificity(old))
            {
                selected.insert(rate.metric.clone(), rate.clone());
            }
        }
        self.rates = selected.into_values().collect();
        self.price();
    }
}

impl From<live777_usage::Record> for Record {
    fn from(record: live777_usage::Record) -> Self {
        let live777_usage::Record {
            id,
            revision,
            context,
            category,
            feature,
            provider,
            model,
            node_id,
            boot_id,
            session_id,
            stream_id,
            role,
            cascade_source,
            cascade_target,
            started_at_ms,
            observed_at_ms,
            ended_at_ms,
            status,
            completeness,
            accounting_boundary,
            measurements,
            paths,
            provider_usage,
        } = record;
        Self {
            id,
            revision,
            context,
            category,
            feature,
            provider,
            model,
            node_id,
            boot_id,
            session_id,
            stream_id,
            role,
            cascade_source,
            cascade_target,
            started_at_ms,
            observed_at_ms,
            ended_at_ms,
            status,
            completeness,
            accounting_boundary,
            measurements,
            paths,
            provider_usage,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub records: Vec<Record>,
    pub cursor: u64,
    pub has_more: bool,
    #[serde(default)]
    pub journal_id: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl From<live777_usage::Page> for Page {
    fn from(page: live777_usage::Page) -> Self {
        let live777_usage::Page {
            records,
            cursor,
            has_more,
            journal_id,
            warnings,
        } = page;
        Self {
            records: records.into_iter().map(Into::into).collect(),
            cursor,
            has_more,
            journal_id,
            warnings,
        }
    }
}

/// Normalize correlation metadata into the journal's accepted alphabet
/// (`[A-Za-z0-9-_.:]`, at most 128 bytes) instead of discarding a paid attempt
/// because a caller passed an unsupported character.
pub fn sanitize(context: &mut Context) {
    for field in [
        &mut context.resource_id,
        &mut context.participant_id,
        &mut context.purpose,
        &mut context.operation_id,
    ] {
        *field = field
            .chars()
            .take(128)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
    }
}

/// Format liveman's scoped TURN credentials as WHIP/WHEP `Link` headers.
/// Mirrors live777's `iceserver::link_header` wire format, including JSON
/// escaping of the username and credential.
pub fn ice_server_links(ice_servers: &serde_json::Value) -> Vec<String> {
    let Some(servers) = ice_servers.as_array() else {
        return Vec::new();
    };
    let quote = |value: &str| {
        let encoded = serde_json::to_string(value).unwrap_or_default();
        encoded
            .get(1..encoded.len().saturating_sub(1))
            .unwrap_or_default()
            .to_string()
    };
    servers
        .iter()
        .flat_map(|server| {
            let username = server["username"].as_str().unwrap_or_default();
            let credential = server["credential"].as_str().unwrap_or_default();
            let credentials = if username.is_empty() {
                String::new()
            } else {
                format!(
                    "; username=\"{}\"; credential=\"{}\"",
                    quote(username),
                    quote(credential)
                )
            };
            server["urls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|url| url.as_str())
                .map(move |url| format!("<{url}>; rel=\"ice-server\"{credentials}"))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Clone)]
pub struct Meter {
    pub journal: Journal,
    rates: Arc<Vec<Rate>>,
    boot_id: String,
    healthy: Arc<AtomicBool>,
}
impl Meter {
    pub fn open(path: &str, rates_file: Option<&str>) -> Result<Self> {
        let journal =
            Journal::open(path).with_context(|| format!("opening usage journal {path}"))?;
        let rates = load_rates(rates_file).with_context(|| match rates_file {
            Some(file) => format!("loading usage rates from ai.usage_rates_file={file}"),
            None => "loading usage rates".to_string(),
        })?;
        let meter = Self {
            journal,
            rates: Arc::new(rates),
            boot_id: uuid::Uuid::new_v4().to_string(),
            healthy: Arc::new(AtomicBool::new(true)),
        };
        let recovery = meter.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if recovery.recover().await.is_err() {
                    recovery.healthy.store(false, Ordering::Relaxed);
                }
            });
        }
        Ok(meter)
    }
    async fn recover(&self) -> Result<()> {
        let mut cursor = 0;
        loop {
            let page = self.journal.page(cursor, None, 1000).await?;
            cursor = page.cursor;
            let records = page
                .records
                .into_iter()
                .filter(|r| r.category == "ai" && r.status == "active" && r.boot_id != self.boot_id)
                .map(|mut r| {
                    r.revision += 1;
                    r.status = "interrupted".into();
                    r.completeness = "incomplete".into();
                    r.ended_at_ms = Some(r.observed_at_ms);
                    r.price();
                    r
                })
                .collect();
            self.journal.import(records, None).await?;
            if !page.has_more {
                break;
            }
        }
        Ok(())
    }

    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }
    pub async fn begin(
        &self,
        mut context: Context,
        feature: &str,
        provider: &str,
        model: &str,
    ) -> Result<Attempt> {
        if context.operation_id.is_empty() {
            context.operation_id = uuid::Uuid::new_v4().to_string();
        }
        sanitize(&mut context);
        context.validate()?;
        let mut record = Record {
            id: format!("ai:{}", uuid::Uuid::new_v4()),
            revision: 1,
            boot_id: self.boot_id.clone(),
            context,
            category: "ai".into(),
            feature: feature.into(),
            provider: provider.into(),
            model: model.into(),
            started_at_ms: now_ms(),
            observed_at_ms: now_ms(),
            status: "active".into(),
            completeness: "pending".into(),
            accounting_boundary: "provider-request-usage".into(),
            ..Default::default()
        };
        record.freeze_rates(&self.rates);
        self.journal
            .import(vec![record.clone()], None)
            .await
            .inspect_err(|_| self.healthy.store(false, Ordering::Relaxed))?;
        Ok(Attempt {
            journal: self.journal.clone(),
            record,
            rates: self.rates.clone(),
            healthy: self.healthy.clone(),
            finished: false,
            detached_checkpoint: None,
        })
    }
}
pub struct Attempt {
    journal: Journal,
    pub record: Record,
    rates: Arc<Vec<Rate>>,
    finished: bool,
    healthy: Arc<AtomicBool>,
    detached_checkpoint: Option<tokio::task::JoinHandle<()>>,
}
impl Attempt {
    pub async fn checkpoint(&mut self) -> Result<()> {
        self.record.revision += 1;
        self.record.observed_at_ms = now_ms();
        self.record.price();
        self.journal
            .import(vec![self.record.clone()], None)
            .await
            .inspect_err(|_| self.healthy.store(false, Ordering::Relaxed))
    }
    /// Persist a checkpoint without awaiting the journal write on the caller's
    /// hot path. At most one detached write runs per attempt. A busy write
    /// coalesces intermediate checkpoints; the next checkpoint or `finish`
    /// persists the latest state, and revision guards reject stale writes.
    pub fn checkpoint_detached(&mut self) {
        if self
            .detached_checkpoint
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.detached_checkpoint.take();
        self.record.revision += 1;
        self.record.observed_at_ms = now_ms();
        self.record.price();
        let record = self.record.clone();
        let journal = self.journal.clone();
        let healthy = self.healthy.clone();
        self.detached_checkpoint = Some(runtime.spawn(async move {
            if journal.import(vec![record], None).await.is_err() {
                healthy.store(false, Ordering::Relaxed);
                tracing::error!("usage checkpoint persistence failed; attempt remains incomplete");
            }
        }));
    }
    pub async fn finish(mut self, status: &str) -> Result<()> {
        self.record.status = status.into();
        self.record.ended_at_ms = Some(now_ms());
        self.checkpoint().await?;
        self.finished = true;
        Ok(())
    }
    /// Capture only provider accounting fields. Never retain full responses.
    pub fn response(&mut self, payload: &serde_json::Value, request_id: Option<&str>) {
        if let Some(model) = payload["model"].as_str().filter(|s| !s.is_empty()) {
            if self.record.model != model {
                self.record.model = model.into();
                self.record.freeze_rates(&self.rates);
            }
        }
        self.record.provider_request_id = request_id
            .or_else(|| payload["request_id"].as_str())
            .or_else(|| payload["id"].as_str())
            .unwrap_or_default()
            .into();
        let usage = &payload["usage"];
        if usage.is_object() {
            self.record.provider_usage = usage.clone();
        }
        let number = |key: &str| usage[key].as_u64();
        if let Some(input) = number("prompt_tokens")
            .or_else(|| number("input_tokens"))
            .or_else(|| payload["prompt_eval_count"].as_u64())
        {
            let cached = number("prompt_cache_hit_tokens")
                .or_else(|| usage["prompt_tokens_details"]["cached_tokens"].as_u64());
            self.record
                .measurements
                .insert("input.tokens".into(), input);
            // Missing cache detail means uncached count is unknown, not zero.
            if let Some(cached) = cached {
                if cached <= input {
                    self.record
                        .measurements
                        .insert("input.cached.tokens".into(), cached);
                    self.record
                        .measurements
                        .insert("input.uncached.tokens".into(), input - cached);
                }
            }
        }
        if let Some(output) = number("completion_tokens")
            .or_else(|| number("output_tokens"))
            .or_else(|| payload["eval_count"].as_u64())
        {
            self.record
                .measurements
                .insert("output.tokens".into(), output);
        }
        if let Some(audio) = usage["prompt_tokens_details"]["audio_tokens"].as_u64() {
            self.record
                .measurements
                .insert("input.audio.tokens".into(), audio);
        }
        if let Some(text) = usage["prompt_tokens_details"]["text_tokens"].as_u64() {
            self.record
                .measurements
                .insert("input.text.tokens".into(), text);
        }
        if let Some(reasoning) = usage["completion_tokens_details"]["reasoning_tokens"].as_u64() {
            self.record
                .measurements
                .insert("output.reasoning.tokens".into(), reasoning);
        }
        if let Some(ms) = duration_value(&payload["duration_ms"], 1)
            .or_else(|| duration_value(&usage["seconds"], 1000))
            .or_else(|| duration_value(&usage["duration"], 1000))
        {
            self.record
                .measurements
                .entry("audio.input.ms".into())
                .and_modify(|previous| *previous = (*previous).max(ms))
                .or_insert(ms);
        }
        if [
            "input.tokens",
            "input.cached.tokens",
            "input.uncached.tokens",
            "input.audio.tokens",
            "input.text.tokens",
            "output.tokens",
            "output.reasoning.tokens",
            "audio.input.ms",
        ]
        .iter()
        .any(|metric| self.record.measurements.contains_key(*metric))
        {
            self.record.completeness = "complete".into();
        }
    }
}
fn duration_value(value: &serde_json::Value, unit_ms: u64) -> Option<u64> {
    if let Some(value) = value.as_u64() {
        return value.checked_mul(unit_ms);
    }
    let value = value.as_f64()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let milliseconds = (value * unit_ms as f64).round();
    (milliseconds <= u64::MAX as f64).then_some(milliseconds as u64)
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut record = self.record.clone();
        record.revision += 1;
        record.status = "interrupted".into();
        record.completeness = "incomplete".into();
        record.ended_at_ms = Some(now_ms());
        record.price();
        let journal = self.journal.clone();
        let healthy = self.healthy.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if journal.import(vec![record], None).await.is_err() {
                    healthy.store(false, Ordering::Relaxed);
                    tracing_fallback();
                }
            });
        }
    }
}
fn tracing_fallback() {
    tracing::error!("usage persistence failed; latest attempt remains incomplete");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn token_subsets_and_cancelled_attempts_remain_auditable() {
        let meter = Meter::open(":memory:", None).unwrap();
        let mut a = meter
            .begin(
                Context {
                    resource_id: "meeting".into(),
                    ..Default::default()
                },
                "minutes",
                "deepseek",
                "m",
            )
            .await
            .unwrap();
        a.response(&serde_json::json!({"id":"request","usage":{"prompt_tokens":100,"prompt_cache_hit_tokens":40,"completion_tokens":30,"completion_tokens_details":{"reasoning_tokens":20}}}),None);
        assert_eq!(a.record.measurements["input.uncached.tokens"], 60);
        assert_eq!(a.record.measurements["output.tokens"], 30);
        let id = a.record.id.clone();
        drop(a);
        tokio::task::yield_now().await;
        for _ in 0..50 {
            if meter.journal.get(&id).await.unwrap().unwrap().status == "interrupted" {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("cancelled attempt was not retained");
    }
    #[tokio::test]
    async fn detached_checkpoint_keeps_revisions_monotonic() {
        let meter = Meter::open(":memory:", None).unwrap();
        let mut attempt = meter
            .begin(
                Context {
                    resource_id: "meeting".into(),
                    ..Default::default()
                },
                "realtime_asr",
                "qwen",
                "m",
            )
            .await
            .unwrap();
        attempt
            .record
            .measurements
            .insert("caption.active.ms".into(), 100);
        attempt.checkpoint_detached();
        assert_eq!(attempt.record.revision, 2);
        let id = attempt.record.id.clone();
        attempt.finish("completed").await.unwrap();
        let stored = meter.journal.get(&id).await.unwrap().unwrap();
        assert_eq!(stored.revision, 3);
        assert_eq!(stored.measurements["caption.active.ms"], 100);
    }

    #[tokio::test]
    async fn busy_detached_checkpoint_coalesces_without_spawning_more_work() {
        let meter = Meter::open(":memory:", None).unwrap();
        let mut attempt = meter
            .begin(Default::default(), "realtime_asr", "qwen", "m")
            .await
            .unwrap();
        attempt.detached_checkpoint = Some(tokio::spawn(std::future::pending()));
        attempt.checkpoint_detached();
        assert_eq!(attempt.record.revision, 1);
        attempt.detached_checkpoint.take().unwrap().abort();
        let id = attempt.record.id.clone();
        attempt.finish("completed").await.unwrap();
        let stored = meter.journal.get(&id).await.unwrap().unwrap();
        assert_eq!(stored.revision, 2);
    }

    #[tokio::test]
    async fn internal_caption_metrics_do_not_complete_empty_provider_usage() {
        let meter = Meter::open(":memory:", None).unwrap();
        let mut attempt = meter
            .begin(
                Context {
                    resource_id: "meeting".into(),
                    ..Default::default()
                },
                "realtime_asr",
                "qwen",
                "m",
            )
            .await
            .unwrap();
        attempt
            .record
            .measurements
            .insert("caption.active.ms".into(), 100);
        attempt
            .record
            .measurements
            .insert("audio.submitted.ms".into(), 100);
        attempt.response(&serde_json::json!({"usage": {}}), None);
        assert_eq!(attempt.record.completeness, "pending");
        attempt.response(&serde_json::json!({"usage": {"seconds": 2.5}}), None);
        assert_eq!(attempt.record.completeness, "complete");
        assert_eq!(attempt.record.measurements["audio.input.ms"], 2500);
        attempt.finish("completed").await.unwrap();
    }

    #[test]
    fn scoped_turn_credentials_use_the_live777_link_wire_format() {
        let links = ice_server_links(&serde_json::json!([
            {"urls": ["stun:stun.example.com:19302"]},
            {"urls": ["turn:turn.example.com"], "username": "u,1", "credential": "p\"q"},
            {"urls": [], "username": "unused", "credential": "unused"}
        ]));
        assert_eq!(
            links,
            [
                "<stun:stun.example.com:19302>; rel=\"ice-server\"".to_string(),
                "<turn:turn.example.com>; rel=\"ice-server\"; username=\"u,1\"; credential=\"p\\\"q\""
                    .to_string()
            ]
        );
        assert!(ice_server_links(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn fractional_provider_durations_retain_millisecond_precision() {
        assert_eq!(duration_value(&serde_json::json!(5.25), 1000), Some(5250));
        assert_eq!(duration_value(&serde_json::json!(0.0005), 1000), Some(1));
        assert_eq!(duration_value(&serde_json::json!(7), 1000), Some(7000));
        assert_eq!(duration_value(&serde_json::json!(-1), 1000), None);
    }

    #[test]
    fn correlation_metadata_is_normalized_instead_of_dropped() {
        let mut context = Context {
            resource_id: "meeting/../etc".into(),
            participant_id: "speaker 1".into(),
            purpose: "translation:zh-CN".into(),
            operation_id: "op-1".into(),
        };
        sanitize(&mut context);
        assert!(context.validate().is_ok());
        assert_eq!(context.resource_id, "meeting_.._etc");
        assert_eq!(context.participant_id, "speaker_1");
        assert_eq!(context.purpose, "translation:zh-CN");

        let mut long = Context {
            resource_id: "a".repeat(200),
            ..Default::default()
        };
        sanitize(&mut long);
        assert_eq!(long.resource_id.len(), 128);
        assert!(long.validate().is_ok());
    }
    #[tokio::test]
    async fn recovery_keeps_another_boots_attempt_auditable() {
        let journal = Journal::open(":memory:").unwrap();
        let id = "ai:recover".to_string();
        journal
            .import(
                vec![Record {
                    id: id.clone(),
                    revision: 1,
                    boot_id: "another-boot".into(),
                    context: Context {
                        resource_id: "meeting".into(),
                        ..Default::default()
                    },
                    category: "ai".into(),
                    feature: "minutes".into(),
                    provider: "qwen".into(),
                    model: "m".into(),
                    status: "active".into(),
                    completeness: "pending".into(),
                    ..Default::default()
                }],
                None,
            )
            .await
            .unwrap();
        let meter = Meter {
            journal: journal.clone(),
            rates: Arc::new(Vec::new()),
            boot_id: "this-boot".into(),
            healthy: Arc::new(AtomicBool::new(true)),
        };
        meter.recover().await.unwrap();
        let record = journal.get(&id).await.unwrap().unwrap();
        assert_eq!(record.status, "interrupted");
        assert_eq!(record.completeness, "incomplete");
        assert_eq!(record.revision, 2);
        assert!(record.ended_at_ms.is_some());
    }
    #[tokio::test]
    async fn replay_restart_and_cursor_are_idempotent() {
        let dir = std::env::temp_dir().join(format!("woom-usage-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("usage.db");
        let db = Journal::open(&path).unwrap();
        let mut record = Record {
            id: "one".into(),
            revision: 1,
            ..Default::default()
        };
        db.import(vec![record.clone()], Some(("node".into(), 7)))
            .await
            .unwrap();
        db.import(vec![record.clone()], Some(("node".into(), 6)))
            .await
            .unwrap();
        assert_eq!(db.cursor("node").await.unwrap(), 7);
        let first = db.page(0, None, 1).await.unwrap();
        assert_eq!(first.records.len(), 1);
        record.revision = 2;
        record.measurements.insert("bytes".into(), 42);
        db.import(vec![record], None).await.unwrap();
        drop(db);
        let db = Journal::open(&path).unwrap();
        let next = db.page(first.cursor, None, 1).await.unwrap();
        assert_eq!(next.records.len(), 1);
        assert_eq!(next.records[0].measurements["bytes"], 42);
        assert_eq!(
            db.page(next.cursor, None, 1).await.unwrap().records.len(),
            0
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn costs_freeze_rates_and_do_not_sum_token_subsets() {
        let r = Rate {
            id: "v1".into(),
            provider: "p".into(),
            model: "m".into(),
            feature: String::new(),
            metric: "input.uncached.tokens".into(),
            currency: "CNY".into(),
            unit_quantity: 1000,
            unit_cost_nanos: 2_000_000_000,
        };
        r.validate().unwrap();
        let mut record = Record {
            provider: "p".into(),
            model: "m".into(),
            completeness: "complete".into(),
            ..Default::default()
        };
        record
            .measurements
            .insert("input.uncached.tokens".into(), 1500);
        record.measurements.insert("total.tokens".into(), 9999);
        record.freeze_rates(&[r]);
        assert_eq!(record.costs[0].amount_nanos, "3000000000");
        record.freeze_rates(&[]);
        assert_eq!(record.cost_status, "unpriced");
    }
    #[test]
    fn decodes_upstream_live777_usage_page_wire_format() {
        let mut measurements = BTreeMap::new();
        measurements.insert("sfu.transport.egress.bytes".to_string(), 1024);
        let upstream = live777_usage::Page {
            records: vec![live777_usage::Record {
                id: "edge-1:boot-1:sess-1".into(),
                revision: 3,
                context: Context {
                    resource_id: "meeting-1".into(),
                    participant_id: "user-1".into(),
                    purpose: "camera".into(),
                    operation_id: "live777:sess-1".into(),
                },
                category: "media".into(),
                feature: "media".into(),
                provider: "live777".into(),
                model: String::new(),
                node_id: "edge-1".into(),
                boot_id: "boot-1".into(),
                session_id: "sess-1".into(),
                stream_id: "stream-1".into(),
                role: "whip".into(),
                cascade_source: Some("edge-0".into()),
                cascade_target: None,
                started_at_ms: 1000,
                observed_at_ms: 2000,
                ended_at_ms: Some(3000),
                status: "closed".into(),
                completeness: "complete".into(),
                accounting_boundary: "sfu-transport".into(),
                measurements,
                paths: vec![PathUsage {
                    id: "path-1".into(),
                    local_type: "host".into(),
                    remote_type: "srflx".into(),
                    protocol: "udp".into(),
                    relay_protocol: None,
                    ingress_bytes: 512,
                    egress_bytes: 1024,
                }],
                provider_usage: serde_json::json!({"rx": 512, "tx": 1024}),
            }],
            cursor: 7,
            has_more: true,
            journal_id: "gen-1".into(),
            warnings: vec!["journal_truncated_unacked".into()],
        };
        let wire = serde_json::to_string(&upstream).unwrap();
        let decoded: Page = serde_json::from_str(&wire).unwrap();
        assert_eq!(decoded, Page::from(upstream));
    }
}
