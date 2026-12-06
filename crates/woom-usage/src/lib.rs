//! Meeting resource attribution and auditable standard costs. No charging.
use anyhow::Result;
pub use live777_usage::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Clone)]
pub struct Meter {
    pub journal: Journal,
    rates: Arc<Vec<Rate>>,
    boot_id: String,
    healthy: Arc<AtomicBool>,
}
impl Meter {
    pub fn open(path: &str, rates_file: Option<&str>) -> Result<Self> {
        let meter = Self {
            journal: Journal::open(path)?,
            rates: Arc::new(load_rates(rates_file)?),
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
        })
    }
}
pub struct Attempt {
    journal: Journal,
    pub record: Record,
    rates: Arc<Vec<Rate>>,
    finished: bool,
    healthy: Arc<AtomicBool>,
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
        if let Some(ms) = payload["duration_ms"]
            .as_u64()
            .or_else(|| usage["seconds"].as_u64().and_then(|s| s.checked_mul(1000)))
            .or_else(|| usage["duration"].as_u64().and_then(|s| s.checked_mul(1000)))
        {
            self.record
                .measurements
                .entry("audio.input.ms".into())
                .and_modify(|previous| *previous = (*previous).max(ms))
                .or_insert(ms);
        }
        if !self.record.measurements.is_empty() {
            self.record.completeness = "complete".into();
        }
    }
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
    eprintln!("usage persistence failed; latest attempt remains incomplete");
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub records: Vec<Record>,
    /// Currency → decimal integer billionths. Never sum different currencies.
    pub standard_cost_nanos: BTreeMap<String, String>,
    pub unpriced_records: usize,
    pub incomplete_records: usize,
}
impl Summary {
    pub fn from_records(records: Vec<Record>) -> Self {
        let mut totals = BTreeMap::<String, u128>::new();
        let mut summary = Self::default();
        for r in &records {
            if r.cost_status == "not_applicable" {
                continue;
            }
            if r.cost_status == "unpriced" {
                summary.unpriced_records += 1;
            }
            if r.completeness != "complete" || r.cost_status == "incomplete" {
                summary.incomplete_records += 1;
            }
            for line in &r.costs {
                if let Ok(amount) = line.amount_nanos.parse::<u128>() {
                    let total = totals.entry(line.rate.currency.clone()).or_default();
                    if let Some(sum) = total.checked_add(amount) {
                        *total = sum;
                    } else {
                        summary.incomplete_records += 1;
                    }
                }
            }
        }
        summary.standard_cost_nanos = totals
            .into_iter()
            .map(|(k, v)| (k, v.to_string()))
            .collect();
        summary.records = records;
        summary
    }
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
}
