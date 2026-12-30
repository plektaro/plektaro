// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pull requests: someone asks to bring one branch of a repository into another, people comment and review, and
//! someone who may write merges it – through the work's rules, as every push ([`crate::Git::merge`]).
//!
//! They are kept in the server's database, numbered per repository. Who may do what is the caller's to check: read
//! to see and comment, write to open, merge and close (the author may close their own).
//!
//! The reviews here are the forge's: not signed, so they do not count for a work's rules, which ask for signed
//! `review`s of a `proposal` (RFC 0001, 7.4). OPEN: signing reviews from the web app and linking a pull request to
//! its `proposal`.

use plektaro_core::Repo;

use crate::{
    accounts::now,
    database::{Database, with_pool},
};

/// Why a pull request could not be made or changed.
#[derive(Debug, thiserror::Error)]
pub enum PullError {
    /// There is no pull request with this number.
    #[error("no pull request #{0}")]
    NotFound(i64),
    /// An open pull request asks the same already.
    #[error("pull request #{0} already asks to bring this branch in")]
    Exists(i64),
    /// What was given is not valid.
    #[error("{0}")]
    Invalid(&'static str),
    /// It is linked to a proposal of the work's log already.
    #[error("pull request #{0} has its proposal already")]
    Linked(i64),
    /// Its state does not allow it.
    #[error("pull request #{0} is {1}")]
    State(i64, &'static str),
    /// The database.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
}

/// Where a pull request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullState {
    /// It may be reviewed and merged.
    Open,
    /// Closed without being merged.
    Closed,
    /// Merged.
    Merged,
}

impl PullState {
    /// How the database and the API write it.
    pub fn as_str(self) -> &'static str {
        match self {
            PullState::Open => "open",
            PullState::Closed => "closed",
            PullState::Merged => "merged",
        }
    }

    fn parse(text: &str) -> Result<Self, sqlx::Error> {
        match text {
            "open" => Ok(PullState::Open),
            "closed" => Ok(PullState::Closed),
            "merged" => Ok(PullState::Merged),
            other => Err(sqlx::Error::Decode(format!("not a state: {other}").into())),
        }
    }
}

/// A pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    /// Its number in the repository.
    pub number: i64,
    /// What it is about: one line.
    pub title: String,
    /// What it says.
    pub body: String,
    /// Who opened it, if the server has accounts.
    pub author: Option<String>,
    /// The branch it is to be brought into.
    pub base: String,
    /// The branch it brings.
    pub head: String,
    /// Where it stands.
    pub state: PullState,
    /// Where the head stood when it was merged or closed.
    pub head_commit: Option<String>,
    /// The commit that merged it.
    pub merge_commit: Option<String>,
    /// Who merged or closed it.
    pub closed_by: Option<String>,
    /// When it was opened, in milliseconds since 1970.
    pub created: i64,
    /// When it last changed.
    pub updated: i64,
    /// Its proposal in the work's log, `sha256:…`, once someone signed one.
    pub proposal: Option<String>,
}

/// A verdict on a pull request's head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// It may be merged.
    Approve,
    /// It needs changes first.
    Changes,
    /// Only a comment.
    Comment,
}

impl Verdict {
    /// How the database and the API write it, as RFC 0001 does.
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Approve => "approve",
            Verdict::Changes => "changes",
            Verdict::Comment => "comment",
        }
    }

    fn parse(text: &str) -> Result<Self, sqlx::Error> {
        match text {
            "approve" => Ok(Verdict::Approve),
            "changes" => Ok(Verdict::Changes),
            "comment" => Ok(Verdict::Comment),
            other => Err(sqlx::Error::Decode(format!("not a verdict: {other}").into())),
        }
    }
}

/// A review of a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// Its id.
    pub id: i64,
    /// Who.
    pub author: Option<String>,
    /// The verdict.
    pub verdict: Verdict,
    /// What they said.
    pub body: String,
    /// The commit it is on.
    pub commit: String,
    /// When, in milliseconds since 1970.
    pub created: i64,
    /// Where it is signed: the `review` event in the work's log, and whose key signed it.
    pub signed: Option<Signature>,
}

/// A review's signature: its event in the work's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// The `review` event's id, `sha256:…`.
    pub event: String,
    /// The person of the work whose key signed it.
    pub signer: String,
}

/// Which side of a diff a line is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The old file.
    Old,
    /// The new file.
    New,
}

impl Side {
    /// How the database and the API write it.
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Old => "old",
            Side::New => "new",
        }
    }

    fn parse(text: &str) -> Result<Self, sqlx::Error> {
        match text {
            "old" => Ok(Side::Old),
            "new" => Ok(Side::New),
            other => Err(sqlx::Error::Decode(format!("not a side: {other}").into())),
        }
    }
}

/// Where in a diff a comment is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The file.
    pub path: String,
    /// The line, counted from 1.
    pub line: i64,
    /// On which side.
    pub side: Side,
    /// The commit whose diff it is.
    pub commit: String,
}

/// A comment on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// Its id.
    pub id: i64,
    /// Who.
    pub author: Option<String>,
    /// What they said.
    pub body: String,
    /// Where, if on a line of the diff.
    pub place: Option<Place>,
    /// When, in milliseconds since 1970.
    pub created: i64,
}

/// The longest text of a pull request, a comment or a review, in bytes.
pub const TEXT_MAX: usize = 65536;

fn title(text: &str) -> Result<String, PullError> {
    let text = text.trim();
    match text.is_empty() || text.chars().count() > 256 || text.contains(['\n', '\r']) {
        true => Err(PullError::Invalid("a title is one line of 1 to 256 characters")),
        false => Ok(text.to_owned()),
    }
}

fn body(text: &str) -> Result<String, PullError> {
    match text.len() > TEXT_MAX {
        true => Err(PullError::Invalid("a text is at most 64 KiB")),
        false => Ok(text.trim_end().to_owned()),
    }
}

type PullRow = (
    i64,
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    i64,
    Option<String>,
);

fn pull(row: PullRow) -> Result<Pull, PullError> {
    let (
        number,
        title,
        body,
        author,
        base,
        head,
        state,
        head_commit,
        merge_commit,
        closed_by,
        created,
        updated,
        proposal,
    ) = row;
    Ok(Pull {
        number,
        title,
        body,
        author,
        base,
        head,
        state: PullState::parse(&state)?,
        head_commit,
        merge_commit,
        closed_by,
        created,
        updated,
        proposal,
    })
}

/// The pull requests of a server, in its database.
#[derive(Debug, Clone)]
pub struct Pulls {
    database: Database,
}

impl Pulls {
    /// The pull requests in `database`.
    pub fn new(database: Database) -> Self {
        Pulls { database }
    }

    /// The issues of the same server, which share the numbers.
    pub fn issues(&self) -> crate::Issues {
        crate::Issues::new(self.database.clone())
    }

    /// What commits of the same server were called before.
    pub fn former_ids(&self) -> crate::FormerIds {
        crate::FormerIds::new(self.database.clone())
    }

    /// Opens a pull request to bring the branch `head` into `base` – both checked to be branches by the caller.
    pub async fn create(
        &self,
        repo: &Repo,
        author: Option<&str>,
        title_text: &str,
        body_text: &str,
        base: &str,
        head: &str,
    ) -> Result<Pull, PullError> {
        let (title, body) = (title(title_text)?, body(body_text)?);
        if base == head {
            return Err(PullError::Invalid("a branch cannot be brought into itself"));
        }
        let created = now();
        let made: Result<Result<i64, PullError>, sqlx::Error> = with_pool!(&self.database, pool => {
            async {
                let mut tx = pool.begin().await?;
                // A server that ran open has repositories that are not in the database yet: they are public.
                sqlx::query(
                    "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (owner, name) DO NOTHING",
                )
                .bind(&repo.owner).bind(&repo.name).bind(false).bind(created).execute(&mut *tx).await?;
                let open: Option<i64> = sqlx::query_scalar(
                    "SELECT number FROM plektaro_pulls
                     WHERE owner = $1 AND name = $2 AND base = $3 AND head = $4 AND state = 'open'",
                )
                .bind(&repo.owner).bind(&repo.name).bind(base).bind(head).fetch_optional(&mut *tx).await?;
                if let Some(number) = open {
                    return Ok(Err(PullError::Exists(number)));
                }
                // Taking the number locks the repository's row: two at once get two numbers.
                let number: i64 = sqlx::query_scalar(
                    "UPDATE plektaro_repos SET next_number = next_number + 1 WHERE owner = $1 AND name = $2
                     RETURNING next_number - 1",
                )
                .bind(&repo.owner).bind(&repo.name).fetch_one(&mut *tx).await?;
                sqlx::query(
                    "INSERT INTO plektaro_pulls (owner, name, number, title, body, author, base, head, state, created, updated)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'open', $9, $9)",
                )
                .bind(&repo.owner).bind(&repo.name).bind(number).bind(&title).bind(&body).bind(author)
                .bind(base).bind(head).bind(created).execute(&mut *tx).await?;
                tx.commit().await?;
                Ok(Ok(number))
            }.await
        });
        let number = made??;
        self.get(repo, number).await
    }

    /// The pull requests of a repository, newest first; only those in `state` and with a number below `before`, if
    /// given. At most 50.
    pub async fn list(
        &self,
        repo: &Repo,
        state: Option<PullState>,
        before: Option<i64>,
    ) -> Result<Vec<Pull>, PullError> {
        let state = state.map(PullState::as_str);
        let rows: Vec<PullRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(LIST)
            .bind(&repo.owner).bind(&repo.name).bind(state).bind(before).fetch_all(pool).await?
        });
        rows.into_iter().map(pull).collect()
    }

    /// A pull request.
    pub async fn get(&self, repo: &Repo, number: i64) -> Result<Pull, PullError> {
        let row: Option<PullRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(ONE).bind(&repo.owner).bind(&repo.name).bind(number).fetch_optional(pool).await?
        });
        row.map(pull).transpose()?.ok_or(PullError::NotFound(number))
    }

    /// Changes its title or text.
    pub async fn edit(
        &self,
        repo: &Repo,
        number: i64,
        new_title: Option<&str>,
        new_body: Option<&str>,
    ) -> Result<Pull, PullError> {
        let current = self.get(repo, number).await?;
        let title = match new_title {
            Some(text) => title(text)?,
            None => current.title,
        };
        let body = match new_body {
            Some(text) => body(text)?,
            None => current.body,
        };
        with_pool!(&self.database, pool => {
            sqlx::query("UPDATE plektaro_pulls SET title = $4, body = $5, updated = $6 WHERE owner = $1 AND name = $2 AND number = $3")
                .bind(&repo.owner).bind(&repo.name).bind(number).bind(&title).bind(&body).bind(now())
                .execute(pool).await.map(|_| ())?
        });
        self.get(repo, number).await
    }

    /// Closes an open pull request without merging it; `head` is where its branch stands.
    pub async fn close(
        &self,
        repo: &Repo,
        number: i64,
        by: Option<&str>,
        head: Option<&str>,
    ) -> Result<Pull, PullError> {
        self.change_state(repo, number, PullState::Open, PullState::Closed, by, head, None).await
    }

    /// Opens a closed pull request again.
    pub async fn reopen(&self, repo: &Repo, number: i64) -> Result<Pull, PullError> {
        self.change_state(repo, number, PullState::Closed, PullState::Open, None, None, None).await
    }

    /// Records that an open pull request was merged: its head and the commit that merged it.
    pub async fn merged(
        &self,
        repo: &Repo,
        number: i64,
        by: Option<&str>,
        head: &str,
        merge: &str,
    ) -> Result<Pull, PullError> {
        self.change_state(repo, number, PullState::Open, PullState::Merged, by, Some(head), Some(merge)).await
    }

    #[allow(clippy::too_many_arguments, reason = "each is one part of the change")]
    async fn change_state(
        &self,
        repo: &Repo,
        number: i64,
        from: PullState,
        to: PullState,
        by: Option<&str>,
        head: Option<&str>,
        merge: Option<&str>,
    ) -> Result<Pull, PullError> {
        let changed: u64 = with_pool!(&self.database, pool => {
            sqlx::query(
                "UPDATE plektaro_pulls SET state = $5, closed_by = $6, head_commit = $7, merge_commit = $8, updated = $9
                 WHERE owner = $1 AND name = $2 AND number = $3 AND state = $4",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(from.as_str()).bind(to.as_str())
            .bind(by).bind(head).bind(merge).bind(now())
            .execute(pool).await?.rows_affected()
        });
        let pull = self.get(repo, number).await?;
        match changed {
            0 => Err(PullError::State(number, pull.state.as_str())),
            _ => Ok(pull),
        }
    }

    /// Comments on a pull request, or on a line of its diff.
    pub async fn comment(
        &self,
        repo: &Repo,
        number: i64,
        author: Option<&str>,
        text: &str,
        place: Option<&Place>,
    ) -> Result<Comment, PullError> {
        let text = body(text)?;
        if text.is_empty() {
            return Err(PullError::Invalid("a comment says something"));
        }
        if let Some(place) = place
            && (place.line < 1 || place.path.is_empty() || place.path.len() > 4096)
        {
            return Err(PullError::Invalid("not a line of the diff"));
        }
        self.get(repo, number).await?;
        let created = now();
        let id: i64 = with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "INSERT INTO plektaro_pull_comments (owner, name, number, author, body, path, line, side, commit_id, created)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(author).bind(&text)
            .bind(place.map(|p| p.path.as_str())).bind(place.map(|p| p.line)).bind(place.map(|p| p.side.as_str()))
            .bind(place.map(|p| p.commit.as_str())).bind(created)
            .fetch_one(pool).await?
        });
        Ok(Comment { id, author: author.map(str::to_owned), body: text, place: place.cloned(), created })
    }

    /// The comments on a pull request, oldest first.
    pub async fn comments(&self, repo: &Repo, number: i64) -> Result<Vec<Comment>, PullError> {
        type Row = (i64, Option<String>, String, Option<String>, Option<i64>, Option<String>, Option<String>, i64);
        let rows: Vec<Row> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT id, author, body, path, line, side, commit_id, created FROM plektaro_pull_comments
                 WHERE owner = $1 AND name = $2 AND number = $3 ORDER BY id",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).fetch_all(pool).await?
        });
        rows.into_iter()
            .map(|(id, author, body, path, line, side, commit, created)| {
                let place = match (path, line, side, commit) {
                    (Some(path), Some(line), Some(side), Some(commit)) => {
                        Some(Place { path, line, side: Side::parse(&side)?, commit })
                    }
                    _ => None,
                };
                Ok(Comment { id, author, body, place, created })
            })
            .collect()
    }

    /// Links a pull request to its proposal in the work's log – once.
    pub async fn link(&self, repo: &Repo, number: i64, proposal: &str) -> Result<Pull, PullError> {
        let pull = self.get(repo, number).await?;
        if pull.proposal.is_some() {
            return Err(PullError::Linked(number));
        }
        let changed = with_pool!(&self.database, pool => {
            sqlx::query(
                "UPDATE plektaro_pulls SET proposal = $4
                 WHERE owner = $1 AND name = $2 AND number = $3 AND proposal IS NULL",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(proposal)
            .execute(pool).await?.rows_affected()
        });
        match changed {
            0 => Err(PullError::Linked(number)),
            _ => self.get(repo, number).await,
        }
    }

    /// A verdict on the pull request's head `commit` – with `signed`, one signed into the work's log.
    #[allow(clippy::too_many_arguments, reason = "each is one part of the review")]
    pub async fn review(
        &self,
        repo: &Repo,
        number: i64,
        author: Option<&str>,
        verdict: Verdict,
        text: &str,
        commit: &str,
        signed: Option<&Signature>,
    ) -> Result<Review, PullError> {
        let text = body(text)?;
        if verdict != Verdict::Approve && text.is_empty() {
            return Err(PullError::Invalid("a review that is not an approval says something"));
        }
        let pull = self.get(repo, number).await?;
        if pull.state != PullState::Open {
            return Err(PullError::State(number, pull.state.as_str()));
        }
        let created = now();
        let id: i64 = with_pool!(&self.database, pool => {
            sqlx::query_scalar(
                "INSERT INTO plektaro_pull_reviews
                 (owner, name, number, author, verdict, body, commit_id, created, event, signer)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(author).bind(verdict.as_str()).bind(&text)
            .bind(commit).bind(created).bind(signed.map(|s| &s.event)).bind(signed.map(|s| &s.signer))
            .fetch_one(pool).await?
        });
        let (author, commit, signed) = (author.map(str::to_owned), commit.to_owned(), signed.cloned());
        Ok(Review { id, author, verdict, body: text, commit, created, signed })
    }

    /// The reviews of a pull request, oldest first.
    pub async fn reviews(&self, repo: &Repo, number: i64) -> Result<Vec<Review>, PullError> {
        type Row = (i64, Option<String>, String, String, String, i64, Option<String>, Option<String>);
        let rows: Vec<Row> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT id, author, verdict, body, commit_id, created, event, signer FROM plektaro_pull_reviews
                 WHERE owner = $1 AND name = $2 AND number = $3 ORDER BY id",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).fetch_all(pool).await?
        });
        rows.into_iter()
            .map(|(id, author, verdict, body, commit, created, event, signer)| {
                let signed = event.zip(signer).map(|(event, signer)| Signature { event, signer });
                Ok(Review { id, author, verdict: Verdict::parse(&verdict)?, body, commit, created, signed })
            })
            .collect()
    }
}

const LIST: &str =
    "SELECT number, title, body, author, base, head, state, head_commit, merge_commit, closed_by, created, updated,
    proposal FROM plektaro_pulls WHERE owner = $1 AND name = $2 AND ($3 IS NULL OR state = $3)
    AND (CAST($4 AS bigint) IS NULL OR number < $4) ORDER BY number DESC LIMIT 50";

const ONE: &str =
    "SELECT number, title, body, author, base, head, state, head_commit, merge_commit, closed_by, created, updated,
    proposal FROM plektaro_pulls WHERE owner = $1 AND name = $2 AND number = $3";

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(kind: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("plektaro-pulls-{kind}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    async fn exercise(pulls: &Pulls) {
        let notes = Repo::new("ada", "notes").unwrap();
        let other = Repo::new("ada", "other").unwrap();
        // The first in a repository that is not in the database yet: it is taken in.
        let one = pulls.create(&notes, Some("lin"), " Add b ", "Please.\n\n", "main", "feature").await.unwrap();
        assert_eq!((one.number, one.title.as_str(), one.body.as_str()), (1, "Add b", "Please."));
        assert_eq!((one.state, one.author.as_deref()), (PullState::Open, Some("lin")));
        assert!(matches!(pulls.create(&notes, None, "Again", "", "main", "feature").await, Err(PullError::Exists(1))));
        assert!(matches!(pulls.create(&notes, None, "", "", "main", "x").await, Err(PullError::Invalid(_))));
        assert!(matches!(pulls.create(&notes, None, "a\nb", "", "main", "x").await, Err(PullError::Invalid(_))));
        assert!(matches!(pulls.create(&notes, None, "Self", "", "main", "main").await, Err(PullError::Invalid(_))));
        let two = pulls.create(&notes, None, "Fix c", "", "main", "fix").await.unwrap();
        assert_eq!(two.number, 2);
        assert_eq!(pulls.create(&other, None, "Elsewhere", "", "main", "x").await.unwrap().number, 1);
        let all: Vec<i64> = pulls.list(&notes, None, None).await.unwrap().iter().map(|p| p.number).collect();
        assert_eq!(all, [2, 1]);

        let edited = pulls.edit(&notes, 1, None, Some("Now with tests.")).await.unwrap();
        assert_eq!((edited.title.as_str(), edited.body.as_str()), ("Add b", "Now with tests."));
        assert!(matches!(pulls.get(&notes, 9).await, Err(PullError::NotFound(9))));

        let place = Place { path: "b.txt".into(), line: 3, side: Side::New, commit: "c".repeat(64) };
        pulls.comment(&notes, 1, Some("ada"), "Looks good", None).await.unwrap();
        pulls.comment(&notes, 1, Some("ada"), "Why this line?", Some(&place)).await.unwrap();
        assert!(matches!(pulls.comment(&notes, 1, None, "  ", None).await, Err(PullError::Invalid(_))));
        let comments = pulls.comments(&notes, 1).await.unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!((comments[0].place.as_ref(), comments[1].place.as_ref()), (None, Some(&place)));

        let head = "d".repeat(64);
        pulls.review(&notes, 1, Some("ada"), Verdict::Changes, "Add a test", &head, None).await.unwrap();
        let signature = Signature { event: format!("sha256:{}", "f".repeat(64)), signer: "ada".into() };
        pulls.review(&notes, 1, Some("ada"), Verdict::Approve, "", &head, Some(&signature)).await.unwrap();
        assert!(matches!(
            pulls.review(&notes, 1, None, Verdict::Changes, "", &head, None).await,
            Err(PullError::Invalid(_))
        ));
        let reviews = pulls.reviews(&notes, 1).await.unwrap();
        assert_eq!(reviews.iter().map(|r| r.verdict).collect::<Vec<_>>(), [Verdict::Changes, Verdict::Approve]);
        assert_eq!((reviews[0].signed.as_ref(), reviews[1].signed.as_ref()), (None, Some(&signature)));
        let proposal = format!("sha256:{}", "a".repeat(64));
        assert_eq!(pulls.link(&notes, 1, &proposal).await.unwrap().proposal, Some(proposal.clone()));
        assert!(matches!(pulls.link(&notes, 1, &proposal).await, Err(PullError::Linked(1))));

        let closed = pulls.close(&notes, 2, Some("ada"), Some(&head)).await.unwrap();
        assert_eq!((closed.state, closed.closed_by.as_deref()), (PullState::Closed, Some("ada")));
        assert!(matches!(pulls.close(&notes, 2, None, None).await, Err(PullError::State(2, "closed"))));
        assert_eq!(pulls.reopen(&notes, 2).await.unwrap().state, PullState::Open);
        let merged = pulls.merged(&notes, 1, Some("ada"), &head, &"e".repeat(64)).await.unwrap();
        assert_eq!((merged.state, merged.head_commit.as_deref()), (PullState::Merged, Some(head.as_str())));
        assert!(matches!(pulls.reopen(&notes, 1).await, Err(PullError::State(1, "merged"))));
        assert!(matches!(
            pulls.review(&notes, 1, None, Verdict::Approve, "", &head, None).await,
            Err(PullError::State(1, "merged"))
        ));
        let open: Vec<i64> =
            pulls.list(&notes, Some(PullState::Open), None).await.unwrap().iter().map(|p| p.number).collect();
        assert_eq!(open, [2]);
        // A branch merged once may be asked for again.
        assert_eq!(pulls.create(&notes, None, "More b", "", "main", "feature").await.unwrap().number, 3);
    }

    #[tokio::test]
    async fn pull_requests_in_sqlite() {
        let root = folder("sqlite");
        let pulls = Pulls::new(Database::open(&root, None).await.unwrap());
        exercise(&pulls).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Against PostgreSQL, if `PLEKTARO_TEST_DATABASE_URL` names one; it empties the tables first.
    #[tokio::test]
    async fn pull_requests_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let root = folder("postgres");
        let _one = crate::database::POSTGRES_TESTS.lock().await;
        let database = Database::open(&root, Some(&url)).await.unwrap();
        let Database::Postgres(pool) = &database else { panic!("not PostgreSQL") };
        sqlx::query("DELETE FROM plektaro_repos").execute(pool).await.unwrap();
        exercise(&Pulls::new(database)).await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
