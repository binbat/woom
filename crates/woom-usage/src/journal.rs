use crate::{Page, Record};
use anyhow::Result;
use std::path::Path;

use crate::postgres_journal::PostgresJournal;
use crate::sqlite_journal::SqliteJournal;

#[derive(Clone)]
pub enum Journal {
    Sqlite(SqliteJournal),
    Postgres(PostgresJournal),
}

impl Journal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        SqliteJournal::open(path).map(Self::Sqlite)
    }

    pub async fn connect_postgres(database_url: &str) -> Result<Self> {
        PostgresJournal::connect(database_url)
            .await
            .map(Self::Postgres)
    }

    pub async fn set_state(&self, key: &str, value: &str) -> Result<()> {
        match self {
            Self::Sqlite(journal) => journal.set_state(key, value).await,
            Self::Postgres(journal) => journal.set_state(key, value).await,
        }
    }

    pub async fn states(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        match self {
            Self::Sqlite(journal) => journal.states(prefix).await,
            Self::Postgres(journal) => journal.states(prefix).await,
        }
    }

    pub async fn get(&self, id: &str) -> Result<Option<Record>> {
        match self {
            Self::Sqlite(journal) => journal.get(id).await,
            Self::Postgres(journal) => journal.get(id).await,
        }
    }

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
        match self {
            Self::Sqlite(journal) => {
                journal
                    .import_with_state(records, source_cursor, state)
                    .await
            }
            Self::Postgres(journal) => {
                journal
                    .import_with_state(records, source_cursor, state)
                    .await
            }
        }
    }

    pub async fn cursor(&self, source: &str) -> Result<u64> {
        match self {
            Self::Sqlite(journal) => journal.cursor(source).await,
            Self::Postgres(journal) => journal.cursor(source).await,
        }
    }

    pub async fn page(&self, after: u64, resource: Option<String>, limit: usize) -> Result<Page> {
        match self {
            Self::Sqlite(journal) => journal.page(after, resource, limit).await,
            Self::Postgres(journal) => journal.page(after, resource, limit).await,
        }
    }

    /// Current records for one meeting, bounded by `limit`. The boolean is
    /// true when more rows exist, so a caller can flag a truncated report
    /// instead of presenting partial totals as exact.
    pub async fn records(&self, resource: String, limit: usize) -> Result<(Vec<Record>, bool)> {
        match self {
            Self::Sqlite(journal) => journal.records(resource, limit).await,
            Self::Postgres(journal) => journal.records(resource, limit).await,
        }
    }
}
