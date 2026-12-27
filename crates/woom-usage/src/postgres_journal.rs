use crate::{Page, Record};
use anyhow::{ensure, Context as _, Result};
use sqlx::PgPool;
use sqlx_core::{query::query, row::Row};

#[derive(Clone)]
pub struct PostgresJournal {
    pool: PgPool,
    identity: std::sync::Arc<str>,
}

impl PostgresJournal {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let pool = sqlx::PgPoolOptions::new()
            .max_connections(8)
            .connect(database_url)
            .await?;
        let mut transaction = pool.begin().await?;
        query("SELECT pg_advisory_xact_lock(hashtext('woom-schema-v2'))")
            .execute(&mut *transaction)
            .await?;
        query(
            "CREATE TABLE IF NOT EXISTS woom_usage_meta (
                id SMALLINT PRIMARY KEY CHECK (id = 1), sequence BIGINT NOT NULL
            )",
        )
        .execute(&mut *transaction)
        .await?;
        query("INSERT INTO woom_usage_meta VALUES (1, 0) ON CONFLICT (id) DO NOTHING")
            .execute(&mut *transaction)
            .await?;
        query(
            "CREATE TABLE IF NOT EXISTS woom_usage_records (
                id TEXT PRIMARY KEY,
                revision BIGINT NOT NULL,
                sequence BIGINT NOT NULL,
                resource TEXT NOT NULL,
                body TEXT NOT NULL
            )",
        )
        .execute(&mut *transaction)
        .await?;
        query("CREATE INDEX IF NOT EXISTS woom_usage_sequence ON woom_usage_records (sequence)")
            .execute(&mut *transaction)
            .await?;
        query("CREATE INDEX IF NOT EXISTS woom_usage_resource ON woom_usage_records (resource)")
            .execute(&mut *transaction)
            .await?;
        query("CREATE TABLE IF NOT EXISTS woom_usage_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&mut *transaction)
            .await?;
        query("CREATE TABLE IF NOT EXISTS woom_usage_cursors (source TEXT PRIMARY KEY, cursor BIGINT NOT NULL)")
            .execute(&mut *transaction)
            .await?;
        query(
            "INSERT INTO woom_usage_state (key, value)
             VALUES ('journal-id', md5(random()::text || clock_timestamp()::text))
             ON CONFLICT (key) DO NOTHING",
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        let row = query("SELECT value FROM woom_usage_state WHERE key = 'journal-id'")
            .fetch_one(&pool)
            .await?;
        let identity: String = row.get("value");
        Ok(Self {
            pool,
            identity: identity.into(),
        })
    }

    pub async fn set_state(&self, key: &str, value: &str) -> Result<()> {
        query(
            "INSERT INTO woom_usage_state (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn states(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let rows =
            query("SELECT key, value FROM woom_usage_state WHERE left(key, length($1)) = $1")
                .bind(prefix)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.get("key"), row.get("value")))
            .collect())
    }

    pub async fn get(&self, id: &str) -> Result<Option<Record>> {
        let row = query("SELECT body FROM woom_usage_records WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|row| {
            let body: String = row.get("body");
            serde_json::from_str(&body).context("invalid stored usage")
        })
        .transpose()
    }

    pub async fn import_with_state(
        &self,
        records: Vec<Record>,
        source_cursor: Option<(String, u64)>,
        state: Vec<(String, String)>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for (key, value) in state {
            query(
                "INSERT INTO woom_usage_state (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(key)
            .bind(value)
            .execute(&mut *tx)
            .await?;
        }
        for record in records {
            ensure!(
                !record.id.is_empty() && record.revision > 0,
                "invalid usage record identity"
            );
            record.context.validate()?;
            let revision =
                i64::try_from(record.revision).context("usage revision exceeds range")?;
            let old = query("SELECT revision FROM woom_usage_records WHERE id = $1")
                .bind(&record.id)
                .fetch_optional(&mut *tx)
                .await?;
            if old.is_some_and(|row| row.get::<i64, _>("revision") >= revision) {
                continue;
            }
            let row = query(
                "UPDATE woom_usage_meta SET sequence = sequence + 1 WHERE id = 1 RETURNING sequence",
            )
            .fetch_one(&mut *tx)
            .await?;
            let sequence: i64 = row.get("sequence");
            query(
                "INSERT INTO woom_usage_records (id, revision, sequence, resource, body)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (id) DO UPDATE SET
                    revision = EXCLUDED.revision,
                    sequence = EXCLUDED.sequence,
                    resource = EXCLUDED.resource,
                    body = EXCLUDED.body
                 WHERE woom_usage_records.revision < EXCLUDED.revision",
            )
            .bind(&record.id)
            .bind(revision)
            .bind(sequence)
            .bind(&record.context.resource_id)
            .bind(serde_json::to_string(&record)?)
            .execute(&mut *tx)
            .await?;
        }
        if let Some((source, cursor)) = source_cursor {
            let cursor = i64::try_from(cursor).context("usage cursor exceeds range")?;
            query(
                "INSERT INTO woom_usage_cursors (source, cursor) VALUES ($1, $2)
                 ON CONFLICT (source) DO UPDATE SET cursor = GREATEST(woom_usage_cursors.cursor, EXCLUDED.cursor)",
            )
            .bind(source)
            .bind(cursor)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn cursor(&self, source: &str) -> Result<u64> {
        let row = query("SELECT cursor FROM woom_usage_cursors WHERE source = $1")
            .bind(source)
            .fetch_optional(&self.pool)
            .await?;
        let value = row.map_or(0, |row| row.get::<i64, _>("cursor"));
        u64::try_from(value).context("stored usage cursor is negative")
    }

    pub async fn records(&self, resource: String, limit: usize) -> Result<(Vec<Record>, bool)> {
        let limit = limit.clamp(1, 100_000);
        let rows = query(
            "SELECT body FROM woom_usage_records WHERE resource = $1 ORDER BY sequence LIMIT $2",
        )
        .bind(resource)
        .bind((limit + 1) as i64)
        .fetch_all(&self.pool)
        .await?;
        let truncated = rows.len() > limit;
        let records = rows
            .into_iter()
            .take(limit)
            .map(|row| {
                let body: String = row.get("body");
                serde_json::from_str(&body).context("invalid stored usage")
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((records, truncated))
    }

    pub async fn page(&self, after: u64, resource: Option<String>, limit: usize) -> Result<Page> {
        ensure!(after <= i64::MAX as u64, "invalid cursor");
        let limit = limit.clamp(1, 1000);
        let rows = query(
            "SELECT sequence, body FROM woom_usage_records
             WHERE sequence > $1 AND ($2 IS NULL OR resource = $2)
             ORDER BY sequence LIMIT $3",
        )
        .bind(after as i64)
        .bind(resource)
        .bind((limit + 1) as i64)
        .fetch_all(&self.pool)
        .await?;
        let more = rows.len() > limit;
        let mut page = Page {
            cursor: after,
            has_more: more,
            records: Vec::new(),
            journal_id: self.identity.to_string(),
            warnings: Vec::new(),
        };
        for row in rows.into_iter().take(limit) {
            page.cursor = row.get::<i64, _>("sequence") as u64;
            let body: String = row.get("body");
            page.records.push(serde_json::from_str(&body)?);
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn postgres_journal_replays_atomically_and_pages() {
        let url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
        let journal = PostgresJournal::connect(&url).await.unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let source = format!("test-{id}");
        let record = Record {
            id: id.clone(),
            revision: 1,
            context: crate::Context {
                resource_id: "meeting".into(),
                participant_id: "speaker".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        journal
            .import_with_state(
                vec![record.clone()],
                Some((source.clone(), 7)),
                vec![(format!("test:{id}"), "ok".into())],
            )
            .await
            .unwrap();
        journal
            .import_with_state(vec![record], Some((source.clone(), 7)), Vec::new())
            .await
            .unwrap();
        assert_eq!(journal.get(&id).await.unwrap().unwrap().revision, 1);
        assert_eq!(journal.cursor(&source).await.unwrap(), 7);
        assert_eq!(
            journal.states(&format!("test:{id}")).await.unwrap(),
            vec![(format!("test:{id}"), "ok".into())]
        );
        let page = journal.page(0, Some("meeting".into()), 100).await.unwrap();
        assert_eq!(
            page.records.iter().filter(|record| record.id == id).count(),
            1
        );
        let (records, truncated) = journal.records("meeting".into(), 1000).await.unwrap();
        assert!(!truncated);
        assert_eq!(records.iter().filter(|record| record.id == id).count(), 1);
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn postgres_out_of_order_revisions_cannot_overwrite_newer_records() {
        async fn wait_for_blocked_writes(pool: &PgPool, expected: usize) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let row = query(
                        "SELECT count(*) AS count FROM pg_stat_activity
                         WHERE datname = current_database()
                           AND wait_event_type = 'Lock'
                           AND query LIKE 'UPDATE woom_usage_meta%'",
                    )
                    .fetch_one(pool)
                    .await
                    .unwrap();
                    if row.get::<i64, _>("count") as usize >= expected {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }

        let url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
        let journal = PostgresJournal::connect(&url).await.unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let base = Record {
            id: id.clone(),
            revision: 1,
            context: crate::Context {
                resource_id: "meeting".into(),
                ..Default::default()
            },
            category: "ai".into(),
            feature: "realtime_asr".into(),
            status: "active".into(),
            completeness: "pending".into(),
            ..Default::default()
        };
        journal
            .import_with_state(vec![base.clone()], None, Vec::new())
            .await
            .unwrap();

        let mut blocker = journal.pool.begin().await.unwrap();
        query("SELECT id FROM woom_usage_meta WHERE id = 1 FOR UPDATE")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();

        let mut final_record = base.clone();
        final_record.revision = 3;
        final_record.status = "completed".into();
        final_record.completeness = "complete".into();
        final_record
            .measurements
            .insert("caption.active.ms".into(), 300);
        let writer = journal.clone();
        let final_write = tokio::spawn(async move {
            writer
                .import_with_state(vec![final_record], None, Vec::new())
                .await
        });
        wait_for_blocked_writes(&journal.pool, 1).await;

        let mut old_record = base;
        old_record.revision = 2;
        old_record
            .measurements
            .insert("caption.active.ms".into(), 200);
        let writer = journal.clone();
        let old_write = tokio::spawn(async move {
            writer
                .import_with_state(vec![old_record], None, Vec::new())
                .await
        });
        wait_for_blocked_writes(&journal.pool, 2).await;
        blocker.commit().await.unwrap();
        final_write.await.unwrap().unwrap();
        old_write.await.unwrap().unwrap();

        let stored = journal.get(&id).await.unwrap().unwrap();
        assert_eq!(stored.revision, 3);
        assert_eq!(stored.status, "completed");
        assert_eq!(stored.completeness, "complete");
        assert_eq!(stored.measurements["caption.active.ms"], 300);
    }
}
