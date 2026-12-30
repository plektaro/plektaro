// SPDX-License-Identifier: AGPL-3.0-or-later
//! What commits were called before: a repository converted to SHA-256 on its import has new ids for all of them, and
//! texts, other programs and people still know the old ones.

use plektaro_core::Repo;

use crate::{
    AppError, ReleaseError,
    database::{Database, with_pool},
};

/// The former ids of commits and annotated tags, cheap to clone.
#[derive(Debug, Clone)]
pub struct FormerIds {
    database: Database,
}

impl FormerIds {
    /// Those in `database`.
    pub fn new(database: Database) -> Self {
        FormerIds { database }
    }

    /// What the object once called `former` is called now.
    pub async fn now(&self, repo: &Repo, former: &str) -> Result<Option<String>, AppError> {
        Ok(with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT id FROM plektaro_former_ids WHERE owner = $1 AND name = $2 AND former = $3")
                .bind(&repo.owner).bind(&repo.name).bind(former).fetch_optional(pool).await.map_err(ReleaseError::from)?
        }))
    }

    /// What the object `id` was called.
    pub async fn before(&self, repo: &Repo, id: &str) -> Result<Option<String>, AppError> {
        Ok(with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT former FROM plektaro_former_ids WHERE owner = $1 AND name = $2 AND id = $3")
                .bind(&repo.owner).bind(&repo.name).bind(id).fetch_optional(pool).await.map_err(ReleaseError::from)?
        }))
    }

    /// Those of a repository, the former id and the one of now, in the order of the former: at most `limit` after `after`.
    pub async fn page(&self, repo: &Repo, after: &str, limit: i64) -> Result<Vec<(String, String)>, AppError> {
        Ok(with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT former, id FROM plektaro_former_ids WHERE owner = $1 AND name = $2 AND former > $3
                 ORDER BY former LIMIT $4",
            )
            .bind(&repo.owner).bind(&repo.name).bind(after).bind(limit).fetch_all(pool).await.map_err(ReleaseError::from)?
        }))
    }
}
