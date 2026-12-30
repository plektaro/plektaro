// SPDX-License-Identifier: AGPL-3.0-or-later
//! Git LFS on a server: the objects in its store of large files ([`Blobs`]), and in its database which repository
//! holds which – so that an object is fetched only from a repository it was pushed to, while its content is kept once.

use futures_util::Stream;
use plektaro_core::Repo;

use crate::{
    blobs::{BlobError, Blobs},
    database::{Database, with_pool},
};

/// Why an object of Git LFS could not be kept or found.
#[derive(Debug, thiserror::Error)]
pub enum LfsError {
    #[error(transparent)]
    Blob(#[from] BlobError),
    #[error("the objects of Git LFS: {0}")]
    Database(#[from] sqlx::Error),
}

/// Git LFS of a server, cheap to clone.
#[derive(Debug, Clone)]
pub struct Lfs {
    blobs: Blobs,
    database: Database,
}

impl Lfs {
    /// Objects in `blobs`, which repository holds which in `database`.
    pub fn new(blobs: Blobs, database: Database) -> Self {
        Lfs { blobs, database }
    }

    /// The store of large files.
    pub fn blobs(&self) -> &Blobs {
        &self.blobs
    }

    /// The size of the object, if `repo` holds it.
    pub async fn size(&self, repo: &Repo, oid: &str) -> Result<Option<u64>, LfsError> {
        let size: Option<i64> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT size FROM plektaro_lfs_objects WHERE owner = $1 AND name = $2 AND oid = $3")
                .bind(&repo.owner).bind(&repo.name).bind(oid).fetch_optional(pool).await?
        });
        Ok(size.map(|size| size as u64))
    }

    /// Keeps an object pushed to `repo`: checked as it is written ([`Blobs::put_verified`]), then recorded as one of
    /// the repository's.
    pub async fn put<S, E>(&self, repo: &Repo, oid: &str, size: u64, body: S) -> Result<(), LfsError>
    where
        S: Stream<Item = Result<bytes::Bytes, E>> + Send + Unpin + 'static,
        E: std::fmt::Display,
    {
        self.blobs.put_verified(oid, size, body).await?;
        self.record(repo, oid, size).await
    }

    /// Records an object sent to the store directly (with [`Blobs::upload_url`]) as one of `repo`'s – if the store has
    /// it, as large as announced. The store took only what hashes to `oid`. Not one another repository has: its hash is no
    /// proof of having it, so it must be sent through the server.
    pub async fn verify(&self, repo: &Repo, oid: &str, size: u64) -> Result<(), LfsError> {
        if self.size(repo, oid).await?.is_none() {
            let others: i64 = with_pool!(&self.database, pool => {
                sqlx::query_scalar("SELECT COUNT(*) FROM plektaro_lfs_objects WHERE oid = $1")
                    .bind(oid).fetch_one(pool).await?
            });
            if others > 0 {
                return Err(BlobError::Mismatch("another repository has it; push it once more".into()).into());
            }
        }
        match self.blobs.size(oid).await? {
            Some(kept) if kept == size => self.record(repo, oid, size).await,
            Some(kept) => Err(BlobError::Mismatch(format!("{kept} bytes, not the {size} announced")).into()),
            None => Err(BlobError::NotFound.into()),
        }
    }

    async fn record(&self, repo: &Repo, oid: &str, size: u64) -> Result<(), LfsError> {
        let created = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        with_pool!(&self.database, pool => {
            sqlx::query(
                "INSERT INTO plektaro_lfs_objects (owner, name, oid, size, created) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (owner, name, oid) DO NOTHING",
            )
            .bind(&repo.owner).bind(&repo.name).bind(oid).bind(size as i64).bind(created as i64)
            .execute(pool).await?;
        });
        Ok(())
    }
}
