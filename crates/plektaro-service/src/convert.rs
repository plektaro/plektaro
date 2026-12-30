// SPDX-License-Identifier: AGPL-3.0-or-later
//! Converting a SHA-1 repository that is on the server to SHA-256, which a work with rules needs: its commits get new
//! ids, and what the database says about them – pull requests, reviews, runs, releases – follows them.

use std::{collections::HashMap, path::PathBuf};

use plektaro_core::Repo;

use crate::{
    AccountError, AppError, Git,
    database::{Database, with_pool},
    former::{insert_former_ids, submodules_now},
};

/// Where the database names a commit of a repository.
const COMMITS: [(&str, &str); 7] = [
    ("plektaro_pulls", "head_commit"),
    ("plektaro_pulls", "merge_commit"),
    ("plektaro_pull_reviews", "commit_id"),
    ("plektaro_pull_comments", "commit_id"),
    ("plektaro_runs", "commit_id"),
    ("plektaro_runs", "before"),
    ("plektaro_releases", "commit_id"),
];

/// What a conversion did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversion {
    /// Commits and annotated tags with a new id.
    pub renamed: usize,
    /// Where the repository stays as it was.
    pub old: PathBuf,
    /// What could not be converted, a line for each.
    pub left_out: Vec<String>,
}

/// Converts `repo`, while no server uses its folder ([`crate::alone`]). One that has a work is refused unless its log
/// may stay behind (`leave_log`): the records in it name commits by their old ids, and are signed. Stopped half-way, it
/// goes on when it is called again.
pub async fn convert(git: &Git, database: &Database, repo: &Repo, leave_log: bool) -> Result<Conversion, AppError> {
    let (owner, name) = (&repo.owner, &repo.name);
    let there: i64 = with_pool!(database, pool => {
        sqlx::query_scalar("SELECT COUNT(*) FROM plektaro_repos WHERE owner = $1 AND name = $2")
            .bind(owner).bind(name).fetch_one(pool).await.map_err(AccountError::from)?
    });
    if there == 0 {
        return Err(plektaro_git::GitError::NotFound(owner.clone(), name.clone()).into());
    }
    if !leave_log && git.repositories.has_log(repo).await? {
        return Err(AppError::Work(format!(
            "{owner}/{name} has a work: its signed records name the commits by their old ids, and say nothing about new \
             ones. With --leave-log it is converted without them, and you found the work anew"
        )));
    }

    let mut known: Vec<String> = Vec::new();
    for (table, column) in COMMITS {
        known.extend(named(database, repo, table, column).await?);
    }
    let submodules = submodules_now(database, owner).await?;
    let converted = git.repositories.convert_here(repo, known, submodules).await?;

    let ids: HashMap<&str, &str> = converted.ids.iter().map(|(old, new)| (old.as_str(), new.as_str())).collect();
    let mut changes = Vec::new();
    for (table, column) in COMMITS {
        for old in named(database, repo, table, column).await? {
            if let Some(new) = ids.get(old.as_str()) {
                changes.push((table, column, (*new).to_owned(), old));
            }
        }
    }
    with_pool!(database, pool => {
        let mut tx = pool.begin().await.map_err(AccountError::from)?;
        for (table, column, new, old) in &changes {
            let sql = format!("UPDATE {table} SET {column} = $1 WHERE owner = $2 AND name = $3 AND {column} = $4");
            // Of the names above only.
            sqlx::query(sqlx::AssertSqlSafe(sql)).bind(new).bind(owner).bind(name).bind(old)
                .execute(&mut *tx).await.map_err(AccountError::from)?;
        }
        insert_former_ids!(&mut *tx, repo, ids).map_err(AccountError::from)?;
        tx.commit().await.map_err(AccountError::from)?;
    });
    git.repositories.convert_done(repo)?;

    let mut left_out: Vec<String> = converted
        .old_tags
        .iter()
        .map(|commit| format!("the new ids in the tag that the merge {commit} carries: what it names is not there"))
        .collect();
    left_out.extend(converted.submodules.iter().map(|commit| {
        format!("the new id of the submodule's commit {commit}: no repository here was converted with it")
    }));
    Ok(Conversion { renamed: converted.ids.len(), old: git.repositories.as_it_was(repo), left_out })
}

/// The commits that a column of the database names.
async fn named(database: &Database, repo: &Repo, table: &str, column: &str) -> Result<Vec<String>, AppError> {
    let sql = format!("SELECT DISTINCT {column} FROM {table} WHERE owner = $1 AND name = $2 AND {column} IS NOT NULL");
    Ok(with_pool!(database, pool => {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(&repo.owner).bind(&repo.name)
            .fetch_all(pool).await.map_err(AccountError::from)?
    }))
}
