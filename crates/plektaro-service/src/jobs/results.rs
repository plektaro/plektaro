// SPDX-License-Identifier: AGPL-3.0-or-later
//! The results of jobs (RFC 0002, 7): files a runner sends when a job ended well, for the jobs that need it and for
//! people. The bytes are in the store of large files, each job's apart from the others', so that they go with it.

use std::{collections::HashMap, time::Duration};

use bytes::Bytes;
use plektaro_core::{Repo, events::Built};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{JobError, JobRow, Jobs, failed};
use crate::{
    AppError,
    blobs::{Blobs, ObjectStream},
    ci::{JobSpec, result_name},
    database::with_pool,
};

/// Where the results are, and for how long.
#[derive(Debug, Clone)]
pub(super) struct Kept {
    blobs: Blobs,
    time: Duration,
}

/// A result of a job.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobResult {
    /// Its name: its path with `/` as `_`.
    pub name: String,
    /// The SHA-256 of its bytes, in lower-case hexadecimal.
    pub sha256: String,
    /// Its size in bytes.
    pub size: i64,
    /// Whether its time was over, and its bytes are gone.
    pub removed: bool,
}

/// A result of another job that a job is handed.
#[derive(Debug, Clone)]
pub(super) struct Input {
    /// The id of the job that built it.
    of: String,
    /// The size of the file.
    size: i64,
    /// What a deployment's request says of it.
    pub built: Built,
}

/// What a runner is told of the files it fetches for a job, with the job's `token`.
pub(super) fn told(inputs: &[Input], token: &str) -> serde_json::Value {
    let file = |input: &Input| {
        let Built { job, name, sha256 } = &input.built;
        json!({"job": job, "name": name, "sha256": sha256, "size": input.size})
    };
    json!({"token": token, "files": inputs.iter().map(file).collect::<Vec<_>>()})
}

fn none(name: &str) -> AppError {
    JobError::NotFound(format!("result {name}")).into()
}

impl Jobs {
    /// Keeps results in `blobs` ([`Blobs::open_results`]), each for `time` after its job ended.
    pub fn keep_results(mut self, blobs: Blobs, time: Duration) -> Self {
        self.results = Some(Kept { blobs, time });
        self
    }

    /// The store of the results of the job `id`.
    fn store(&self, id: &str) -> Result<Blobs, AppError> {
        let kept = self.results.as_ref().ok_or_else(|| JobError::Invalid("this server keeps no results".into()))?;
        Ok(kept.blobs.part(id).map_err(JobError::Blob)?)
    }

    /// Keeps a result of a job of the queue that a runner holds: one that `.plektaro/ci.toml` names.
    pub async fn put_result(&self, queue_job: Uuid, name: &str, bytes: Bytes) -> Result<(), AppError> {
        let Some(job) = self.of_queue(queue_job).await? else { return Err(none(name)) };
        if !job.spec()?.results.iter().any(|path| result_name(path).as_deref() == Some(name)) {
            return Err(JobError::Invalid(format!("the job names no result {name}")).into());
        }
        let (size, of) = (bytes.len() as u64, bytes.clone());
        let hashed = tokio::task::spawn_blocking(move || Sha256::digest(&of)).await;
        let hash = hashed.map_err(|e| JobError::Invalid(e.to_string()))?;
        let sha256: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        // The row first: what is in the store is never without one, which it is removed by.
        change!(
            &self.database,
            "INSERT INTO plektaro_results (job, name, sha256, size) VALUES ($1, $2, $3, $4)
             ON CONFLICT (job, name) DO UPDATE SET sha256 = excluded.sha256, size = excluded.size",
            &job.id,
            name,
            &sha256,
            size as i64
        )?;
        let body = futures_util::stream::iter([Ok::<_, std::io::Error>(bytes)]);
        self.store(&job.id)?.put_verified(&sha256, size, body).await.map_err(JobError::Blob)?;
        Ok(())
    }

    /// The results of the jobs of a run, by the job's id. Those of a job that did not end well count for nothing: they
    /// may not be whole.
    pub(super) async fn results_of(&self, repo: &Repo, run: i64) -> Result<HashMap<String, Vec<JobResult>>, AppError> {
        let rows: Vec<(String, String, String, i64, bool)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT r.job, r.name, r.sha256, r.size, r.removed FROM plektaro_results r
                 JOIN plektaro_jobs j ON j.id = r.job
                 WHERE j.owner = $1 AND j.name = $2 AND j.run = $3 AND j.state = 'done' ORDER BY r.name",
            )
            .bind(&repo.owner).bind(&repo.name).bind(run).fetch_all(pool).await.map_err(failed)?
        });
        let mut found: HashMap<String, Vec<JobResult>> = HashMap::new();
        for (job, name, sha256, size, removed) in rows {
            found.entry(job).or_default().push(JobResult { name, sha256, size, removed });
        }
        Ok(found)
    }

    /// The results a job is handed: those of the jobs it needs, in order. None in a container, which sees nothing of its
    /// runner's.
    pub(super) async fn inputs(&self, job: &JobRow, spec: &JobSpec) -> Result<Vec<Input>, AppError> {
        if spec.image.is_some() || spec.needs.is_empty() {
            return Ok(Vec::new());
        }
        let repo = job.repo()?;
        let mut results = self.results_of(&repo, job.run).await?;
        let mut inputs = Vec::new();
        for needed in self.jobs_of(&repo, job.run).await? {
            if !spec.needs.contains(&needed.title) {
                continue;
            }
            let found = results.remove(&needed.id).unwrap_or_default();
            inputs.extend(found.into_iter().map(|result| Input {
                of: needed.id.clone(),
                size: result.size,
                built: Built { job: needed.title.clone(), name: result.name, sha256: result.sha256 },
            }));
        }
        inputs.sort_by(|a, b| a.built.cmp(&b.built));
        Ok(inputs)
    }

    /// Whether the store still has what a job is handed; if not, what is gone.
    pub(super) async fn still_there(&self, inputs: &[Input]) -> Result<(), AppError> {
        for Input { of, built, .. } in inputs {
            if self.store(of)?.size(&built.sha256).await.map_err(JobError::Blob)?.is_none() {
                let gone = format!("the result {} of the job {} is gone", built.name, built.job);
                return Err(JobError::Invalid(gone).into());
            }
        }
        Ok(())
    }

    /// A result of a job of a run, with its size.
    pub async fn result(
        &self,
        repo: &Repo,
        run: i64,
        title: &str,
        name: &str,
    ) -> Result<(u64, ObjectStream), AppError> {
        let job = self.jobs_of(repo, run).await?.into_iter().find(|job| job.title == title);
        let Some(job) = job else { return Err(none(name)) };
        let results = self.results_of(repo, run).await?.remove(&job.id).unwrap_or_default();
        match results.into_iter().find(|result| result.name == name) {
            Some(result) if result.removed => {
                Err(JobError::NotFound(format!("result {name} any more: its time was over")).into())
            }
            Some(result) => Ok(self.store(&job.id)?.get(&result.sha256).await.map_err(JobError::Blob)?),
            None => Err(none(name)),
        }
    }

    /// A result the running job with this token is handed. None if it is no token of one.
    pub async fn input(&self, token: &str, title: &str, name: &str) -> Result<Option<(u64, ObjectStream)>, AppError> {
        let Some(job) = self.running(token).await? else { return Ok(None) };
        let inputs = self.inputs(&job, &job.spec()?).await?;
        let found = inputs.into_iter().find(|input| input.built.job == title && input.built.name == name);
        let Some(found) = found else { return Err(none(name)) };
        Ok(Some(self.store(&found.of)?.get(&found.built.sha256).await.map_err(JobError::Blob)?))
    }

    /// Removes the results whose time is over.
    pub(super) async fn tidy_results(&self) -> Result<(), AppError> {
        match &self.results {
            Some(kept) => self.remove_results(crate::accounts::now() - kept.time.as_millis() as i64).await,
            None => Ok(()),
        }
    }

    /// Removes the results of jobs that ended before `before`, unless a job of their run may still need them.
    pub(super) async fn remove_results(&self, before: i64) -> Result<(), AppError> {
        let jobs: Vec<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "SELECT DISTINCT r.job FROM plektaro_results r JOIN plektaro_jobs j ON j.id = r.job
                 WHERE r.removed = $1 AND j.finished < $2 AND NOT EXISTS (
                     SELECT 1 FROM plektaro_jobs o WHERE o.owner = j.owner AND o.name = j.name AND o.run = j.run
                     AND o.state NOT IN ('done', 'failed', 'cancelled', 'skipped')) LIMIT 1000",
            )
            .bind(false).bind(before).fetch_all(pool).await.map_err(failed)?
        });
        for job in jobs {
            self.store(&job)?.clear().await.map_err(JobError::Blob)?;
            change!(&self.database, "UPDATE plektaro_results SET removed = $2 WHERE job = $1", &job, true)?;
        }
        Ok(())
    }
}
