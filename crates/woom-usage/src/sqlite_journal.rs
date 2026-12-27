use crate::{Page, Record};
use anyhow::{ensure, Context as _, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

/// Current cumulative records, ordered by the last committed change. Updates
/// replace a record; consumers upsert by id/revision, never add snapshots.
#[derive(Clone)]
pub struct SqliteJournal(Arc<Mutex<Connection>>, Arc<str>);

fn sql_u64(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).with_context(|| format!("{field} exceeds SQLite integer range"))
}

fn read_u64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

impl SqliteJournal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path != Path::new(":memory:") {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS usage_meta (id INTEGER PRIMARY KEY CHECK(id=1), sequence INTEGER NOT NULL);
          INSERT OR IGNORE INTO usage_meta VALUES(1,0);
          CREATE TABLE IF NOT EXISTS usage_records (id TEXT PRIMARY KEY, revision INTEGER NOT NULL, sequence INTEGER NOT NULL, resource TEXT NOT NULL, body TEXT NOT NULL);
          CREATE INDEX IF NOT EXISTS usage_sequence ON usage_records(sequence);
          CREATE INDEX IF NOT EXISTS usage_resource ON usage_records(resource);
          CREATE TABLE IF NOT EXISTS usage_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS usage_cursors (source TEXT PRIMARY KEY, cursor INTEGER NOT NULL);",
        )?;
        db.execute(
            "INSERT OR IGNORE INTO usage_state VALUES('journal-id',lower(hex(randomblob(16))))",
            [],
        )?;
        let identity: String = db.query_row(
            "SELECT value FROM usage_state WHERE key='journal-id'",
            [],
            |r| r.get(0),
        )?;
        Ok(Self(Arc::new(Mutex::new(db)), identity.into()))
    }

    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.0.clone();
        tokio::task::spawn_blocking(move || {
            f(&mut *db
                .lock()
                .map_err(|_| anyhow::anyhow!("usage database poisoned"))?)
        })
        .await?
    }

    pub async fn set_state(&self, key: &str, value: &str) -> Result<()> {
        let key = key.to_string();
        let value = value.to_string();
        self.run(move |db| {
            db.execute(
                "INSERT INTO usage_state VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn states(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let prefix = prefix.to_string();
        self.run(move |db| {
            let mut stmt =
                db.prepare("SELECT key,value FROM usage_state WHERE substr(key,1,length(?1))=?1")?;
            let rows = stmt
                .query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn get(&self, id: &str) -> Result<Option<Record>> {
        let id = id.to_string();
        self.run(move |db| {
            let body: Option<String> = db
                .query_row("SELECT body FROM usage_records WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .optional()?;
            body.map(|s| serde_json::from_str(&s).context("invalid stored usage"))
                .transpose()
        })
        .await
    }

    /// Import source revisions atomically. Replays and out-of-order updates are
    /// ignored; the cursor is advanced in the SAME transaction as the records.
    pub async fn import(
        &self,
        records: Vec<Record>,
        source_cursor: Option<(String, u64)>,
    ) -> Result<()> {
        self.import_with_state(records, source_cursor, Vec::new())
            .await
    }

    pub async fn import_with_state(
        &self,
        records: Vec<Record>,
        source_cursor: Option<(String, u64)>,
        state: Vec<(String, String)>,
    ) -> Result<()> {
        self.run(move |db| {
            let tx = db.transaction()?;
            for (key, value) in state {
                tx.execute(
                    "INSERT INTO usage_state VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    params![key, value],
                )?;
            }
            for record in records {
                ensure!(
                    !record.id.is_empty() && record.revision > 0,
                    "invalid usage record identity"
                );
                record.context.validate()?;
                let revision = sql_u64(record.revision, "usage revision")?;
                let old: Option<u64> = tx
                    .query_row(
                        "SELECT revision FROM usage_records WHERE id=?",
                        [&record.id],
                        |r| read_u64(r, 0),
                    )
                    .optional()?;
                if old.is_some_and(|v| v >= record.revision) {
                    continue;
                }
                let seq: i64 = tx.query_row(
                    "UPDATE usage_meta SET sequence=sequence+1 WHERE id=1 RETURNING sequence",
                    [],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO usage_records VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,sequence=excluded.sequence,resource=excluded.resource,body=excluded.body",
                    params![
                        record.id,
                        revision,
                        seq,
                        record.context.resource_id,
                        serde_json::to_string(&record)?
                    ],
                )?;
            }
            if let Some((source, cursor)) = source_cursor {
                let cursor = sql_u64(cursor, "usage cursor")?;
                tx.execute(
                    "INSERT INTO usage_cursors VALUES(?1,?2) ON CONFLICT(source) DO UPDATE SET cursor=MAX(cursor,excluded.cursor)",
                    params![source, cursor],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn cursor(&self, source: &str) -> Result<u64> {
        let source = source.to_string();
        self.run(move |db| {
            Ok(db
                .query_row(
                    "SELECT cursor FROM usage_cursors WHERE source=?",
                    [source],
                    |r| read_u64(r, 0),
                )
                .optional()?
                .unwrap_or(0))
        })
        .await
    }

    pub async fn records(&self, resource: String, limit: usize) -> Result<(Vec<Record>, bool)> {
        let limit = limit.clamp(1, 100_000);
        self.run(move |db| {
            let mut statement = db.prepare(
                "SELECT body FROM usage_records WHERE resource=?1 ORDER BY sequence LIMIT ?2",
            )?;
            let rows = statement
                .query_map(params![resource, (limit + 1) as i64], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let truncated = rows.len() > limit;
            let records = rows
                .into_iter()
                .take(limit)
                .map(|body| serde_json::from_str(&body).context("invalid stored usage"))
                .collect::<Result<Vec<_>>>()?;
            Ok((records, truncated))
        })
        .await
    }

    pub async fn page(&self, after: u64, resource: Option<String>, limit: usize) -> Result<Page> {
        ensure!(after <= i64::MAX as u64, "invalid cursor");
        let limit = limit.clamp(1, 1000);
        let identity = self.1.to_string();
        self.run(move |db| {
            let mut statement = db.prepare(
                "SELECT sequence,body FROM usage_records WHERE sequence>?1 AND (?2 IS NULL OR resource=?2) ORDER BY sequence LIMIT ?3",
            )?;
            let rows = statement
                .query_map(params![after as i64, resource, (limit + 1) as i64], |r| {
                    Ok((read_u64(r, 0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let more = rows.len() > limit;
            let mut page = Page {
                cursor: after,
                has_more: more,
                records: Vec::new(),
                journal_id: identity,
                warnings: Vec::new(),
            };
            for (seq, body) in rows.into_iter().take(limit) {
                page.cursor = seq;
                page.records.push(serde_json::from_str(&body)?);
            }
            Ok(page)
        })
        .await
    }
}
