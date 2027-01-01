// SPDX-License-Identifier: AGPL-3.0-or-later
//! What commits were called before: a repository converted to SHA-256 has new ids for all of them, and
//! texts, other programs and people still know the old ones.

use std::collections::HashMap;

use plektaro_core::Repo;
use plektaro_git::convert;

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

    /// What the objects are called now whose former ids begin with `short`, hexadecimal digits: two at most, as more than
    /// one is none.
    pub async fn now_called(&self, repo: &Repo, short: &str) -> Result<Vec<String>, AppError> {
        // All that begin with it, and nothing else, come before it with the letter after `f`.
        let end = format!("{short}g");
        Ok(with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "SELECT id FROM plektaro_former_ids
                 WHERE owner = $1 AND name = $2 AND former >= $3 AND former < $4 LIMIT 2",
            )
            .bind(&repo.owner).bind(&repo.name).bind(short).bind(&end).fetch_all(pool).await.map_err(ReleaseError::from)?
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

/// Writes the former ids of the commits of a repository, many at once: others wait to write as long as this takes.
macro_rules! insert_former_ids {
    ($tx:expr, $repo:expr, $ids:expr) => {
        async {
            for some in $ids.iter().collect::<Vec<_>>().chunks(500) {
                let rows: Vec<_> =
                    (0..some.len()).map(|n| format!("($1, $2, ${}, ${})", 2 * n + 3, 2 * n + 4)).collect();
                let sql = format!(
                    "INSERT INTO plektaro_former_ids (owner, name, former, id) VALUES {} ON CONFLICT DO NOTHING",
                    rows.join(", ")
                );
                // Made of numbers only.
                let mut insert = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(&$repo.owner).bind(&$repo.name);
                for (former, id) in some {
                    insert = insert.bind(&**former).bind(&**id);
                }
                insert.execute($tx).await?;
            }
            Ok::<_, sqlx::Error>(())
        }
        .await
    };
}
pub(crate) use insert_former_ids;

/// What the commits of submodules are called now, for a repository of `owner`: those of repositories converted before.
pub(crate) async fn submodules_now(database: &Database, owner: &str) -> Result<HashMap<[u8; 20], [u8; 32]>, AppError> {
    let known: Vec<(String, String, String)> = with_pool!(database, pool => {
        sqlx::query_as("SELECT owner, former, id FROM plektaro_former_ids").fetch_all(pool).await
            .map_err(ReleaseError::from)?
    });
    Ok(new_names(owner, &known))
}

/// What commits converted before are called now. The same one can have two names, if it was converted twice, with and
/// without its own submodules: then what `owner` has counts, and if that does not tell either, none.
fn new_names(owner: &str, known: &[(String, String, String)]) -> HashMap<[u8; 20], [u8; 32]> {
    let of = |own: bool| {
        let mut names: HashMap<[u8; 20], Option<[u8; 32]>> = HashMap::new();
        for (_, old, new) in known.iter().filter(|(of, ..)| !own || of == owner) {
            let (Some(old), Some(new)) = (convert::id(old.as_bytes()), convert::id(new.as_bytes())) else { continue };
            names.entry(old).and_modify(|name| *name = name.filter(|had| *had == new)).or_insert(Some(new));
        }
        names
    };
    let mut names = of(false);
    names.extend(of(true));
    names.into_iter().filter_map(|(old, new)| Some((old, new?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_with_two_new_names_is_the_owners_or_none() {
        let known = |owner: &str, old: u8, new: u8| {
            let hex = |byte: u8, count: usize| format!("{byte:02x}").repeat(count);
            (owner.to_owned(), hex(old, 20), hex(new, 32))
        };
        let known = [known("ada", 1, 1), known("lin", 1, 2), known("lin", 2, 3), known("sam", 2, 3)];
        assert_eq!(new_names("ada", &known), HashMap::from([([1; 20], [1; 32]), ([2; 20], [3; 32])]));
        assert_eq!(new_names("kim", &known), HashMap::from([([2; 20], [3; 32])]));
    }
}
