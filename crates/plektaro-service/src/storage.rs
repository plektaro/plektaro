// SPDX-License-Identifier: AGPL-3.0-or-later
//! How much a server keeps for one owner – a person or an organisation –, and takes in one push. Counted are their
//! repositories as they are on disk, and the files of Git LFS, releases and jobs that the database lists. What is on its
//! way at the same time is not: several pushes at once may go over the limit, each by no more than what was left.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    AppError, GitError,
    database::{Database, with_pool},
};

/// How long the size of an owner's repositories is taken as known, but for a push.
const KNOWN: Duration = Duration::from_secs(60);

/// The limits, in bytes but for the runs; 0 is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageLimits {
    /// Of one push, as it is sent.
    pub push: u64,
    /// Of all that one owner has.
    pub owner: u64,
    /// Of the runs of one owner that are not over.
    pub runs: u64,
    /// Of the logs of one owner's jobs, beside all else they have.
    pub logs: u64,
}

fn file(data: &Path) -> PathBuf {
    data.join(".plektaro").join("limits.json")
}

impl StorageLimits {
    /// Tells the programs sshd starts, which get none of the server's options.
    pub fn tell(&self, data: &Path) -> io::Result<()> {
        let file = file(data);
        // Whole or not at all: another program may be reading it.
        let partial = file.with_extension(format!("json.{}", std::process::id()));
        std::fs::write(&partial, serde_json::to_vec(self).map_err(io::Error::other)?)?;
        std::fs::rename(&partial, &file)
    }

    /// What the server with the folder `data` told last; none if it told nothing.
    pub fn told(data: &Path) -> io::Result<Self> {
        match std::fs::read(file(data)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }
}

/// The sizes of owners' repositories, and when they were looked at.
type Sizes = Arc<Mutex<HashMap<String, (Instant, u64)>>>;

/// What the owners of a server have, cheap to clone.
#[derive(Debug, Clone)]
pub struct Storage {
    limits: StorageLimits,
    data: PathBuf,
    database: Database,
    sizes: Sizes,
}

impl Storage {
    /// Of the server with the folder `data`.
    pub fn new(limits: StorageLimits, data: &Path, database: Database) -> Self {
        Storage { limits, data: data.to_owned(), database, sizes: Sizes::default() }
    }

    /// What `owner` has, in bytes.
    async fn used(&self, owner: &str, fresh: bool) -> Result<u64, AppError> {
        let known = self.sizes.lock().expect("no panic while held").get(owner).copied();
        let repositories = match known {
            Some((at, size)) if !fresh && at.elapsed() < KNOWN => size,
            _ => {
                let folder = self.data.join(owner);
                let size = crate::blocking(move || Ok(size_of(&folder).map_err(GitError::from)?)).await?;
                self.sizes.lock().expect("no panic while held").insert(owner.to_owned(), (Instant::now(), size));
                size
            }
        };
        // PostgreSQL's sum of bigint is a numeric.
        let files: i64 = with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "SELECT CAST(
                     (SELECT COALESCE(SUM(size), 0) FROM plektaro_lfs_objects WHERE owner = $1)
                   + (SELECT COALESCE(SUM(f.size), 0) FROM plektaro_release_files f
                      JOIN plektaro_releases r ON r.id = f.release_id WHERE r.owner = $1)
                   + (SELECT COALESCE(SUM(f.size), 0) FROM plektaro_results f
                      JOIN plektaro_jobs j ON j.id = f.job WHERE j.owner = $1 AND NOT f.removed)
                 AS BIGINT)",
            )
            .bind(owner).fetch_one(pool).await.map_err(|error| AppError::Account(error.into()))?
        });
        Ok(repositories.saturating_add(files.max(0) as u64))
    }

    /// How many bytes `owner` may still have; none: any number.
    pub async fn room(&self, owner: &str) -> Result<Option<u64>, AppError> {
        self.left(owner, false).await
    }

    async fn left(&self, owner: &str, fresh: bool) -> Result<Option<u64>, AppError> {
        // A name that is none has nothing, and is no folder to look into.
        if self.limits.owner == 0 || plektaro_core::name(owner).is_err() {
            return Ok(None);
        }
        Ok(Some(self.limits.owner.saturating_sub(self.used(owner, fresh).await?)))
    }

    /// Refuses `size` more bytes if they are more than `owner` may have.
    pub async fn check(&self, owner: &str, size: u64) -> Result<(), AppError> {
        match self.room(owner).await? {
            Some(room) if room < size.max(1) => Err(self.full(owner)),
            _ => Ok(()),
        }
    }

    /// How large the next push to a repository of `owner` may be; none: as large as it is. Refused if nothing is left.
    pub async fn push(&self, owner: &str) -> Result<Option<u64>, AppError> {
        match (self.left(owner, true).await?, self.limits.push) {
            (Some(0), _) => Err(self.full(owner)),
            (Some(room), 0) => Ok(Some(room)),
            (Some(room), most) => Ok(Some(room.min(most))),
            (None, 0) => Ok(None),
            (None, most) => Ok(Some(most)),
        }
    }

    fn full(&self, owner: &str) -> AppError {
        AppError::Full(owner.to_owned(), self.limits.owner >> 20)
    }
}

/// The bytes of the files in a folder and those below; what goes away meanwhile is left out.
fn size_of(folder: &Path) -> io::Result<u64> {
    let gone = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
    let mut size = 0;
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if gone(&error) => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            // Not what a link names: `metadata` of an entry follows none.
            match entry.and_then(|entry| Ok((entry.path(), entry.metadata()?))) {
                Ok((path, about)) if about.is_dir() => folders.push(path),
                Ok((_, about)) => size += about.len(),
                Err(error) if gone(&error) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(size)
}
