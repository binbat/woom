use serde_json::Value;
use sqlx::PgPool;
use sqlx_core::{query::query, row::Row};

use crate::store::{Store, StoreError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub resource: String,
    pub owner: String,
    pub epoch: i64,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub kind: String,
    pub resource: String,
    pub payload: Value,
    pub status: String,
    pub owner: Option<String>,
    pub epoch: i64,
    pub attempt: i32,
    pub error: String,
}

impl Store {
    pub(crate) fn pool(&self) -> Option<&PgPool> {
        self.postgres.as_ref()
    }

    pub(crate) async fn ensure_execution_schema(
        connection: &mut sqlx::PgConnection,
    ) -> Result<(), StoreError> {
        query(
            "CREATE TABLE IF NOT EXISTS woom_leases (
                resource TEXT PRIMARY KEY,
                owner TEXT NOT NULL,
                epoch BIGINT NOT NULL,
                expires_at TIMESTAMPTZ NOT NULL,
                draining BOOLEAN NOT NULL DEFAULT FALSE,
                updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
            )",
        )
        .execute(&mut *connection)
        .await?;
        query(
            "CREATE TABLE IF NOT EXISTS woom_jobs (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                resource TEXT NOT NULL,
                queue TEXT NOT NULL DEFAULT 'default',
                payload JSONB NOT NULL,
                status TEXT NOT NULL,
                owner TEXT,
                epoch BIGINT NOT NULL DEFAULT 0,
                attempt INTEGER NOT NULL DEFAULT 0,
                available_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                lease_expires_at TIMESTAMPTZ,
                error TEXT NOT NULL DEFAULT '',
                created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                UNIQUE (kind, resource)
            )",
        )
        .execute(&mut *connection)
        .await?;
        query(
            "ALTER TABLE woom_jobs ADD COLUMN IF NOT EXISTS queue TEXT NOT NULL DEFAULT 'default'",
        )
        .execute(&mut *connection)
        .await?;
        query(
            "CREATE INDEX IF NOT EXISTS woom_jobs_queue_claim_idx
             ON woom_jobs (kind, queue, status, available_at, lease_expires_at, created_at)",
        )
        .execute(&mut *connection)
        .await?;
        query(
            "CREATE TABLE IF NOT EXISTS woom_job_chunks (
                job_id TEXT NOT NULL REFERENCES woom_jobs(id) ON DELETE CASCADE,
                chunk_key TEXT NOT NULL,
                payload JSONB NOT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                PRIMARY KEY (job_id, chunk_key)
            )",
        )
        .execute(&mut *connection)
        .await?;
        Ok(())
    }

    pub async fn acquire_lease(
        &self,
        resource: &str,
        owner: &str,
        ttl_seconds: i64,
    ) -> Result<Option<Lease>, StoreError> {
        let Some(pool) = self.pool() else {
            return Ok(Some(Lease {
                resource: resource.into(),
                owner: owner.into(),
                epoch: 1,
            }));
        };
        let row = query(
            "INSERT INTO woom_leases (resource, owner, epoch, expires_at)
             VALUES ($1, $2, 1, now() + ($3 * INTERVAL '1 second'))
             ON CONFLICT (resource) DO UPDATE SET
                owner = EXCLUDED.owner,
                epoch = CASE WHEN woom_leases.owner = EXCLUDED.owner
                    THEN woom_leases.epoch ELSE woom_leases.epoch + 1 END,
                expires_at = EXCLUDED.expires_at,
                updated_at = now()
             WHERE NOT woom_leases.draining
               AND (woom_leases.owner = EXCLUDED.owner OR woom_leases.expires_at <= now())
             RETURNING resource, owner, epoch",
        )
        .bind(resource)
        .bind(owner)
        .bind(ttl_seconds.max(1))
        .fetch_optional(pool)
        .await?;
        Ok(row.map(|row| Lease {
            resource: row.get("resource"),
            owner: row.get("owner"),
            epoch: row.get("epoch"),
        }))
    }

    pub async fn lease_valid(&self, lease: &Lease) -> Result<bool, StoreError> {
        let Some(pool) = self.pool() else {
            return Ok(true);
        };
        let row = query(
            "SELECT EXISTS (
                SELECT 1 FROM woom_leases
                WHERE resource = $1 AND owner = $2 AND epoch = $3 AND expires_at > now()
            ) AS valid",
        )
        .bind(&lease.resource)
        .bind(&lease.owner)
        .bind(lease.epoch)
        .fetch_one(pool)
        .await?;
        Ok(row.get("valid"))
    }

    pub async fn drain_lease(&self, lease: &Lease) -> Result<(), StoreError> {
        if let Some(pool) = self.pool() {
            query(
                "UPDATE woom_leases SET draining = TRUE, updated_at = now()
                 WHERE resource = $1 AND owner = $2 AND epoch = $3",
            )
            .bind(&lease.resource)
            .bind(&lease.owner)
            .bind(lease.epoch)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    pub async fn release_lease(&self, lease: &Lease) -> Result<(), StoreError> {
        if let Some(pool) = self.pool() {
            query(
                "UPDATE woom_leases SET owner = '', expires_at = now(), draining = FALSE, updated_at = now()
                 WHERE resource = $1 AND owner = $2 AND epoch = $3",
            )
            .bind(&lease.resource)
            .bind(&lease.owner)
            .bind(lease.epoch)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    pub async fn enqueue_job(
        &self,
        kind: &str,
        resource: &str,
        payload: Value,
        force: bool,
    ) -> Result<bool, StoreError> {
        self.enqueue_job_on_queue("default", kind, resource, payload, force)
            .await
    }

    pub async fn enqueue_job_on_queue(
        &self,
        queue: &str,
        kind: &str,
        resource: &str,
        payload: Value,
        force: bool,
    ) -> Result<bool, StoreError> {
        let Some(pool) = self.pool() else {
            return Ok(true);
        };
        let id = uuid::Uuid::new_v4().to_string();
        let row = query(
            "WITH reset AS (
                INSERT INTO woom_jobs (id, kind, resource, queue, payload, status)
                VALUES ($1, $2, $3, $4, $5, 'pending')
                ON CONFLICT (kind, resource) DO UPDATE SET
                    queue = EXCLUDED.queue,
                    payload = EXCLUDED.payload,
                    status = 'pending',
                    owner = NULL,
                    epoch = woom_jobs.epoch + 1,
                    attempt = 0,
                    available_at = now(),
                    lease_expires_at = NULL,
                    error = '',
                    updated_at = now()
                WHERE woom_jobs.status IN ('completed', 'failed', 'interrupted')
                   OR ($6 AND woom_jobs.status != 'running')
                   OR (woom_jobs.kind = 'recording_reconcile' AND woom_jobs.status = 'running')
                RETURNING id
             ), cleared AS (
                DELETE FROM woom_job_chunks WHERE job_id = (SELECT id FROM reset)
             )
             SELECT id FROM reset",
        )
        .bind(id)
        .bind(kind)
        .bind(resource)
        .bind(queue)
        .bind(payload)
        .bind(force)
        .fetch_optional(pool)
        .await?;
        Ok(row.is_some())
    }

    pub async fn claim_job(
        &self,
        kind: &str,
        owner: &str,
        ttl_seconds: i64,
    ) -> Result<Option<Job>, StoreError> {
        self.claim_job_on_queue("default", kind, owner, ttl_seconds)
            .await
    }

    pub async fn claim_job_on_queue(
        &self,
        queue: &str,
        kind: &str,
        owner: &str,
        ttl_seconds: i64,
    ) -> Result<Option<Job>, StoreError> {
        let Some(pool) = self.pool() else {
            return Ok(None);
        };
        let row = query(
            "WITH candidate AS (
                SELECT id FROM woom_jobs
                WHERE kind = $1 AND queue = $4 AND available_at <= now()
                  AND (status = 'pending' OR (status = 'running' AND lease_expires_at <= now()))
                ORDER BY created_at
                LIMIT 1
                FOR UPDATE SKIP LOCKED
             )
             UPDATE woom_jobs SET
                status = 'running',
                owner = $2,
                epoch = woom_jobs.epoch + 1,
                attempt = woom_jobs.attempt + 1,
                lease_expires_at = now() + ($3 * INTERVAL '1 second'),
                updated_at = now()
             WHERE id = (SELECT id FROM candidate)
             RETURNING id, kind, resource, payload, status, owner, epoch, attempt, error",
        )
        .bind(kind)
        .bind(owner)
        .bind(ttl_seconds.max(1))
        .bind(queue)
        .fetch_optional(pool)
        .await?;
        Ok(row.map(job_from_row))
    }

    pub async fn renew_job(&self, job: &Job, ttl_seconds: i64) -> Result<bool, StoreError> {
        let Some(pool) = self.pool() else {
            return Ok(true);
        };
        let result = query(
            "UPDATE woom_jobs SET lease_expires_at = now() + ($4 * INTERVAL '1 second'), updated_at = now()
             WHERE id = $1 AND owner = $2 AND epoch = $3 AND status = 'running'",
        )
        .bind(&job.id)
        .bind(&job.owner)
        .bind(job.epoch)
        .bind(ttl_seconds.max(1))
        .execute(pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn complete_job(&self, job: &Job) -> Result<bool, StoreError> {
        let Some(pool) = self.pool() else {
            return Ok(true);
        };
        let result = query(
            "UPDATE woom_jobs SET status = 'completed', owner = NULL, lease_expires_at = NULL, updated_at = now()
             WHERE id = $1 AND owner = $2 AND epoch = $3 AND status = 'running'",
        )
        .bind(&job.id)
        .bind(&job.owner)
        .bind(job.epoch)
        .execute(pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn fail_job(
        &self,
        job: &Job,
        message: &str,
        retry_seconds: i64,
    ) -> Result<(), StoreError> {
        if let Some(pool) = self.pool() {
            query(
                "UPDATE woom_jobs SET
                    status = CASE WHEN attempt < 5 THEN 'pending' ELSE 'failed' END,
                    owner = NULL,
                    lease_expires_at = NULL,
                    available_at = now() + ($4 * INTERVAL '1 second'),
                    error = $5,
                    updated_at = now()
                 WHERE id = $1 AND owner = $2 AND epoch = $3 AND status = 'running'",
            )
            .bind(&job.id)
            .bind(&job.owner)
            .bind(job.epoch)
            .bind(retry_seconds.max(0))
            .bind(message)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    pub async fn save_job_chunk(
        &self,
        job_id: &str,
        key: &str,
        payload: Value,
    ) -> Result<(), StoreError> {
        if let Some(pool) = self.pool() {
            query(
                "INSERT INTO woom_job_chunks (job_id, chunk_key, payload)
                 VALUES ($1, $2, $3) ON CONFLICT (job_id, chunk_key) DO NOTHING",
            )
            .bind(job_id)
            .bind(key)
            .bind(payload)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    pub async fn job_chunk(&self, job_id: &str, key: &str) -> Result<Option<Value>, StoreError> {
        let Some(pool) = self.pool() else {
            return Ok(None);
        };
        let row = query("SELECT payload FROM woom_job_chunks WHERE job_id = $1 AND chunk_key = $2")
            .bind(job_id)
            .bind(key)
            .fetch_optional(pool)
            .await?;
        Ok(row.map(|row| row.get("payload")))
    }
}

fn job_from_row(row: sqlx::PgRow) -> Job {
    Job {
        id: row.get("id"),
        kind: row.get("kind"),
        resource: row.get("resource"),
        payload: row.get("payload"),
        status: row.get("status"),
        owner: row.get("owner"),
        epoch: row.get("epoch"),
        attempt: row.get("attempt"),
        error: row.get("error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn expired_job_lease_can_be_claimed_by_another_worker() {
        let url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
        let store = Store::connect(&url).await.unwrap();
        let resource = uuid::Uuid::new_v4().to_string();
        let kind = format!("takeover-{resource}");
        store
            .enqueue_job(&kind, &resource, serde_json::json!({"value": 1}), false)
            .await
            .unwrap();
        let abandoned = store
            .claim_job(&kind, "worker-a", 1)
            .await
            .unwrap()
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let takeover = store
            .claim_job(&kind, "worker-b", 30)
            .await
            .unwrap()
            .unwrap();
        assert!(takeover.epoch > abandoned.epoch);
        assert!(!store.renew_job(&abandoned, 30).await.unwrap());
        assert!(store.complete_job(&takeover).await.unwrap());
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn force_does_not_interrupt_running_jobs() {
        let store = Store::connect(&std::env::var("WOOM_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let resource = uuid::Uuid::new_v4().to_string();
        let kind = format!("artifact-test-{resource}");
        store
            .enqueue_job(&kind, &resource, serde_json::json!({"value": 1}), false)
            .await
            .unwrap();
        let job = store
            .claim_job(&kind, "worker-a", 60)
            .await
            .unwrap()
            .unwrap();
        assert!(!store
            .enqueue_job_on_queue(
                "default",
                &kind,
                &resource,
                serde_json::json!({"value": 2}),
                true,
            )
            .await
            .unwrap());
        assert!(store.renew_job(&job, 60).await.unwrap());
        assert!(store.complete_job(&job).await.unwrap());
        assert!(store
            .enqueue_job_on_queue(
                "default",
                &kind,
                &resource,
                serde_json::json!({"value": 2}),
                true,
            )
            .await
            .unwrap());
        let regenerated = store
            .claim_job(&kind, "worker-b", 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(regenerated.payload["value"], 2);
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn jobs_are_claimed_only_by_their_gateway_queue() {
        let store = Store::connect(&std::env::var("WOOM_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let resource = uuid::Uuid::new_v4().to_string();
        store
            .enqueue_job_on_queue(
                "gateway-a",
                "artifact",
                &resource,
                serde_json::json!({"kind": "minutes"}),
                false,
            )
            .await
            .unwrap();
        assert!(store
            .claim_job_on_queue("gateway-b", "artifact", "worker-b", 60)
            .await
            .unwrap()
            .is_none());
        let job = store
            .claim_job_on_queue("gateway-a", "artifact", "worker-a", 60)
            .await
            .unwrap()
            .unwrap();
        assert!(store.complete_job(&job).await.unwrap());
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn reconcile_requests_supersede_active_jobs() {
        let store = Store::connect(&std::env::var("WOOM_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        sqlx_core::query::query("DELETE FROM woom_jobs WHERE kind = 'recording_reconcile'")
            .execute(store.pool().unwrap())
            .await
            .unwrap();
        let resource = uuid::Uuid::new_v4().to_string();
        let payload = serde_json::json!({"roomId": "room", "meetingNo": resource});
        store
            .enqueue_job("recording_reconcile", &resource, payload.clone(), false)
            .await
            .unwrap();
        let stale = store
            .claim_job("recording_reconcile", "worker-a", 60)
            .await
            .unwrap()
            .unwrap();
        assert!(store
            .enqueue_job("recording_reconcile", &resource, payload, false)
            .await
            .unwrap());
        let current = store
            .claim_job("recording_reconcile", "worker-b", 60)
            .await
            .unwrap()
            .unwrap();
        assert!(current.epoch > stale.epoch);
        assert!(!store.complete_job(&stale).await.unwrap());
        assert!(store.complete_job(&current).await.unwrap());
    }

    #[tokio::test]
    #[ignore = "requires WOOM_TEST_DATABASE_URL"]
    async fn leases_fence_owners_and_jobs_resume_from_checkpoints() {
        let url = std::env::var("WOOM_TEST_DATABASE_URL").unwrap();
        let store = Store::connect(&url).await.unwrap();
        let resource = uuid::Uuid::new_v4().to_string();
        let kind = format!("test-{resource}");
        let first = store
            .acquire_lease(&resource, "worker-a", 30)
            .await
            .unwrap()
            .unwrap();
        assert!(store
            .acquire_lease(&resource, "worker-b", 30)
            .await
            .unwrap()
            .is_none());
        store.release_lease(&first).await.unwrap();
        let second = store
            .acquire_lease(&resource, "worker-b", 30)
            .await
            .unwrap()
            .unwrap();
        assert!(second.epoch > first.epoch);
        assert!(!store.lease_valid(&first).await.unwrap());

        assert!(store
            .enqueue_job(&kind, &resource, serde_json::json!({"value": 1}), false)
            .await
            .unwrap());
        let job = store
            .claim_job(&kind, "worker-a", 30)
            .await
            .unwrap()
            .unwrap();
        assert!(store
            .claim_job(&kind, "worker-b", 30)
            .await
            .unwrap()
            .is_none());
        store
            .save_job_chunk(&job.id, "chunk-1", serde_json::json!({"text": "done"}))
            .await
            .unwrap();
        assert_eq!(
            store.job_chunk(&job.id, "chunk-1").await.unwrap(),
            Some(serde_json::json!({"text": "done"}))
        );
        assert!(store.renew_job(&job, 30).await.unwrap());
        assert!(store.complete_job(&job).await.unwrap());
        assert!(store
            .claim_job(&kind, "worker-b", 30)
            .await
            .unwrap()
            .is_none());
        assert!(store
            .enqueue_job(&kind, &resource, serde_json::json!({"value": 2}), false)
            .await
            .unwrap());
        let resumed = store
            .claim_job(&kind, "worker-b", 30)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.payload, serde_json::json!({"value": 2}));
        assert_eq!(store.job_chunk(&resumed.id, "chunk-1").await.unwrap(), None);
    }
}
