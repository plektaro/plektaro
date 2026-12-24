// SPDX-License-Identifier: AGPL-3.0-or-later
//! A server's database: SQLite in its folder (`.plektaro/plektaro.sqlite`) – one program on one machine, nothing to set
//! up –, or PostgreSQL for servers in production. The same SQL serves both (sqlx binds `$1`, `$2`, … in either);
//! the tables differ only where the two must (`migrations/sqlite`, `migrations/postgres`).

use std::{
    path::{Path, PathBuf},
    str::FromStr,
};

use kernoid_platform::jobs::kernoid_db;
use sqlx::{
    PgPool, SqlitePool,
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteJournalMode},
};

static SQLITE: Migrator = sqlx::migrate!("./migrations/sqlite");
static POSTGRES: Migrator = sqlx::migrate!("./migrations/postgres");

/// Why the database could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    #[error("the database: {0}")]
    Open(#[from] sqlx::Error),
    #[error("the database's tables: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("the database: {0}")]
    Other(String),
}

/// A server's database, cheap to clone.
#[derive(Debug, Clone)]
pub enum Database {
    /// In the server's folder.
    Sqlite(SqlitePool),
    /// A PostgreSQL server.
    Postgres(PgPool),
}

/// The file of the SQLite database of a server with the folder `data`.
pub fn database_file(data: &Path) -> PathBuf {
    data.join(".plektaro").join("plektaro.sqlite")
}

/// The file that may name a server's PostgreSQL database – for the programs sshd starts, which get no environment of
/// the server's: `.plektaro/database-url`, readable by its owner only.
pub fn database_url_file(data: &Path) -> PathBuf {
    data.join(".plektaro").join("database-url")
}

/// The database a server with the folder `data` uses: `given` (`--database`, `PLEKTARO_DATABASE_URL`), otherwise what
/// `.plektaro/database-url` names; none for SQLite in the folder.
pub fn database_url(data: &Path, given: Option<String>) -> Result<Option<String>, DatabaseError> {
    if given.is_some() {
        return Ok(given);
    }
    match std::fs::read_to_string(database_url_file(data)) {
        Ok(text) => Ok(Some(text.trim().to_owned()).filter(|url| !url.is_empty())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(DatabaseError::Other(format!("{}: {error}", database_url_file(data).display()))),
    }
}

impl Database {
    /// The database of a server with the folder `data`: PostgreSQL at `url` (`postgres://…`), otherwise SQLite in the
    /// folder, made if it is missing. Brings its tables up to date.
    pub async fn open(data: &Path, url: Option<&str>) -> Result<Self, DatabaseError> {
        if crate::backup::restoring_file(data).exists() {
            return Err(DatabaseError::Other(format!(
                "{} is only half restored – empty it and run `plektaro restore` again",
                data.display()
            )));
        }
        match url {
            Some(url) if url.starts_with("postgres://") || url.starts_with("postgresql://") => {
                let pool = PgPool::connect(url).await?;
                POSTGRES.run(&pool).await?;
                Database::Postgres(pool).with_queue().await
            }
            Some(_) => {
                Err(DatabaseError::Other("only postgres:// URLs – without one, SQLite in the server's folder".into()))
            }
            None => {
                let file = database_file(data);
                if let Some(folder) = file.parent() {
                    std::fs::create_dir_all(folder)
                        .map_err(|e| DatabaseError::Other(format!("{}: {e}", folder.display())))?;
                }
                // Instances of the server on one folder open it one at a time: making the file, switching it to WAL
                // and bringing its tables up to date are not safe at once (SQLite's migrations take no lock).
                let lock = file.with_extension("sqlite.lock");
                let held = tokio::task::spawn_blocking(move || {
                    let held = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock)?;
                    held.lock()?;
                    Ok::<_, std::io::Error>(held)
                })
                .await
                .map_err(|e| DatabaseError::Other(format!("waiting for the database: {e}")))?
                .map_err(|e| DatabaseError::Other(format!("locking the database: {e}")))?;
                let options = SqliteConnectOptions::from_str("sqlite:")?
                    .filename(&file)
                    .create_if_missing(true)
                    .foreign_keys(true)
                    .journal_mode(SqliteJournalMode::Wal);
                let pool = SqlitePool::connect_with(options).await?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
                }
                SQLITE.run(&pool).await?;
                let database = Database::Sqlite(pool).with_queue().await;
                drop(held);
                database
            }
        }
    }
}

impl Database {
    /// The database as kernoid's parts take it.
    pub fn db(&self) -> kernoid_db::Db {
        with_pool!(self, pool => pool.clone().into())
    }

    /// Makes the tables of kernoid's queue, or brings them up to date.
    async fn with_queue(self) -> Result<Self, DatabaseError> {
        let made = kernoid_platform::jobs::migrate(&self.db()).await;
        made.map_err(|e| DatabaseError::Other(format!("the queue's tables: {e}")))?;
        Ok(self)
    }

    /// Whether the database answers – for a server's readiness.
    pub async fn ping(&self) -> Result<(), DatabaseError> {
        with_pool!(self, pool => sqlx::query("SELECT 1").execute(pool).await.map(|_| ()))?;
        Ok(())
    }
}

/// Runs the same code with the pool of either database: `with_pool!(database, pool => body)`.
macro_rules! with_pool {
    ($database:expr, $pool:ident => $body:expr) => {
        match $database {
            $crate::database::Database::Sqlite($pool) => $body,
            $crate::database::Database::Postgres($pool) => $body,
        }
    };
}
pub(crate) use with_pool;

/// The tests against one PostgreSQL database empty its tables, so they take turns.
#[cfg(test)]
pub(crate) static POSTGRES_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
