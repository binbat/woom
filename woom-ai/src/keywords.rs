//! Per-meeting DashScope hotword tables. Updates happen outside the audio path.
use crate::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx_core::{query::query, row::Row};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechHints {
    pub meeting_id: String,
    pub keywords: Vec<String>,
}
impl SpeechHints {
    pub fn normalized(mut self) -> Self {
        self.keywords = normalize(self.keywords);
        self
    }
}
pub fn normalize(words: Vec<String>) -> Vec<String> {
    let mut result = Vec::new();
    let mut bytes = 0;
    for word in words {
        let word = word.trim();
        if !word.is_empty()
            && word.chars().count() <= 40
            && !word.chars().any(char::is_control)
            && bytes + word.len() <= 2048
            && !result.iter().any(|s| s == word)
        {
            bytes += word.len();
            result.push(word.to_string());
            if result.len() == 32 {
                break;
            }
        }
    }
    result
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Vocabulary {
    id: String,
    words: Vec<String>,
}
pub(crate) type Vocabularies = Arc<Mutex<HashMap<String, Vocabulary>>>;
pub(crate) fn load(path: Option<&std::path::Path>) -> HashMap<String, Vocabulary> {
    path.and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<HashMap<String, Vocabulary>>(&b).ok())
        .filter(|m| m.len() <= 128)
        .unwrap_or_default()
}
impl Engine {
    pub async fn init_database(&mut self, database_url: &str) -> Result<(), String> {
        let pool = sqlx::PgPoolOptions::new()
            .max_connections(8)
            .connect(database_url)
            .await
            .map_err(|_| "could not connect AI vocabulary database")?;
        let mut transaction = pool
            .begin()
            .await
            .map_err(|_| "could not initialize AI vocabulary database")?;
        query("SELECT pg_advisory_xact_lock(hashtext('woom-schema-v2'))")
            .execute(&mut *transaction)
            .await
            .map_err(|_| "could not lock AI vocabulary database")?;
        query(
            "CREATE TABLE IF NOT EXISTS woom_ai_vocabularies (
                meeting_id TEXT PRIMARY KEY,
                id TEXT NOT NULL,
                words JSONB NOT NULL
            )",
        )
        .execute(&mut *transaction)
        .await
        .map_err(|_| "could not initialize AI vocabulary database")?;
        transaction
            .commit()
            .await
            .map_err(|_| "could not initialize AI vocabulary database")?;
        let rows = query("SELECT meeting_id, id, words FROM woom_ai_vocabularies")
            .fetch_all(&pool)
            .await
            .map_err(|_| "could not load AI vocabularies")?;
        let mut tables = HashMap::new();
        for row in rows {
            let words = serde_json::from_value(row.get("words"))
                .map_err(|_| "invalid stored AI vocabulary")?;
            tables.insert(
                row.get("meeting_id"),
                Vocabulary {
                    id: row.get("id"),
                    words,
                },
            );
        }
        self.vocabularies = Arc::new(Mutex::new(tables));
        self.database = Some(pool);
        Ok(())
    }

    async fn persist_vocabulary(
        &self,
        meeting_id: &str,
        tables: &HashMap<String, Vocabulary>,
    ) -> Result<(), String> {
        if let Some(pool) = &self.database {
            if let Some(vocabulary) = tables.get(meeting_id) {
                query(
                    "INSERT INTO woom_ai_vocabularies (meeting_id, id, words) VALUES ($1, $2, $3)
                     ON CONFLICT (meeting_id) DO UPDATE SET id = EXCLUDED.id, words = EXCLUDED.words",
                )
                .bind(meeting_id)
                .bind(&vocabulary.id)
                .bind(serde_json::to_value(&vocabulary.words).map_err(|_| "invalid vocabulary")?)
                .execute(pool)
                .await
                .map_err(|_| "could not persist speech vocabulary")?;
            } else {
                query("DELETE FROM woom_ai_vocabularies WHERE meeting_id = $1")
                    .bind(meeting_id)
                    .execute(pool)
                    .await
                    .map_err(|_| "could not delete speech vocabulary")?;
            }
            return Ok(());
        }
        let Some(path) = &self.cfg.vocabulary_file else {
            return Ok(());
        };
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|_| "could not persist speech vocabulary registry")?;
        }
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let bytes =
            serde_json::to_vec(tables).map_err(|_| "could not encode vocabulary registry")?;
        tokio::fs::write(&temporary, bytes)
            .await
            .map_err(|_| "could not write vocabulary registry")?;
        if tokio::fs::rename(&temporary, path).await.is_err() {
            let _ = tokio::fs::remove_file(temporary).await;
            return Err("could not replace vocabulary registry".into());
        }
        Ok(())
    }
    pub async fn prune_keywords(&self, active: &[String]) -> Result<(), String> {
        let ended = self
            .vocabularies
            .lock()
            .await
            .keys()
            .filter(|id| !active.contains(id))
            .cloned()
            .collect::<Vec<_>>();
        for id in ended {
            self.set_keywords(SpeechHints {
                meeting_id: id,
                keywords: vec![],
            })
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn vocabulary_id(&self, meeting: &str) -> Option<String> {
        // Never delay starting live recognition behind a vocabulary HTTP request.
        self.vocabularies
            .try_lock()
            .ok()?
            .get(meeting)
            .map(|v| v.id.clone())
    }
    pub async fn set_keywords(&self, hints: SpeechHints) -> Result<(), String> {
        let hints = hints.normalized();
        if hints.meeting_id.is_empty() || hints.meeting_id.len() > 128 {
            return Err("invalid meeting ID".into());
        }
        // Local recognition may still use Qwen for text/correction. It must
        // not create unused cloud speech tables just because a key is present.
        if self.cfg.caption_stt_provider != crate::CaptionSttProvider::Qwen
            && !hints.keywords.is_empty()
        {
            return Ok(());
        }
        let (Some(base), Some(key)) = (&self.cfg.qwen_url, &self.cfg.qwen_api_key) else {
            return Ok(());
        };
        let mut url = reqwest::Url::parse(base).map_err(|_| "invalid speech endpoint")?;
        url.set_path("/api/v1/services/audio/asr/customization");
        url.set_query(None);
        let _update = tokio::time::timeout(Duration::from_secs(1), self.vocabulary_updates.lock())
            .await
            .map_err(|_| "vocabulary update queue busy")?;
        let tables = self.vocabularies.lock().await;
        let existing = tables.get(&hints.meeting_id).cloned();
        if existing.as_ref().is_some_and(|v| v.words == hints.keywords) {
            let snapshot = tables.clone();
            drop(tables);
            // Retry disk persistence too, if the last cloud update succeeded
            // while its registry write failed.
            return self.persist_vocabulary(&hints.meeting_id, &snapshot).await;
        }
        if hints.keywords.is_empty() && existing.is_none() {
            return Ok(());
        }
        if existing.is_none() && tables.len() >= 128 {
            return Err("too many meeting vocabularies".into());
        }
        drop(tables);
        let mut input = json!({"vocabulary": hints.keywords.iter().map(|text| json!({"text":text,"weight":2})).collect::<Vec<_>>()});
        input["action"] = match &existing {
            Some(v) => {
                input["vocabulary_id"] = v.id.clone().into();
                if hints.keywords.is_empty() {
                    "delete_vocabulary"
                } else {
                    "update_vocabulary"
                }
            }
            None => {
                input["target_model"] = self.cfg.realtime_asr_model.clone().into();
                input["prefix"] = "woom".into();
                "create_vocabulary"
            }
        }
        .into();
        let response = self
            .http
            .post(url)
            .bearer_auth(key)
            .timeout(Duration::from_secs(5))
            .json(&json!({"model":"speech-biasing","input":input}))
            .send()
            .await
            .map_err(|_| "speech vocabulary request failed")?;
        if !response.status().is_success() {
            return Err("speech vocabulary unavailable".into());
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "invalid vocabulary response")?;
        let mut tables = self.vocabularies.lock().await;
        if hints.keywords.is_empty() {
            tables.remove(&hints.meeting_id);
        } else {
            let id = existing
                .map(|v| v.id.clone())
                .or_else(|| body["output"]["vocabulary_id"].as_str().map(str::to_string))
                .ok_or("missing vocabulary ID")?;
            tables.insert(
                hints.meeting_id.clone(),
                Vocabulary {
                    id,
                    words: hints.keywords,
                },
            );
        }
        let snapshot = tables.clone();
        drop(tables);
        self.persist_vocabulary(&hints.meeting_id, &snapshot)
            .await?;
        Ok(())
    }
}
