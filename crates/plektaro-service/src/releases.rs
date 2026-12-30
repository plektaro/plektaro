// SPDX-License-Identifier: AGPL-3.0-or-later
//! Releases: a tag with notes and files for others to use. A release begins as a draft that only those who may write
//! see; its files are sent one by one, each checked against its SHA-256. Once it is published its files never change:
//! who fetched one has what everyone else gets. Who may do what is the caller's to check.
//!
//! The rows are in the server's database, the bytes in its store of large files, each release's apart, so that they go
//! with it.
//!
//! OPEN: a signature of a release in the work's log.

use bytes::Bytes;
use futures_util::Stream;
use plektaro_core::Repo;
use uuid::Uuid;

use crate::{
    AppError, Git,
    accounts::now,
    blobs::{BlobError, Blobs, ObjectStream},
    database::{Database, with_pool},
    pulls::TEXT_MAX,
};

/// How many releases a list has at most.
pub const RELEASES_PAGE: i64 = 30;

/// How many files a release has at most.
const FILES_MAX: i64 = 1000;

/// Why a release could not be made, changed or found.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    /// There is no release of this tag.
    #[error("no release {0}")]
    NotFound(String),
    /// The release has no such file.
    #[error("no file {0} in this release")]
    NoFile(String),
    /// The repository has no such tag.
    #[error("no tag {0}: push it first")]
    NoTag(String),
    /// There is one of this tag already.
    #[error("there is a release {0} already")]
    Exists(String),
    /// Its files do not change any more.
    #[error("{0} is published: its files do not change any more")]
    Published(String),
    /// What was given is not valid.
    #[error("{0}")]
    Invalid(&'static str),
    /// The store of files.
    #[error("{0}")]
    Blob(#[from] BlobError),
    /// The database.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
}

/// A file of a release.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ReleaseFile {
    /// Its name.
    pub name: String,
    /// The SHA-256 of its bytes, in lower-case hexadecimal.
    pub sha256: String,
    /// Its size in bytes.
    pub size: i64,
}

/// A release of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    id: String,
    /// The tag it is of.
    pub tag: String,
    /// The commit the tag named when it was published; of a draft, when that was made.
    pub commit: String,
    /// The commit the tag names now, if it is still there.
    pub tag_commit: Option<String>,
    /// Its title.
    pub title: String,
    /// What is new, and what to do.
    pub notes: String,
    /// Whether it is not meant for everyone yet.
    pub prerelease: bool,
    /// Who made it, if the server has accounts.
    pub author: Option<String>,
    /// When it was made, in milliseconds since 1970.
    pub created: i64,
    /// When it was published; none while it is a draft.
    pub published: Option<i64>,
    /// Its files, by name.
    pub files: Vec<ReleaseFile>,
}

/// What a new release says.
#[derive(Debug, Clone, Default)]
pub struct NewRelease {
    /// The tag, which the repository must have.
    pub tag: String,
    /// Its title; the tag if empty.
    pub title: String,
    /// Its notes.
    pub notes: String,
    /// Whether it is not meant for everyone yet.
    pub prerelease: bool,
}

/// What to change about a release.
#[derive(Debug, Clone, Default)]
pub struct ReleaseChange {
    /// A new title.
    pub title: Option<String>,
    /// New notes.
    pub notes: Option<String>,
    /// Whether it is not meant for everyone yet.
    pub prerelease: Option<bool>,
    /// Publishes a draft. There is no way back.
    pub publish: bool,
}

fn title(text: &str, tag: &str) -> Result<String, ReleaseError> {
    let text = text.trim();
    match text.chars().count() > 256 || text.chars().any(char::is_control) {
        true => Err(ReleaseError::Invalid("a title is one line of at most 256 characters")),
        false => Ok(if text.is_empty() { tag } else { text }.to_owned()),
    }
}

fn notes(text: &str) -> Result<String, ReleaseError> {
    match text.len() > TEXT_MAX || text.contains('\0') {
        true => Err(ReleaseError::Invalid("notes are at most 64 KiB, without NUL")),
        false => Ok(text.trim_end().to_owned()),
    }
}

/// Whether a file may have this name: one that means the same in an address, a header and every file system.
pub fn is_file_name(name: &str) -> bool {
    (1..=200).contains(&name.len())
        && !name.starts_with(['.', '-'])
        && !name.ends_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+' | b'~'))
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    tag: String,
    commit_id: String,
    title: String,
    notes: String,
    prerelease: bool,
    author: Option<String>,
    created: i64,
    published: Option<i64>,
}

/// The releases of a server, cheap to clone.
#[derive(Debug, Clone)]
pub struct Releases {
    git: Git,
    database: Database,
    blobs: Blobs,
}

impl Releases {
    /// Releases of the repositories in `git`, their files in `blobs` ([`Blobs::open_releases`]).
    pub fn new(git: Git, database: Database, blobs: Blobs) -> Self {
        Releases { git, database, blobs }
    }

    /// The commit a tag names, if the repository has it.
    async fn tagged(&self, repo: &Repo, tag: &str) -> Result<Option<String>, AppError> {
        Ok(self.git.references(repo).await?.tags.into_iter().find(|t| t.name == tag).map(|t| t.commit))
    }

    async fn whole(&self, row: Row, tag_commit: Option<String>) -> Result<Release, ReleaseError> {
        let files = with_pool!(&self.database, pool => {
            sqlx::query_as("SELECT name, sha256, size FROM plektaro_release_files WHERE release_id = $1 ORDER BY name")
                .bind(&row.id).fetch_all(pool).await?
        });
        let Row { id, tag, commit_id, title, notes, prerelease, author, created, published } = row;
        let commit = commit_id;
        Ok(Release { id, tag, commit, tag_commit, title, notes, prerelease, author, created, published, files })
    }

    /// The releases of a repository, newest first, after skipping `skip`, at most [`RELEASES_PAGE`]; with `drafts`
    /// those too.
    pub async fn list(&self, repo: &Repo, drafts: bool, skip: i64) -> Result<Vec<Release>, AppError> {
        let rows: Vec<Row> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT id, tag, commit_id, title, notes, prerelease, author, created, published
                 FROM plektaro_releases WHERE owner = $1 AND name = $2 AND ($3 OR published IS NOT NULL)
                 ORDER BY COALESCE(published, created) DESC, id LIMIT $4 OFFSET $5",
            )
            .bind(&repo.owner).bind(&repo.name).bind(drafts).bind(RELEASES_PAGE).bind(skip.max(0))
            .fetch_all(pool).await.map_err(ReleaseError::from)?
        });
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let tags = self.git.references(repo).await?.tags;
        let mut found = Vec::with_capacity(rows.len());
        for row in rows {
            let tagged = tags.iter().find(|t| t.name == row.tag).map(|t| t.commit.clone());
            found.push(self.whole(row, tagged).await?);
        }
        Ok(found)
    }

    /// The release of a tag; a draft only with `drafts`.
    pub async fn get(&self, repo: &Repo, tag: &str, drafts: bool) -> Result<Release, AppError> {
        let row: Option<Row> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT id, tag, commit_id, title, notes, prerelease, author, created, published
                 FROM plektaro_releases WHERE owner = $1 AND name = $2 AND tag = $3 AND ($4 OR published IS NOT NULL)",
            )
            .bind(&repo.owner).bind(&repo.name).bind(tag).bind(drafts)
            .fetch_optional(pool).await.map_err(ReleaseError::from)?
        });
        let row = row.ok_or_else(|| ReleaseError::NotFound(tag.to_owned()))?;
        let tagged = self.tagged(repo, tag).await?;
        Ok(self.whole(row, tagged).await?)
    }

    /// Makes a draft of a release.
    pub async fn create(&self, repo: &Repo, author: Option<&str>, new: &NewRelease) -> Result<Release, AppError> {
        let tag = &new.tag;
        let (title, notes) = (title(&new.title, tag)?, notes(&new.notes)?);
        let commit = self.tagged(repo, tag).await?.ok_or_else(|| ReleaseError::NoTag(tag.clone()))?;
        let (id, created) = (Uuid::now_v7().to_string(), now());
        let made = async {
            Ok::<_, sqlx::Error>(with_pool!(&self.database, pool => {
                let mut tx = pool.begin().await?;
                // A server that ran open has repositories that are not in the database yet: they are public.
                sqlx::query(
                    "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (owner, name) DO NOTHING",
                )
                .bind(&repo.owner).bind(&repo.name).bind(false).bind(created).execute(&mut *tx).await?;
                let made = sqlx::query(
                    "INSERT INTO plektaro_releases (id, owner, name, tag, commit_id, title, notes, prerelease, author,
                     created) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT (owner, name, tag) DO NOTHING",
                )
                .bind(&id).bind(&repo.owner).bind(&repo.name).bind(tag).bind(&commit).bind(&title).bind(&notes)
                .bind(new.prerelease).bind(author).bind(created).execute(&mut *tx).await?.rows_affected();
                tx.commit().await?;
                made
            }))
        };
        match made.await.map_err(ReleaseError::from)? {
            0 => Err(ReleaseError::Exists(tag.clone()).into()),
            _ => self.get(repo, tag, true).await,
        }
    }

    /// Changes what a release says, or publishes it: the tag must be there then, and the release is of the commit it
    /// names at that moment.
    pub async fn change(&self, repo: &Repo, tag: &str, change: &ReleaseChange) -> Result<Release, AppError> {
        let now_at = self.get(repo, tag, true).await?;
        let title = change.title.as_deref().map(|text| title(text, tag)).transpose()?;
        let notes = change.notes.as_deref().map(notes).transpose()?;
        let publish = change.publish && now_at.published.is_none();
        let commit = match (publish, now_at.tag_commit) {
            (false, _) => None,
            (true, Some(commit)) => Some(commit),
            (true, None) => return Err(ReleaseError::NoTag(tag.to_owned()).into()),
        };
        with_pool!(&self.database, pool => {
            sqlx::query(
                "UPDATE plektaro_releases SET title = COALESCE($2, title), notes = COALESCE($3, notes),
                 prerelease = COALESCE($4, prerelease),
                 commit_id = CASE WHEN published IS NULL THEN COALESCE($5, commit_id) ELSE commit_id END,
                 published = COALESCE(published, $6) WHERE id = $1",
            )
            .bind(&now_at.id).bind(title).bind(notes).bind(change.prerelease).bind(commit)
            .bind(publish.then(now)).execute(pool).await.map_err(ReleaseError::from)?;
        });
        self.get(repo, tag, true).await
    }

    /// Removes a release with its files, one that is published only with `published` – also if it was a draft a moment
    /// ago. The tag stays.
    pub async fn remove(&self, repo: &Repo, tag: &str, published: bool) -> Result<(), AppError> {
        let release = self.get(repo, tag, true).await?;
        // The row first: a release that is listed has its files.
        let removed = with_pool!(&self.database, pool => {
            sqlx::query("DELETE FROM plektaro_releases WHERE id = $1 AND ($2 OR published IS NULL)")
                .bind(&release.id).bind(published).execute(pool).await.map_err(ReleaseError::from)?.rows_affected()
        });
        if removed == 0 {
            return Err(ReleaseError::Published(tag.to_owned()).into());
        }
        self.store(&release)?.clear().await.map_err(ReleaseError::from)?;
        Ok(())
    }

    fn store(&self, release: &Release) -> Result<Blobs, ReleaseError> {
        Ok(self.blobs.part(&release.id)?)
    }

    /// Keeps a file of a draft, in place of one of the same name: nothing is kept that is not `size` bytes with the
    /// SHA-256 `sha256`.
    pub async fn put<S, E>(
        &self,
        repo: &Repo,
        tag: &str,
        name: &str,
        (sha256, size): (&str, u64),
        body: S,
    ) -> Result<ReleaseFile, AppError>
    where
        S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
        E: std::fmt::Display,
    {
        if !is_file_name(name) {
            return Err(ReleaseError::Invalid(
                "a file's name is 1 to 200 letters, digits, '.', '-', '_', '+' or '~', and starts with a letter or digit",
            )
            .into());
        }
        let release = self.get(repo, tag, true).await?;
        let published = || ReleaseError::Published(tag.to_owned());
        if release.published.is_some() {
            return Err(published().into());
        }
        if release.files.len() as i64 >= FILES_MAX && !release.files.iter().any(|f| f.name == name) {
            return Err(ReleaseError::Invalid("a release has at most 1000 files").into());
        }
        // The bytes first: a file that is listed is there. What a lost connection leaves goes with the release.
        let stored = self.store(&release)?.put_verified(sha256, size, body).await;
        // Removed meanwhile, and its files with it: what came after them goes, too.
        if self.cleared_if_gone(&release).await? {
            return Err(ReleaseError::NotFound(tag.to_owned()).into());
        }
        stored.map_err(ReleaseError::from)?;
        let kept = async {
            Ok::<_, sqlx::Error>(with_pool!(&self.database, pool => {
                let mut tx = pool.begin().await?;
                // Holds the release's row: it is not published in between.
                let draft = sqlx::query("UPDATE plektaro_releases SET tag = tag WHERE id = $1 AND published IS NULL")
                    .bind(&release.id).execute(&mut *tx).await?.rows_affected();
                if draft > 0 {
                    sqlx::query(
                        "INSERT INTO plektaro_release_files (release_id, name, sha256, size) VALUES ($1, $2, $3, $4)
                         ON CONFLICT (release_id, name) DO UPDATE SET sha256 = excluded.sha256, size = excluded.size",
                    )
                    .bind(&release.id).bind(name).bind(sha256).bind(size as i64).execute(&mut *tx).await?;
                }
                tx.commit().await?;
                draft
            }))
        };
        if kept.await.map_err(ReleaseError::from)? == 0 {
            return Err(match self.cleared_if_gone(&release).await? {
                true => ReleaseError::NotFound(tag.to_owned()),
                false => published(),
            }
            .into());
        }
        Ok(ReleaseFile { name: name.to_owned(), sha256: sha256.to_owned(), size: size as i64 })
    }

    /// Whether `release` was removed since it was read; then nothing below its id stays.
    async fn cleared_if_gone(&self, release: &Release) -> Result<bool, AppError> {
        let there: i64 = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT COUNT(*) FROM plektaro_releases WHERE id = $1")
                .bind(&release.id).fetch_one(pool).await.map_err(ReleaseError::from)?
        });
        if there == 0 {
            self.store(release)?.clear().await.map_err(ReleaseError::from)?;
        }
        Ok(there == 0)
    }

    /// A file of a release and its content, as it comes; of a draft only with `drafts`.
    pub async fn file(
        &self,
        repo: &Repo,
        tag: &str,
        name: &str,
        drafts: bool,
    ) -> Result<(ReleaseFile, ObjectStream), AppError> {
        let release = self.get(repo, tag, drafts).await?;
        let file = release.files.iter().find(|f| f.name == name).cloned();
        let file = file.ok_or_else(|| ReleaseError::NoFile(name.to_owned()))?;
        let (_, content) = self.store(&release)?.get(&file.sha256).await.map_err(ReleaseError::from)?;
        Ok((file, content))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use futures_util::StreamExt;
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::Workspace;

    #[test]
    fn names_of_files() {
        for good in ["plektaro-0.2.0-x86_64.tar.gz", "SHA256SUMS", "a+b~1"] {
            assert!(is_file_name(good), "{good}");
        }
        for bad in ["", ".hidden", "-x", "a/b", "a b", "a\"b", "ä", "a\nb", "x."] {
            assert!(!is_file_name(bad), "{bad}");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}: {}", String::from_utf8_lossy(&done.stderr));
    }

    async fn exercise(folder: &Path, database: Database) {
        let data = folder.join("data");
        let workspace = Workspace::open(&data).unwrap();
        let hub = workspace.git().unwrap();
        // A PostgreSQL database outlives the test, so the owner is a new one.
        let repo = hub.create_repo(&format!("r{}", now()), "tool").await.unwrap();
        let (work, bare) = (folder.join("work"), data.join(&repo.owner).join("tool.git"));
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "--object-format=sha256"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "One"]);
        git(&work, &["tag", "v1"]);
        git(&work, &["push", "-q", bare.to_str().unwrap(), "v1", "v1:refs/tags/web/v1"]);

        let releases = Releases::new(hub.clone(), database, Blobs::open_releases(&data, None).unwrap());
        let new = |tag: &str| NewRelease { tag: tag.into(), notes: "New.\n".into(), ..Default::default() };
        let failed = |error: AppError| match error {
            AppError::Release(error) => error,
            other => panic!("{other}"),
        };
        assert!(matches!(
            failed(releases.create(&repo, None, &new("v2")).await.unwrap_err()),
            ReleaseError::NoTag(tag) if tag == "v2"
        ));
        let draft = releases.create(&repo, Some("ada"), &new("v1")).await.unwrap();
        assert_eq!((draft.title.as_str(), draft.notes.as_str(), draft.published), ("v1", "New.", None));
        assert_eq!(draft.tag_commit.as_ref(), Some(&draft.commit));
        assert!(matches!(failed(releases.create(&repo, None, &new("v1")).await.unwrap_err()), ReleaseError::Exists(_)));

        // Only who may write is shown a draft.
        assert_eq!(releases.list(&repo, false, 0).await.unwrap(), []);
        assert_eq!(releases.list(&repo, true, 0).await.unwrap().len(), 1);
        assert!(matches!(failed(releases.get(&repo, "v1", false).await.unwrap_err()), ReleaseError::NotFound(_)));

        let sum = |text: &str| Sha256::digest(text).iter().map(|b| format!("{b:02x}")).collect::<String>();
        let put = async |name: &str, text: &'static str, sha256: &str| {
            let body = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(text.as_bytes()))]);
            releases.put(&repo, "v1", name, (sha256, text.len() as u64), body).await
        };
        assert!(matches!(
            failed(put("tool", "a tool", &sum("another")).await.unwrap_err()),
            ReleaseError::Blob(BlobError::Mismatch(_))
        ));
        assert!(matches!(
            failed(put("../tool", "a tool", &sum("a tool")).await.unwrap_err()),
            ReleaseError::Invalid(_)
        ));
        assert_eq!(releases.get(&repo, "v1", true).await.unwrap().files, []);
        put("tool", "a first try", &sum("a first try")).await.unwrap();
        put("tool", "a tool", &sum("a tool")).await.unwrap();
        // Two names of one content.
        put("tool-1", "a tool", &sum("a tool")).await.unwrap();

        // Published, it is the commit the tag names by now, and nothing of it changes but what it says.
        git(&work, &["commit", "-q", "--allow-empty", "-m", "Two"]);
        git(&work, &["push", "-q", "-f", bare.to_str().unwrap(), "HEAD:refs/tags/v1"]);
        let publish = ReleaseChange { publish: true, ..Default::default() };
        let out = releases.change(&repo, "v1", &publish).await.unwrap();
        assert!(out.published.is_some() && out.commit != draft.commit && out.tag_commit.as_ref() == Some(&out.commit));
        assert_eq!(out.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["tool", "tool-1"]);
        assert!(matches!(
            failed(put("tool", "a virus", &sum("a virus")).await.unwrap_err()),
            ReleaseError::Published(_)
        ));
        let change = ReleaseChange { title: Some("One".into()), prerelease: Some(true), ..publish };
        let changed = releases.change(&repo, "v1", &change).await.unwrap();
        assert_eq!((changed.title.as_str(), changed.notes.as_str(), changed.prerelease), ("One", "New.", true));
        assert_eq!((changed.published, &changed.files), (out.published, &out.files));
        let (file, content) = releases.file(&repo, "v1", "tool", false).await.unwrap();
        let read: Vec<u8> = content.map(|part| part.unwrap().to_vec()).concat().await;
        assert_eq!((file.size, read.as_slice()), (6, &b"a tool"[..]));
        assert!(matches!(
            failed(releases.file(&repo, "v1", "none", false).await.map(|_| ()).unwrap_err()),
            ReleaseError::NoFile(_)
        ));
        // A tag that moved, or went, shows.
        git(&work, &["push", "-q", "-f", bare.to_str().unwrap(), "v1:refs/tags/v1"]);
        assert_eq!(releases.get(&repo, "v1", false).await.unwrap().tag_commit, Some(draft.commit));
        git(&work, &["push", "-q", bare.to_str().unwrap(), ":refs/tags/v1"]);
        assert_eq!(releases.list(&repo, false, 0).await.unwrap()[0].tag_commit, None);

        // A file on its way as its draft is removed leaves nothing.
        let brief = releases.create(&repo, None, &new("web/v1")).await.unwrap();
        let (there, of) = (releases.clone(), repo.clone());
        let slow = futures_util::stream::once(async move {
            there.remove(&of, "web/v1", false).await.unwrap();
            Ok::<_, std::io::Error>(Bytes::from_static(b"a tool"))
        });
        let late = releases.put(&repo, "web/v1", "tool", (&sum("a tool"), 6), Box::pin(slow)).await;
        assert!(matches!(failed(late.unwrap_err()), ReleaseError::NotFound(_)));
        let left = data.join(".plektaro/blobs/releases").join(&brief.id);
        assert!(!left.exists(), "its file stays");

        // A release goes with its files, and another's stay.
        releases.create(&repo, None, &new("web/v1")).await.unwrap();
        let kept = |id: &str| data.join(".plektaro/blobs/releases").join(id);
        assert!(kept(&out.id).is_dir());
        let kept_it = failed(releases.remove(&repo, "v1", false).await.unwrap_err());
        assert!(matches!(kept_it, ReleaseError::Published(_)) && kept(&out.id).is_dir());
        releases.remove(&repo, "v1", true).await.unwrap();
        assert!(!kept(&out.id).exists());
        let left = releases.list(&repo, true, 0).await.unwrap();
        assert_eq!(left.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["web/v1"]);
        assert_eq!(releases.list(&repo, true, 1).await.unwrap(), []);
    }

    #[tokio::test]
    async fn releases_in_sqlite() {
        let folder = std::env::temp_dir().join(format!("plektaro-releases-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        exercise(&folder, Database::open(&folder, None).await.unwrap()).await;
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// Against PostgreSQL, if `PLEKTARO_TEST_DATABASE_URL` names a database; otherwise skipped.
    #[tokio::test]
    async fn releases_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let _turn = crate::database::POSTGRES_TESTS.lock().await;
        let folder = std::env::temp_dir().join(format!("plektaro-releases-pg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        exercise(&folder, Database::open(&folder, Some(&url)).await.unwrap()).await;
        let _ = std::fs::remove_dir_all(&folder);
    }
}
