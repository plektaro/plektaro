// SPDX-License-Identifier: AGPL-3.0-or-later
//! Jobs that run by themselves (RFC 0002, 2): what the default branch says, and when each is due next. Every time is in
//! UTC. Times that passed while no server ran are made up for by one run.

use jiff::{Timestamp, tz::TimeZone};
use plektaro_core::Repo;

use super::{Jobs, Started, failed};
use crate::{AppError, accounts::now, ci, database::with_pool, work::RefChange};

/// A schedule whose time has come.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct Due {
    owner: String,
    name: String,
    /// The cron expression.
    pub cron: String,
    /// When it was to run, in milliseconds since 1970.
    #[sqlx(rename = "next")]
    pub at: i64,
    by_handle: Option<String>,
    /// When it runs after that.
    #[sqlx(skip)]
    pub next: i64,
}

/// The first time after `after` a schedule names, both in milliseconds since 1970.
fn next(cron: &str, after: i64) -> Option<i64> {
    let after = Timestamp::from_millisecond(after).ok()?;
    Some(ci::cron(cron).ok()?.next(after, &TimeZone::UTC)?.as_millisecond())
}

impl Jobs {
    /// After a push: notes when jobs run by themselves, if it moved the default branch. A deployment one of them asks for
    /// is `pusher`'s, whose push brought the commit.
    pub(crate) async fn plan(&self, repo: &Repo, changes: &[RefChange], pusher: Option<&str>) -> Result<(), AppError> {
        let default = self.git.references(repo).await?.default.map(|branch| format!("refs/heads/{branch}"));
        if changes.iter().any(|change| Some(&change.reference) == default.as_ref()) {
            self.plan_as_it_stands(repo, Some(pusher)).await?;
        }
        Ok(())
    }

    /// Notes what the default branch says now. `pusher`: whose push it was; none if it was no push.
    pub(super) async fn plan_as_it_stands(&self, repo: &Repo, pusher: Option<Option<&str>>) -> Result<(), AppError> {
        let text = match self.at(repo, None).await {
            Ok((_, commit)) => self.jobs_file(repo, &commit).await?.and_then(Result::ok).unwrap_or_default(),
            // It has no commit yet, or none any more.
            Err(_) => String::new(),
        };
        let wanted = ci::schedules(&text);
        let had: Vec<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT cron FROM plektaro_schedules WHERE owner = $1 AND name = $2")
                .bind(&repo.owner).bind(&repo.name).fetch_all(pool).await.map_err(failed)?
        });
        for gone in had.iter().filter(|cron| !wanted.contains(*cron)) {
            change!(
                &self.database,
                "DELETE FROM plektaro_schedules WHERE owner = $1 AND name = $2 AND cron = $3",
                &repo.owner,
                &repo.name,
                gone
            )?;
        }
        let at = now();
        if !wanted.is_empty() {
            // An open server has not noted every repository; as with its first run.
            change!(
                &self.database,
                "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (owner, name) DO NOTHING",
                &repo.owner,
                &repo.name,
                false,
                at
            )?;
        }
        for cron in &wanted {
            let Some(next) = next(cron, at) else { continue };
            // One that is there keeps its time: a push does not put it off.
            change!(
                &self.database,
                "INSERT INTO plektaro_schedules (owner, name, cron, next, by_handle)
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT (owner, name, cron) DO NOTHING",
                &repo.owner,
                &repo.name,
                cron,
                next,
                pusher.flatten()
            )?;
        }
        if let Some(pusher) = pusher {
            change!(
                &self.database,
                "UPDATE plektaro_schedules SET by_handle = $3 WHERE owner = $1 AND name = $2",
                &repo.owner,
                &repo.name,
                pusher
            )?;
        }
        Ok(())
    }

    /// Starts the jobs whose time has come, on the default branch as it stands.
    pub(super) async fn start_due(&self) -> Result<(), AppError> {
        self.start_due_at(now()).await
    }

    pub(super) async fn start_due_at(&self, at: i64) -> Result<(), AppError> {
        let due: Vec<Due> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT owner, name, cron, next, by_handle FROM plektaro_schedules WHERE next <= $1 ORDER BY next LIMIT 100",
            )
            .bind(at).fetch_all(pool).await.map_err(failed)?
        });
        for mut due in due {
            let repo = Repo::new(&due.owner, &due.name)?;
            // Another server on the same database may have it.
            if self.git.repositories.find(&repo).is_err() {
                continue;
            }
            due.next = next(&due.cron, at).unwrap_or(i64::MAX);
            let started = async {
                let (reference, commit) = self.at(&repo, None).await?;
                let what = Started::Schedule(due.cron.clone());
                self.start_for(&repo, &reference, &commit, due.by_handle.as_deref(), &what, Some(&due)).await
            };
            match started.await {
                Ok(Some(_)) => continue,
                // Another instance was first, or the default branch no longer says so.
                Ok(None) => self.plan_as_it_stands(&repo, None).await?,
                Err(error) => eprintln!("plektaro: the schedule {:?} of {}/{}: {error}", due.cron, due.owner, due.name),
            }
            // What could not start does not try again before its next time.
            change!(
                &self.database,
                "UPDATE plektaro_schedules SET next = $5 WHERE owner = $1 AND name = $2 AND cron = $3 AND next = $4",
                &due.owner,
                &due.name,
                &due.cron,
                due.at,
                due.next
            )?;
        }
        Ok(())
    }
}
