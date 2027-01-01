// SPDX-License-Identifier: AGPL-3.0-or-later
//! How much the logs of an owner's jobs take together. If that is more than the server allows, the oldest logs of jobs that
//! are over go first; if there are none, the rest of a running job's log is not kept, and the log says so. The lines are in
//! the tables of kernoid's queue, which has no way to remove one job (asked for there), so this does it.

use kernoid_platform::jobs::runner::{LogLine, MAX_LINE, Stream};
use uuid::Uuid;

use super::{JobLine, Jobs, failed, queue_failed};
use crate::{
    AppError,
    database::{Database, with_pool},
};

/// What a line takes beside its text, about: many short ones are not for nothing.
const LINE: i64 = 64;

/// A job whose log is written.
#[derive(Debug, sqlx::FromRow)]
struct Writing {
    id: String,
    owner: String,
    attempts: i64,
    log_ended: Option<i64>,
}

impl Jobs {
    /// Before lines of a job of the queue are kept, which a runner of `account` sent: makes room for them, or leaves them
    /// out. Nothing changes if it is not that runner's job; the queue refuses the lines then.
    pub async fn make_room(&self, job: Uuid, account: &str, lines: &mut Vec<LogLine>) -> Result<(), AppError> {
        let (most, Some(first)) = (self.limits.logs as i64, lines.first().map(|line| line.seq)) else { return Ok(()) };
        if most == 0 || self.queue.runner_holding(job, account).await.map_err(queue_failed)?.is_none() {
            return Ok(());
        }
        let of: Option<Writing> = with_pool!(&self.database, pool => {
            sqlx::query_as("SELECT id, owner, attempts, log_ended FROM plektaro_jobs WHERE queue_job = $1")
                .bind(job.to_string()).fetch_optional(pool).await.map_err(failed)?
        });
        let Some(of) = of else { return Ok(()) };
        if of.log_ended == Some(of.attempts) {
            lines.clear();
            return Ok(());
        }
        let size: i64 = lines.iter().map(|line| line.text.len().min(MAX_LINE) as i64 + LINE).sum();
        let over = self.logs_of(&of.owner).await? + size - most;
        if over <= 0 || self.remove_logs(&of.owner, over).await? {
            return Ok(());
        }
        change!(&self.database, "UPDATE plektaro_jobs SET log_ended = $2 WHERE id = $1", &of.id, of.attempts)?;
        let text = format!(
            "plektaro: the rest of this log is not kept: the logs of {} take {} MiB, as much as the server allows",
            of.owner,
            most >> 20
        );
        *lines = vec![LogLine { seq: first, stream: Stream::Event, text }];
        Ok(())
    }

    /// Notes how much the log of a job of the queue takes, after lines were kept.
    pub async fn measure_log(&self, job: Uuid) -> Result<(), AppError> {
        let job = job.to_string();
        match &self.database {
            Database::Sqlite(pool) => sqlx::query(
                "UPDATE plektaro_jobs SET log_size = (SELECT COALESCE(SUM(octet_length(text) + $2), 0)
                     FROM queue_logs WHERE job = $1) WHERE queue_job = $1",
            )
            .bind(&job)
            .bind(LINE)
            .execute(pool)
            .await
            .map(drop),
            Database::Postgres(pool) => sqlx::query(
                "UPDATE plektaro_jobs SET log_size = (SELECT COALESCE(SUM(octet_length(text) + $2), 0)::bigint
                     FROM queue_logs WHERE job = $1::uuid) WHERE queue_job = $1",
            )
            .bind(&job)
            .bind(LINE)
            .execute(pool)
            .await
            .map(drop),
        }
        .map_err(failed)
    }

    /// Measures the logs from before the server did so as they were written, some at a time.
    pub(super) async fn measure_logs(&self) -> Result<(), AppError> {
        let jobs: Vec<(String, Option<String>)> = with_pool!(&self.database, pool => {
            sqlx::query_as("SELECT id, queue_job FROM plektaro_jobs WHERE log_size IS NULL LIMIT 1000")
                .fetch_all(pool).await.map_err(failed)?
        });
        for (id, queue_job) in jobs {
            match queue_job.and_then(|job| job.parse().ok()) {
                Some(job) => self.measure_log(job).await?,
                // From before the queue was kernoid's, or it never ran.
                None => {
                    change!(
                        &self.database,
                        "UPDATE plektaro_jobs SET log_size = (SELECT CAST(COALESCE(SUM(octet_length(line) + $2), 0) AS BIGINT)
                             FROM plektaro_job_logs WHERE job = $1) WHERE id = $1",
                        &id,
                        LINE
                    )?;
                }
            }
        }
        Ok(())
    }

    /// What the logs of an owner's jobs take, in bytes.
    pub(super) async fn logs_of(&self, owner: &str) -> Result<i64, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "SELECT CAST(COALESCE(SUM(log_size), 0) AS BIGINT) FROM plektaro_jobs WHERE owner = $1 AND log_size > 0",
            )
            .bind(owner).fetch_one(pool).await.map_err(failed)
        })
    }

    /// Removes the logs of the owner's jobs that ended first, until `bytes` are free. False: there are not as many.
    async fn remove_logs(&self, owner: &str, mut bytes: i64) -> Result<bool, AppError> {
        let mut settled = false;
        while bytes > 0 {
            let oldest: Option<(String, Option<String>, i64)> = with_pool!(&self.database, pool => {
                sqlx::query_as(
                    "SELECT id, queue_job, log_size FROM plektaro_jobs WHERE owner = $1 AND log_size > 0
                     AND state IN ('done', 'failed', 'cancelled', 'skipped') ORDER BY finished, id LIMIT 1",
                )
                .bind(owner).fetch_optional(pool).await.map_err(failed)?
            });
            let Some((id, queue_job, size)) = oldest else {
                if settled {
                    return Ok(false);
                }
                // One may be over in the queue, which is not noted here yet.
                self.settle_ended(owner).await?;
                settled = true;
                continue;
            };
            self.remove_log(&id, queue_job.as_deref()).await?;
            bytes -= size;
        }
        Ok(true)
    }

    /// Removes the log of a job that is over, with the queue's record of it: how it ended is noted here.
    async fn remove_log(&self, id: &str, queue_job: Option<&str>) -> Result<(), AppError> {
        // The queue's lines go with its job.
        let of_queue = match &self.database {
            Database::Sqlite(_) => "DELETE FROM queue_jobs WHERE id = $1 AND state NOT IN ('ready', 'running')",
            Database::Postgres(_) => "DELETE FROM queue_jobs WHERE id = $1::uuid AND state NOT IN ('ready', 'running')",
        };
        let removed: Result<(), sqlx::Error> = with_pool!(&self.database, pool => {
            async {
                let mut tx = pool.begin().await?;
                sqlx::query("UPDATE plektaro_jobs SET log_size = 0, log_removed = $2 WHERE id = $1")
                    .bind(id).bind(true).execute(&mut *tx).await?;
                sqlx::query("DELETE FROM plektaro_job_logs WHERE job = $1").bind(id).execute(&mut *tx).await?;
                if let Some(job) = queue_job {
                    sqlx::query(of_queue).bind(job).execute(&mut *tx).await?;
                }
                tx.commit().await
            }.await
        });
        removed.map_err(failed)
    }
}

/// What is left of a log that was removed.
pub(super) fn removed(at: i64) -> JobLine {
    let line = "plektaro: this log was removed to make room for later ones".into();
    JobLine { seq: 1, at, stream: "event".into(), line }
}
