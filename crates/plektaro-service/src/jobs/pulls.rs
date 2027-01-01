// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs of pull requests. As a branch moves, all that bring it are due; [`AT_ONCE`] of them have a run at the same time,
//! and the others get theirs as those are over. So it is, too, with one whose owner has as many runs as the server allows. Until then each says that its jobs are yet to start.

use plektaro_core::Repo;

use super::{JobError, Jobs, PullOf, Started, failed};
use crate::{AppError, accounts::now, database::with_pool};

/// How many pull requests of one branch have a run that is not over, at most.
pub(super) const AT_ONCE: i64 = 20;
/// When one is tried again whose jobs could not start.
const AGAIN: i64 = 60_000;

/// A pull request whose jobs are yet to start.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct DuePull {
    owner: String,
    name: String,
    pub number: i64,
    base: String,
    head: String,
    /// What it is noted with: a later push notes it anew.
    pub run_due: i64,
    run_by: Option<String>,
}

impl Jobs {
    /// A pull request was opened, or opened again: starts its jobs, or has them wait for their turn. None start if it
    /// had a run of the commit its branch stands at that was not stopped for a later one.
    pub async fn pull_opened(&self, repo: &Repo, number: i64, by: Option<&str>) -> Result<(), AppError> {
        let head: Option<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "UPDATE plektaro_pulls SET run_due = $4, run_by = $5 WHERE owner = $1 AND name = $2 AND number = $3
                 RETURNING head",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(now()).bind(by)
            .fetch_optional(pool).await.map_err(failed)?
        });
        if let Some(head) = head {
            self.start_due_pulls_of(repo, &head).await?;
        }
        Ok(())
    }

    /// Whether jobs of an open pull request are yet to start.
    pub async fn pull_waits(&self, repo: &Repo, number: i64) -> Result<bool, AppError> {
        let due: Option<i64> = with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "SELECT run_due FROM plektaro_pulls WHERE owner = $1 AND name = $2 AND number = $3 AND state = 'open'
                 AND run_due IS NOT NULL",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).fetch_optional(pool).await.map_err(failed)?
        });
        Ok(due.is_some())
    }

    /// Notes the open pull requests that bring the branch `head`, as `by` moved it.
    pub(super) async fn note_pulls(&self, repo: &Repo, head: &str, by: Option<&str>) -> Result<(), AppError> {
        change!(
            &self.database,
            "UPDATE plektaro_pulls SET run_due = $4, run_by = $5
             WHERE owner = $1 AND name = $2 AND head = $3 AND state = 'open'",
            &repo.owner,
            &repo.name,
            head,
            now(),
            by
        )?;
        Ok(())
    }

    /// How many pull requests that bring the branch `head` wait for their turn.
    pub(super) async fn pulls_left(&self, repo: &Repo, head: &str) -> Result<i64, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM plektaro_pulls
                 WHERE owner = $1 AND name = $2 AND head = $3 AND state = 'open' AND run_due IS NOT NULL",
            )
            .bind(&repo.owner).bind(&repo.name).bind(head).fetch_one(pool).await.map_err(failed)
        })
    }

    /// The number of the last run of a repository; 0 if it has none.
    pub(super) async fn last_run(&self, repo: &Repo) -> Result<i64, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT COALESCE(MAX(number), 0) FROM plektaro_runs WHERE owner = $1 AND name = $2")
                .bind(&repo.owner).bind(&repo.name).fetch_one(pool).await.map_err(failed)
        })
    }

    /// The runs after `last` of pull requests that bring `commit` of a branch, whoever started them: the number of each
    /// pull request and its run.
    pub(super) async fn pull_runs_since(
        &self,
        repo: &Repo,
        reference: &str,
        commit: &str,
        last: i64,
    ) -> Result<Vec<(i64, i64)>, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT pull, number FROM plektaro_runs WHERE owner = $1 AND name = $2 AND reference = $3
                 AND commit_id = $4 AND number > $5 AND pull IS NOT NULL ORDER BY number",
            )
            .bind(&repo.owner).bind(&repo.name).bind(reference).bind(commit).bind(last)
            .fetch_all(pool).await.map_err(failed)
        })
    }

    /// Starts the jobs of the pull requests of a branch whose turn it is.
    pub(super) async fn start_due_pulls_of(&self, repo: &Repo, head: &str) -> Result<(), AppError> {
        self.start_pulls_of(Some((repo, head))).await
    }

    /// Starts the jobs of all pull requests whose turn it is.
    pub(super) async fn start_due_pulls(&self) -> Result<(), AppError> {
        self.start_pulls_of(None).await
    }

    async fn start_pulls_of(&self, of: Option<(&Repo, &str)>) -> Result<(), AppError> {
        let (owner, name, head) = match of {
            Some((repo, head)) => (Some(&repo.owner), Some(&repo.name), Some(head)),
            None => (None, None, None),
        };
        let due: Vec<DuePull> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                // Of each branch, the oldest that still fit beside those that have a run, unless the owner has as many as may be.
                "SELECT owner, name, number, base, head, run_due, run_by FROM
                     (SELECT owner, name, number, base, head, run_due, run_by,
                         ROW_NUMBER() OVER (PARTITION BY owner, name, head ORDER BY number) AS place
                      FROM plektaro_pulls WHERE run_due <= $1 AND state = 'open'
                         AND ($2 IS NULL OR (owner = $2 AND name = $3 AND head = $4))
                         AND owner NOT IN (SELECT owner FROM plektaro_open_runs GROUP BY owner HAVING COUNT(*) >= $6)) AS due
                 WHERE place + (SELECT COUNT(*) FROM plektaro_runs r
                     WHERE r.owner = due.owner AND r.name = due.name AND r.reference = 'refs/heads/' || due.head
                     AND r.pull IS NOT NULL AND NOT r.superseded
                     AND EXISTS (SELECT 1 FROM plektaro_jobs j WHERE j.owner = r.owner AND j.name = r.name
                         AND j.run = r.number AND j.state NOT IN ('done', 'failed', 'cancelled', 'skipped'))) <= $5
                 ORDER BY place, run_due, number LIMIT 100",
            )
            .bind(now()).bind(owner).bind(name).bind(head).bind(AT_ONCE).bind(self.most_runs())
            .fetch_all(pool).await.map_err(failed)?
        });
        for due in due {
            let repo = Repo::new(&due.owner, &due.name)?;
            // Another server on the same database may have it.
            if self.git.repositories.find(&repo).is_err() {
                continue;
            }
            // What is noted now: nothing more, or when to try again.
            let next = match self.start_pull(&repo, &due).await {
                Ok(_) => None,
                // It waits on.
                Err(AppError::Jobs(JobError::Full(..))) => continue,
                Err(error) => {
                    eprintln!(
                        "plektaro: the jobs of pull request #{} of {}/{}: {error}",
                        due.number, due.owner, due.name
                    );
                    Some(now() + AGAIN)
                }
            };
            change!(
                &self.database,
                "UPDATE plektaro_pulls SET run_due = $5 WHERE owner = $1 AND name = $2 AND number = $3 AND run_due = $4",
                &due.owner,
                &due.name,
                due.number,
                due.run_due,
                next
            )?;
        }
        Ok(())
    }

    /// Starts the jobs of a pull request at the commit its branch stands at. None if it had a run of that commit that was
    /// not stopped for a later one.
    async fn start_pull(&self, repo: &Repo, due: &DuePull) -> Result<Option<i64>, AppError> {
        let Some(commit) = self.git.branch(repo, &due.head).await? else { return Ok(None) };
        let had: i64 = with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM plektaro_runs
                 WHERE owner = $1 AND name = $2 AND pull = $3 AND commit_id = $4 AND superseded = $5",
            )
            .bind(&repo.owner).bind(&repo.name).bind(due.number).bind(&commit).bind(false)
            .fetch_one(pool).await.map_err(failed)?
        });
        if had > 0 {
            return Ok(None);
        }
        let pull = Started::Pull(PullOf { number: due.number, base: format!("refs/heads/{}", due.base) });
        let reference = format!("refs/heads/{}", due.head);
        self.start_for(repo, &reference, &commit, due.run_by.as_deref(), &pull, Some(super::Claim::Pull(due))).await
    }
}
