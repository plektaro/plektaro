// SPDX-License-Identifier: AGPL-3.0-or-later
//! Backup and restore of a server that keeps everything in its folder: `plektaro backup` while it runs, `plektaro
//! restore` into an empty folder. A backup is a folder of its own:
//!
//! - `backup.json` – what is in it, with the SHA-256 of every file; written last;
//! - `plektaro.sqlite` – the database at one moment;
//! - `server.key`, `secrets.key` – **so whoever has a backup can sign as the server and read the secrets of its
//!   environments**;
//! - `repositories/<owner>/<name>.bundle` – each repository, as a Git bundle;
//! - `objects/<ab>/<sha256>` – the large files (Git LFS, and the files of releases), unless they are in S3.
//!
//! The database comes first and says what else belongs to the backup. A repository made after that moment is left out:
//! restored without its row in the database, it would be taken for an old one and become public
//! ([`crate::Accounts::adopt`]). What a repository or the store got since is only more than the database knows of.
//!
//! OPEN: PostgreSQL, objects in S3, backups that share what did not change.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use plektaro_core::Repo;
use plektaro_git::{GitError, Repositories, backup::Bundled};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

use crate::{
    backup_watch::{Step, note},
    database_file, server_key_file, valid_oid,
};

const MANIFEST: &str = "backup.json";
const DATABASE: &str = "plektaro.sqlite";
/// The keys in a server's `.plektaro`.
const KEYS: [&str; 2] = ["server.key", "secrets.key"];
/// The version of the format this program writes and reads.
const FORMAT: u32 = 1;

/// Why there is no backup, or why it was not restored.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("{0}")]
    Refused(String),
    #[error("{0}: {1}")]
    File(PathBuf, std::io::Error),
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
    #[error("{0}: {1}")]
    Repository(String, GitError),
    #[error(transparent)]
    Git(#[from] GitError),
}

/// A file as the manifest knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Sum {
    size: u64,
    sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedRepo {
    owner: String,
    name: String,
    format: String,
    head: String,
    refs: usize,
    /// None for a repository without references.
    bundle: Option<Sum>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    format: u32,
    /// The version of plektaro that made it.
    plektaro: String,
    made: jiff::Timestamp,
    database: Sum,
    keys: BTreeMap<String, Sum>,
    repositories: Vec<SavedRepo>,
    /// Whether the large files are in it; otherwise they are in S3.
    objects: bool,
}

/// What was backed up or restored.
#[derive(Debug)]
pub struct Backup {
    /// The backup's folder.
    pub folder: PathBuf,
    pub made: jiff::Timestamp,
    pub repositories: usize,
    /// How many large files; none if they are in S3.
    pub objects: Option<usize>,
    /// Repositories on disk that the database did not know, `<owner>/<name>`.
    pub left_out: Vec<String>,
}

fn at(path: &Path) -> impl FnOnce(std::io::Error) -> BackupError {
    let path = path.to_owned();
    move |error| BackupError::File(path, error)
}

fn refused<T>(why: impl Into<String>) -> Result<T, BackupError> {
    Err(BackupError::Refused(why.into()))
}

/// Reads to the end, handing on what comes: its size and SHA-256.
fn read_through(from: &Path, mut to: impl FnMut(&[u8]) -> Result<(), BackupError>) -> Result<Sum, BackupError> {
    let mut file = File::open(from).map_err(at(from))?;
    let (mut hash, mut size, mut buffer) = (Sha256::new(), 0, vec![0; 1 << 20]);
    loop {
        let read = file.read(&mut buffer).map_err(at(from))?;
        if read == 0 {
            let sha256 = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
            return Ok(Sum { size, sha256 });
        }
        hash.update(&buffer[..read]);
        size += read as u64;
        to(&buffer[..read])?;
    }
}

fn sum(file: &Path) -> Result<Sum, BackupError> {
    read_through(file, |_| Ok(()))
}

/// A new file only its owner reads.
fn create(file: &Path) -> Result<File, BackupError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(file).map_err(at(file))
}

/// Copies a file to one that does not exist, onto the disk.
fn copy(from: &Path, to: &Path) -> Result<Sum, BackupError> {
    make(to.parent().expect("a folder"))?;
    let mut target = create(to)?;
    let sum = read_through(from, |part| target.write_all(part).map_err(at(to)))?;
    target.sync_all().map_err(at(to))?;
    Ok(sum)
}

fn make(folder: &Path) -> Result<(), BackupError> {
    std::fs::create_dir_all(folder).map_err(at(folder))
}

/// Makes a folder that does not exist, for its owner only.
fn make_private(folder: &Path) -> Result<(), BackupError> {
    std::fs::create_dir(folder).map_err(at(folder))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).map_err(at(folder))?;
    }
    Ok(())
}

fn sync(path: &Path) -> Result<(), BackupError> {
    File::open(path).and_then(|file| file.sync_all()).map_err(at(path))
}

/// The database as it is – opened without bringing its tables up to date, which is the server's to do.
async fn open(file: &Path) -> Result<SqlitePool, BackupError> {
    Ok(SqlitePool::connect_with(SqliteConnectOptions::new().filename(file).create_if_missing(false)).await?)
}

async fn known_repos(database: &SqlitePool) -> Result<BTreeSet<(String, String)>, BackupError> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT owner, name FROM plektaro_repos").fetch_all(database).await?;
    Ok(rows.into_iter().collect())
}

/// Every large file the database knows: its SHA-256, and each place where a server keeps it in its folder
/// ([`crate::Blobs`]) – one for Git LFS, one for each release that has it.
async fn known_objects(database: &SqlitePool) -> Result<BTreeMap<String, BTreeSet<PathBuf>>, BackupError> {
    let mut rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT DISTINCT oid, NULL FROM plektaro_lfs_objects").fetch_all(database).await?;
    // A backup of an older version has no releases.
    let has: Option<(i64,)> =
        sqlx::query_as("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'plektaro_release_files'")
            .fetch_optional(database)
            .await?;
    if has.is_some() {
        let files = "SELECT DISTINCT sha256, release_id FROM plektaro_release_files";
        rows.extend(sqlx::query_as::<_, (String, Option<String>)>(files).fetch_all(database).await?);
    }
    let mut found: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    for (oid, release) in rows {
        // Paths are made of them.
        if !valid_oid(&oid) || release.as_ref().is_some_and(|id| uuid::Uuid::parse_str(id).is_err()) {
            return refused(format!("the database names a large file {oid:?} of {release:?}"));
        }
        let store = release.map_or_else(|| "lfs".into(), |id| format!("releases/{id}"));
        let place = Path::new(".plektaro/blobs").join(store).join("sha256").join(&oid[..2]).join(&oid);
        found.entry(oid).or_default().insert(place);
    }
    Ok(found)
}

fn saved_object(backup: &Path, oid: &str) -> PathBuf {
    backup.join("objects").join(&oid[..2]).join(oid)
}

/// Copies a large file, which must be what its name says.
fn copy_object(from: &Path, to: &Path, oid: &str) -> Result<(), BackupError> {
    match copy(from, to)?.sha256 == oid {
        true => Ok(()),
        false => refused(format!("{} is damaged: its content is not what its name says", from.display())),
    }
}

/// The file whose presence says that a folder is only half restored.
pub(crate) fn restoring_file(data: &Path) -> PathBuf {
    data.join(".plektaro").join("restoring")
}

/// Backs up the server with the folder `data` into a new folder in `to`, `plektaro-<time>`. The server may run
/// meanwhile. `database` and `blobs` are what the server is given: a PostgreSQL database is refused, large files in S3
/// stay there. With `keep`, only that many of the newest backups in `to` are left afterwards.
pub async fn backup(
    data: &Path,
    to: &Path,
    database: Option<&str>,
    blobs: Option<&str>,
    keep: Option<usize>,
) -> Result<Backup, BackupError> {
    if database.is_some() {
        return refused("only servers with SQLite in their folder are backed up – with PostgreSQL this is OPEN");
    }
    if !database_file(data).is_file() {
        return refused(format!("{} is no server's folder: it has no database", data.display()));
    }
    if restoring_file(data).exists() {
        return refused(format!("{} is only half restored", data.display()));
    }
    make(to)?;
    let data = data.canonicalize().map_err(at(data))?;
    let to = to.canonicalize().map_err(at(to))?;
    if to.starts_with(&data) {
        return refused("a backup inside the server's folder is lost with it");
    }
    // One at a time: then what an earlier one left unfinished is nobody's.
    let lock = to.join(".plektaro-backup.lock");
    let held = OpenOptions::new().create(true).truncate(false).write(true).open(&lock).map_err(at(&lock))?;
    if held.try_lock().is_err() {
        return refused(format!("another backup into {} is running", to.display()));
    }
    for (_, unfinished) in backups(&to, ".partial")? {
        std::fs::remove_dir_all(&unfinished).map_err(at(&unfinished))?;
    }

    let made = jiff::Timestamp::now();
    let name = format!("plektaro-{}", made.strftime("%Y%m%dT%H%M%SZ"));
    let (folder, partial) = (to.join(&name), to.join(format!("{name}.partial")));
    if folder.exists() {
        return refused(format!("{} exists", folder.display()));
    }
    make_private(&partial)?;
    let written = write(&data, &partial, blobs.is_none(), made).await;
    let (repositories, objects, left_out) = match written {
        Ok(written) => written,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(error);
        }
    };
    std::fs::rename(&partial, &folder).map_err(at(&folder))?;
    #[cfg(unix)]
    sync(&to)?;
    note(&data, Step::Made, made)?;
    if let Some(keep) = keep {
        let mut there = backups(&to, "")?;
        there.retain(|_, folder| folder.join(MANIFEST).is_file());
        let old = there.len().saturating_sub(keep.max(1));
        for (_, folder) in there.into_iter().take(old) {
            std::fs::remove_dir_all(&folder).map_err(at(&folder))?;
        }
    }
    Ok(Backup { folder, made, repositories, objects, left_out })
}

/// The folders in `to` named as backups are, `plektaro-<time><suffix>`, the oldest first.
fn backups(to: &Path, suffix: &str) -> Result<BTreeMap<String, PathBuf>, BackupError> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(to).map_err(at(to))? {
        let entry = entry.map_err(at(to))?;
        let name = entry.file_name();
        let Some(time) = name.to_str().and_then(|n| n.strip_prefix("plektaro-")?.strip_suffix(suffix)) else {
            continue;
        };
        let is_time = time.len() == 16
            && time.bytes().enumerate().all(|(i, b)| match i {
                8 => b == b'T',
                15 => b == b'Z',
                _ => b.is_ascii_digit(),
            });
        if is_time && entry.file_type().map_err(at(&entry.path()))?.is_dir() {
            found.insert(time.to_owned(), entry.path());
        }
    }
    Ok(found)
}

async fn write(
    data: &Path,
    folder: &Path,
    with_objects: bool,
    made: jiff::Timestamp,
) -> Result<(usize, Option<usize>, Vec<String>), BackupError> {
    // The database first, at one moment: it says what belongs to the backup.
    let copied = folder.join(DATABASE);
    let live = open(&database_file(data)).await?;
    let target = copied.to_str().ok_or_else(|| BackupError::Refused("the backup's path is not UTF-8".into()))?;
    sqlx::query("VACUUM INTO $1").bind(target).execute(&live).await?;
    live.close().await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&copied, std::fs::Permissions::from_mode(0o600)).map_err(at(&copied))?;
    }
    let database = open(&copied).await?;
    let mut repos = known_repos(&database).await?;
    let oids = known_objects(&database).await?;
    let (accounts,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM plektaro_accounts").fetch_one(&database).await?;
    database.close().await;
    sync(&copied)?;

    let mut keys = BTreeMap::new();
    for key in KEYS {
        let file = data.join(".plektaro").join(key);
        if file.exists() {
            keys.insert(key.to_owned(), copy(&file, &folder.join(key))?);
        }
    }

    let git = Repositories::open(data)?;
    let mut left_out = Vec::new();
    for repo in git.list().map_err(at(data))? {
        let known = (repo.owner, repo.name);
        // An open server hides nothing, and learns of its repositories only when it starts.
        if accounts == 0 {
            repos.insert(known);
        } else if !repos.contains(&known) {
            left_out.push(format!("{}/{}", known.0, known.1));
        }
    }
    let mut repositories = Vec::new();
    for (owner, name) in repos {
        let of = |error| BackupError::Repository(format!("{owner}/{name}"), error);
        let repo =
            Repo::new(&owner, &name).map_err(|_| BackupError::Refused(format!("a repository {owner}/{name}")))?;
        let file = folder.join("repositories").join(&owner).join(format!("{name}.bundle"));
        make(file.parent().expect("a folder"))?;
        let what = git.bundle(&repo, &file).map_err(of)?;
        let bundle = match what.refs {
            0 => None,
            _ => {
                sync(&file)?;
                Some(sum(&file)?)
            }
        };
        repositories.push(SavedRepo { owner, name, format: what.format, head: what.head, refs: what.refs, bundle });
    }

    if with_objects {
        for (oid, places) in &oids {
            // Every place has it, or the server lost something, which its operator should know.
            if !places.iter().all(|place| data.join(place).is_file()) {
                return refused(format!(
                    "the large file {oid} is not in the server's folder – if it keeps them in S3, name it as for serve \
                     (--blobs or PLEKTARO_BLOBS); if its release was deleted just now, start the backup again"
                ));
            }
            let from = data.join(places.first().expect("a place"));
            copy_object(&from, &saved_object(folder, oid), oid)?;
        }
    }

    let count = repositories.len();
    let manifest = Manifest {
        format: FORMAT,
        plektaro: env!("CARGO_PKG_VERSION").into(),
        made,
        database: sum(&copied)?,
        keys,
        repositories,
        objects: with_objects,
    };
    let file = folder.join(MANIFEST);
    let text = serde_json::to_string_pretty(&manifest).expect("a manifest is JSON");
    let mut handle = create(&file)?;
    handle.write_all(text.as_bytes()).and_then(|()| handle.sync_all()).map_err(at(&file))?;
    Ok((count, with_objects.then_some(oids.len()), left_out))
}

/// Restores the backup in `from` into the folder `data`, which must be missing or empty; every file is checked. The
/// hooks of the repositories run `program`, as the server's do. If it fails, `data` is empty again.
pub async fn restore(from: &Path, data: &Path, program: &Path) -> Result<Backup, BackupError> {
    let from = from.canonicalize().map_err(at(from))?;
    let file = from.join(MANIFEST);
    let text = match std::fs::read_to_string(&file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return refused(format!("{} is no backup, or not a whole one: it has no {MANIFEST}", from.display()));
        }
        text => text.map_err(at(&file))?,
    };
    let bad = |error: serde_json::Error| BackupError::Refused(format!("{}: {error}", file.display()));
    // The format first: another one may have other members.
    let format = serde_json::from_str::<serde_json::Value>(&text).map_err(bad)?["format"].as_u64();
    if format != Some(FORMAT.into()) {
        return refused(format!("{} has a format this version of plektaro does not read", from.display()));
    }
    let manifest: Manifest = serde_json::from_str(&text).map_err(bad)?;

    make(data)?;
    let data = data.canonicalize().map_err(at(data))?;
    if !contents(&data)?.is_empty() {
        return refused(format!("{} is not empty – nothing is restored over a server", data.display()));
    }
    match read(&from, &manifest, &data, program).await {
        Ok(objects) => Ok(Backup {
            folder: from,
            made: manifest.made,
            repositories: manifest.repositories.len(),
            objects,
            left_out: Vec::new(),
        }),
        Err(error) => {
            // It was empty: what is there now came from here.
            for path in contents(&data)? {
                std::fs::remove_dir_all(&path).map_err(at(&path))?;
            }
            Err(error)
        }
    }
}

/// What is in a folder, without the `lost+found` of a file system of its own.
fn contents(folder: &Path) -> Result<Vec<PathBuf>, BackupError> {
    let entries = std::fs::read_dir(folder).and_then(|entries| entries.collect::<Result<Vec<_>, _>>());
    let entries = entries.map_err(at(folder))?;
    Ok(entries.into_iter().filter(|e| e.file_name() != "lost+found").map(|e| e.path()).collect())
}

/// Copies a file of a backup, which must be the one it was made with.
fn copy_checked(from: &Path, to: &Path, expected: &Sum) -> Result<(), BackupError> {
    match copy(from, to)? == *expected {
        true => Ok(()),
        false => refused(format!("{} is damaged: not the file the backup was made with", from.display())),
    }
}

async fn read(from: &Path, manifest: &Manifest, data: &Path, program: &Path) -> Result<Option<usize>, BackupError> {
    let own = data.join(".plektaro");
    make_private(&own)?;
    // Until it is gone, no command opens the folder as a server's: a repository whose row is not there yet would
    // become a public one.
    let restoring = restoring_file(data);
    create(&restoring)?;

    copy_checked(&from.join(DATABASE), &database_file(data), &manifest.database)?;
    for (key, expected) in &manifest.keys {
        if !KEYS.contains(&key.as_str()) {
            return refused(format!("the backup names a key {key:?}"));
        }
        copy_checked(&from.join(key), &own.join(key), expected)?;
    }
    let database = open(&database_file(data)).await?;
    let (answer,): (String,) = sqlx::query_as("PRAGMA integrity_check").fetch_one(&database).await?;
    if answer != "ok" {
        return refused(format!("the database is damaged: {answer}"));
    }
    let mut missing = known_repos(&database).await?;
    let oids = known_objects(&database).await?;
    database.close().await;

    let mut git = Repositories::open(data)?;
    if server_key_file(data).exists() {
        git = git.with_hook_for_new(program);
    }
    for saved in &manifest.repositories {
        let label = format!("{}/{}", saved.owner, saved.name);
        let repo = Repo::new(&saved.owner, &saved.name)
            .map_err(|_| BackupError::Refused(format!("the backup names a repository {label:?}")))?;
        let bundle = from.join("repositories").join(&saved.owner).join(format!("{}.bundle", saved.name));
        if let Some(expected) = &saved.bundle
            && sum(&bundle)? != *expected
        {
            return refused(format!("{} is damaged: not the file the backup was made with", bundle.display()));
        }
        let what = Bundled { format: saved.format.clone(), head: saved.head.clone(), refs: saved.refs };
        git.unbundle(&repo, &bundle, &what).map_err(|error| BackupError::Repository(label, error))?;
        missing.remove(&(saved.owner.clone(), saved.name.clone()));
    }
    if let Some((owner, name)) = missing.first() {
        return refused(format!("the backup lacks the repository {owner}/{name}"));
    }
    if manifest.objects {
        for (oid, places) in &oids {
            for place in places {
                copy_object(&saved_object(from, oid), &data.join(place), oid)?;
            }
        }
    }
    std::fs::remove_file(&restoring).map_err(at(&restoring))?;
    Ok(manifest.objects.then_some(oids.len()))
}
