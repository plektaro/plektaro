// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issues: what is to be done or decided about a repository, with comments and labels. They are kept in the server's
//! database and share their numbers with the pull requests, so `#12` is one thing. Who may do what is the caller's to
//! check: read to see, open and comment; an issue's author and those who may write change it; write for labels.

use plektaro_core::Repo;

use crate::{
    accounts::now,
    database::{Database, with_pool},
    pulls::TEXT_MAX,
};

/// Why an issue could not be made or changed.
#[derive(Debug, thiserror::Error)]
pub enum IssueError {
    /// There is no issue with this number.
    #[error("no issue #{0}")]
    NotFound(i64),
    /// There is no such label.
    #[error("no label {0:?}")]
    NoLabel(String),
    /// What was given is not valid.
    #[error("{0}")]
    Invalid(&'static str),
    /// The database.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
}

/// Where an issue stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueState {
    /// To be done.
    Open,
    /// Closed: it is done.
    Done,
    /// Closed: it will not be done.
    Dropped,
}

impl IssueState {
    /// How the database and the API write it.
    pub fn as_str(self) -> &'static str {
        match self {
            IssueState::Open => "open",
            IssueState::Done => "done",
            IssueState::Dropped => "dropped",
        }
    }

    fn parse(text: &str) -> Result<Self, sqlx::Error> {
        match text {
            "open" => Ok(IssueState::Open),
            "done" => Ok(IssueState::Done),
            "dropped" => Ok(IssueState::Dropped),
            other => Err(sqlx::Error::Decode(format!("not a state: {other}").into())),
        }
    }
}

/// An issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Its number in the repository.
    pub number: i64,
    /// What it is about: one line.
    pub title: String,
    /// What it says.
    pub body: String,
    /// Who opened it, if the server has accounts; `<name>@<host>` for someone elsewhere, if it was imported.
    pub author: Option<String>,
    /// Where it stands.
    pub state: IssueState,
    /// Who closed it.
    pub closed_by: Option<String>,
    /// When it was opened, in milliseconds since 1970.
    pub created: i64,
    /// When it last changed.
    pub updated: i64,
    /// How many comments it has.
    pub comments: i64,
    /// Its labels, by name.
    pub labels: Vec<String>,
}

/// A comment on an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueComment {
    /// Its id.
    pub id: i64,
    /// Who.
    pub author: Option<String>,
    /// What they said.
    pub body: String,
    /// When, in milliseconds since 1970.
    pub created: i64,
}

/// A label of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    /// Its name.
    pub name: String,
    /// Its colour: six lowercase hexadecimal digits.
    pub color: String,
    /// What it is for.
    pub description: String,
}

/// Which issues to list.
#[derive(Debug, Clone, Default)]
pub struct IssueFilter {
    /// Only the open (`true`) or the closed ones.
    pub open: Option<bool>,
    /// Only those with this label.
    pub label: Option<String>,
    /// Only those with this in their title or text.
    pub text: Option<String>,
    /// Only those with a lower number – the page after the one that ended there.
    pub before: Option<i64>,
}

/// How many issues a list has at most.
pub const ISSUES_PAGE: i64 = 50;

/// What to change about an issue.
#[derive(Debug, Clone, Default)]
pub struct IssueChange {
    /// A new title.
    pub title: Option<String>,
    /// A new text.
    pub body: Option<String>,
    /// Open again, or closed.
    pub state: Option<IssueState>,
    /// All its labels from now on.
    pub labels: Option<Vec<String>>,
}

fn title(text: &str) -> Result<String, IssueError> {
    let text = text.trim();
    match text.is_empty() || text.chars().count() > 256 || text.contains(['\n', '\r', '\0']) {
        true => Err(IssueError::Invalid("a title is one line of 1 to 256 characters")),
        false => Ok(text.to_owned()),
    }
}

fn body(text: &str) -> Result<String, IssueError> {
    match text.len() > TEXT_MAX || text.contains('\0') {
        true => Err(IssueError::Invalid("a text is at most 64 KiB, without NUL")),
        false => Ok(text.trim_end().to_owned()),
    }
}

/// A label's name, checked.
fn label_name(text: &str) -> Result<String, IssueError> {
    let text = text.trim();
    match text.is_empty() || text.chars().count() > 50 || text.chars().any(char::is_control) {
        true => Err(IssueError::Invalid("a label's name is 1 to 50 characters on one line")),
        false => Ok(text.to_owned()),
    }
}

/// The numbers of the issues that `text` says it closes: `closes #12`, `fixes #3`, `resolves #4` and their forms, as
/// other forges read them.
pub fn closed_by_text(text: &str) -> Vec<i64> {
    let words: Vec<&str> = text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')')).collect();
    let mut found = Vec::new();
    for pair in words.windows(2) {
        let verb = pair[0].trim_end_matches(':').to_lowercase();
        let closes = matches!(
            verb.as_str(),
            "close" | "closes" | "closed" | "fix" | "fixes" | "fixed" | "resolve" | "resolves" | "resolved"
        );
        let number = pair[1].strip_prefix('#').map(|n| n.trim_end_matches(['.', '!', ':']));
        if let (true, Some(Ok(number))) = (closes, number.map(str::parse))
            && !found.contains(&number)
        {
            found.push(number);
        }
    }
    found
}

type IssueRow = (i64, String, String, Option<String>, String, Option<String>, i64, i64, i64);

fn issue(row: IssueRow) -> Result<Issue, IssueError> {
    let (number, title, body, author, state, closed_by, created, updated, comments) = row;
    let state = IssueState::parse(&state)?;
    Ok(Issue { number, title, body, author, state, closed_by, created, updated, comments, labels: Vec::new() })
}

const ONE: &str = "SELECT number, title, body, author, state, closed_by, created, updated,
    (SELECT COUNT(*) FROM plektaro_issue_comments c WHERE c.owner = i.owner AND c.name = i.name AND c.number = i.number)
    FROM plektaro_issues i WHERE owner = $1 AND name = $2 AND number = $3";

const LIST: &str = "SELECT number, title, body, author, state, closed_by, created, updated,
    (SELECT COUNT(*) FROM plektaro_issue_comments c WHERE c.owner = i.owner AND c.name = i.name AND c.number = i.number)
    FROM plektaro_issues i WHERE owner = $1 AND name = $2
    AND (CAST($3 AS bigint) IS NULL OR (CASE WHEN state = 'open' THEN 1 ELSE 0 END) = $3)
    AND (CAST($4 AS text) IS NULL OR EXISTS (SELECT 1 FROM plektaro_issue_labels l
         WHERE l.owner = i.owner AND l.name = i.name AND l.number = i.number AND l.label = $4))
    AND (CAST($5 AS text) IS NULL OR lower(title) LIKE $5 ESCAPE '\\' OR lower(body) LIKE $5 ESCAPE '\\')
    AND (CAST($6 AS bigint) IS NULL OR number < $6)
    ORDER BY number DESC LIMIT $7";

/// The issues of a server, in its database.
#[derive(Debug, Clone)]
pub struct Issues {
    database: Database,
}

impl Issues {
    /// The issues in `database`.
    pub fn new(database: Database) -> Self {
        Issues { database }
    }

    /// Opens an issue.
    pub async fn create(
        &self,
        repo: &Repo,
        author: Option<&str>,
        title_text: &str,
        body_text: &str,
        labels: &[String],
    ) -> Result<Issue, IssueError> {
        let (title, body, created) = (title(title_text)?, body(body_text)?, now());
        self.known(repo, labels).await?;
        let number: i64 = with_pool!(&self.database, pool => {
            let mut tx = pool.begin().await?;
            // A server that ran open has repositories that are not in the database yet: they are public.
            sqlx::query(
                "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (owner, name) DO NOTHING",
            )
            .bind(&repo.owner).bind(&repo.name).bind(false).bind(created).execute(&mut *tx).await?;
            // Taking the number locks the repository's row: two at once get two numbers.
            let number: i64 = sqlx::query_scalar(
                "UPDATE plektaro_repos SET next_number = next_number + 1 WHERE owner = $1 AND name = $2
                 RETURNING next_number - 1",
            )
            .bind(&repo.owner).bind(&repo.name).fetch_one(&mut *tx).await?;
            sqlx::query(
                "INSERT INTO plektaro_issues (owner, name, number, title, body, author, state, created, updated)
                 VALUES ($1, $2, $3, $4, $5, $6, 'open', $7, $7)",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(&title).bind(&body).bind(author).bind(created)
            .execute(&mut *tx).await?;
            for label in labels {
                sqlx::query(ADD_LABEL).bind(&repo.owner).bind(&repo.name).bind(number).bind(label)
                    .execute(&mut *tx).await?;
            }
            tx.commit().await?;
            number
        });
        self.get(repo, number).await
    }

    /// An issue.
    pub async fn get(&self, repo: &Repo, number: i64) -> Result<Issue, IssueError> {
        let row: Option<IssueRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(ONE).bind(&repo.owner).bind(&repo.name).bind(number).fetch_optional(pool).await?
        });
        let mut found = vec![row.map(issue).transpose()?.ok_or(IssueError::NotFound(number))?];
        self.label(repo, &mut found).await?;
        Ok(found.remove(0))
    }

    /// The issues of a repository that `filter` lets through, newest first, at most [`ISSUES_PAGE`].
    pub async fn list(&self, repo: &Repo, filter: &IssueFilter) -> Result<Vec<Issue>, IssueError> {
        let text = filter.text.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(|text| {
            let text = text.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            format!("%{text}%")
        });
        let rows: Vec<IssueRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(LIST)
                .bind(&repo.owner).bind(&repo.name).bind(filter.open.map(i64::from)).bind(&filter.label).bind(&text)
                .bind(filter.before).bind(ISSUES_PAGE).fetch_all(pool).await?
        });
        let mut found = rows.into_iter().map(issue).collect::<Result<Vec<_>, _>>()?;
        self.label(repo, &mut found).await?;
        Ok(found)
    }

    /// Puts the labels of `issues` into them.
    async fn label(&self, repo: &Repo, issues: &mut [Issue]) -> Result<(), IssueError> {
        let numbers = issues.iter().map(|i| i.number);
        let (Some(first), Some(last)) = (numbers.clone().min(), numbers.max()) else { return Ok(()) };
        let rows: Vec<(i64, String)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT number, label FROM plektaro_issue_labels
                 WHERE owner = $1 AND name = $2 AND number BETWEEN $3 AND $4 ORDER BY label",
            )
            .bind(&repo.owner).bind(&repo.name).bind(first).bind(last).fetch_all(pool).await?
        });
        for (number, label) in rows {
            if let Some(issue) = issues.iter_mut().find(|i| i.number == number) {
                issue.labels.push(label);
            }
        }
        Ok(())
    }

    /// Changes an issue: what `change` has, at once. `by` closes it.
    pub async fn change(
        &self,
        repo: &Repo,
        number: i64,
        by: Option<&str>,
        change: &IssueChange,
    ) -> Result<Issue, IssueError> {
        let title = change.title.as_deref().map(title).transpose()?;
        let body = change.body.as_deref().map(body).transpose()?;
        if let Some(labels) = &change.labels {
            self.known(repo, labels).await?;
        }
        let state = change.state.map(IssueState::as_str);
        let closed_by = by.filter(|_| change.state != Some(IssueState::Open));
        let changed: u64 = with_pool!(&self.database, pool => {
            let mut tx = pool.begin().await?;
            let changed = sqlx::query(
                "UPDATE plektaro_issues SET title = COALESCE($4, title), body = COALESCE($5, body),
                 closed_by = CASE WHEN CAST($6 AS text) IS NULL OR $6 = state THEN closed_by ELSE $7 END,
                 state = COALESCE($6, state), updated = $8
                 WHERE owner = $1 AND name = $2 AND number = $3",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(&title).bind(&body).bind(state).bind(closed_by)
            .bind(now()).execute(&mut *tx).await?.rows_affected();
            if let (Some(labels), 1) = (&change.labels, changed) {
                sqlx::query("DELETE FROM plektaro_issue_labels WHERE owner = $1 AND name = $2 AND number = $3")
                    .bind(&repo.owner).bind(&repo.name).bind(number).execute(&mut *tx).await?;
                for label in labels {
                    sqlx::query(ADD_LABEL).bind(&repo.owner).bind(&repo.name).bind(number).bind(label)
                        .execute(&mut *tx).await?;
                }
            }
            tx.commit().await?;
            changed
        });
        match changed {
            0 => Err(IssueError::NotFound(number)),
            _ => self.get(repo, number).await,
        }
    }

    /// Closes the open ones of `numbers` as done – what a merged pull request says it closes. Those that are no issues
    /// or closed already stay as they are.
    pub async fn done(&self, repo: &Repo, numbers: &[i64], by: Option<&str>) -> Result<(), IssueError> {
        for number in numbers {
            with_pool!(&self.database, pool => {
                sqlx::query(
                    "UPDATE plektaro_issues SET state = 'done', closed_by = $4, updated = $5
                     WHERE owner = $1 AND name = $2 AND number = $3 AND state = 'open'",
                )
                .bind(&repo.owner).bind(&repo.name).bind(number).bind(by).bind(now()).execute(pool).await?;
            });
        }
        Ok(())
    }

    /// Comments on an issue.
    pub async fn comment(
        &self,
        repo: &Repo,
        number: i64,
        author: Option<&str>,
        text: &str,
    ) -> Result<IssueComment, IssueError> {
        let body = body(text)?;
        if body.is_empty() {
            return Err(IssueError::Invalid("a comment says something"));
        }
        self.get(repo, number).await?;
        let created = now();
        let id: i64 = with_pool!(&self.database, pool => {
            let mut tx = pool.begin().await?;
            let id = sqlx::query_scalar(
                "INSERT INTO plektaro_issue_comments (owner, name, number, author, body, created)
                 VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).bind(author).bind(&body).bind(created)
            .fetch_one(&mut *tx).await?;
            sqlx::query("UPDATE plektaro_issues SET updated = $4 WHERE owner = $1 AND name = $2 AND number = $3")
                .bind(&repo.owner).bind(&repo.name).bind(number).bind(created).execute(&mut *tx).await?;
            tx.commit().await?;
            id
        });
        Ok(IssueComment { id, author: author.map(str::to_owned), body, created })
    }

    /// The comments on an issue, oldest first.
    pub async fn comments(&self, repo: &Repo, number: i64) -> Result<Vec<IssueComment>, IssueError> {
        let rows: Vec<(i64, Option<String>, String, i64)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT id, author, body, created FROM plektaro_issue_comments
                 WHERE owner = $1 AND name = $2 AND number = $3 ORDER BY id",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).fetch_all(pool).await?
        });
        Ok(rows.into_iter().map(|(id, author, body, created)| IssueComment { id, author, body, created }).collect())
    }

    /// The labels of a repository, by name.
    pub async fn labels(&self, repo: &Repo) -> Result<Vec<Label>, IssueError> {
        let rows: Vec<(String, String, String)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT label, color, description FROM plektaro_labels WHERE owner = $1 AND name = $2 ORDER BY label",
            )
            .bind(&repo.owner).bind(&repo.name).fetch_all(pool).await?
        });
        Ok(rows.into_iter().map(|(name, color, description)| Label { name, color, description }).collect())
    }

    /// Makes a label, or changes the one of this name.
    pub async fn set_label(&self, repo: &Repo, label: &Label) -> Result<Label, IssueError> {
        let name = label_name(&label.name)?;
        let color = label.color.trim_start_matches('#').to_ascii_lowercase();
        if color.len() != 6 || !color.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(IssueError::Invalid("a colour is six hexadecimal digits"));
        }
        let description = label.description.trim().to_owned();
        if description.chars().count() > 200 || description.chars().any(char::is_control) {
            return Err(IssueError::Invalid("a label's description is one line of at most 200 characters"));
        }
        with_pool!(&self.database, pool => {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (owner, name) DO NOTHING",
            )
            .bind(&repo.owner).bind(&repo.name).bind(false).bind(now()).execute(&mut *tx).await?;
            sqlx::query(
                "INSERT INTO plektaro_labels (owner, name, label, color, description) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (owner, name, label) DO UPDATE SET color = $4, description = $5",
            )
            .bind(&repo.owner).bind(&repo.name).bind(&name).bind(&color).bind(&description).execute(&mut *tx).await?;
            tx.commit().await?;
        });
        Ok(Label { name, color, description })
    }

    /// Removes a label, from its issues too.
    pub async fn remove_label(&self, repo: &Repo, name: &str) -> Result<(), IssueError> {
        let removed = with_pool!(&self.database, pool => {
            sqlx::query("DELETE FROM plektaro_labels WHERE owner = $1 AND name = $2 AND label = $3")
                .bind(&repo.owner).bind(&repo.name).bind(name).execute(pool).await?.rows_affected()
        });
        match removed {
            0 => Err(IssueError::NoLabel(name.to_owned())),
            _ => Ok(()),
        }
    }

    /// Whether the repository has all of `labels`.
    async fn known(&self, repo: &Repo, labels: &[String]) -> Result<(), IssueError> {
        if labels.is_empty() {
            return Ok(());
        }
        let known = self.labels(repo).await?;
        match labels.iter().find(|label| !known.iter().any(|k| k.name == **label)) {
            Some(missing) => Err(IssueError::NoLabel(missing.clone())),
            None => Ok(()),
        }
    }
}

const ADD_LABEL: &str = "INSERT INTO plektaro_issue_labels (owner, name, number, label) VALUES ($1, $2, $3, $4)
    ON CONFLICT (owner, name, number, label) DO NOTHING";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IssueState::*, Pulls};

    #[test]
    fn a_text_names_what_it_closes() {
        assert_eq!(closed_by_text("Closes #12, fixes: #3.\nresolved #12; see #4 (Fix #7)"), [12, 3, 7]);
        assert_eq!(closed_by_text("closes 12, closing #5, fixes #x, prefixes #6"), [0i64; 0]);
    }

    async fn exercise(database: Database) {
        // A PostgreSQL database outlives the test, so the owner is a new one.
        let repo = Repo::new(&format!("i{}", now()), "notes").unwrap();
        let (issues, pulls) = (Issues::new(database.clone()), Pulls::new(database));
        let one = issues.create(&repo, Some("lin"), " It breaks ", "When 100% full.\n", &[]).await.unwrap();
        assert_eq!((one.number, one.title.as_str(), one.body.as_str()), (1, "It breaks", "When 100% full."));
        // One row of numbers for issues and pull requests.
        assert_eq!(pulls.create(&repo, None, "Fix", "", "main", "fix").await.unwrap().number, 2);
        let bug = Label { name: "bug".into(), color: "#D73A4A".into(), description: String::new() };
        assert!(matches!(
            issues.create(&repo, None, "x", "", &["bug".into()]).await,
            Err(IssueError::NoLabel(name)) if name == "bug"
        ));
        assert_eq!(issues.set_label(&repo, &bug).await.unwrap().color, "d73a4a");
        let red = Label { color: "red".into(), ..bug.clone() };
        assert!(matches!(issues.set_label(&repo, &red).await, Err(IssueError::Invalid(_))));
        let three = issues.create(&repo, None, "Slow", "", &["bug".into(), "bug".into()]).await.unwrap();
        assert_eq!((three.number, three.labels.as_slice()), (3, &["bug".to_owned()][..]));
        assert!(matches!(issues.get(&repo, 2).await, Err(IssueError::NotFound(2))));
        assert!(matches!(issues.create(&repo, None, "a\nb", "", &[]).await, Err(IssueError::Invalid(_))));

        issues.comment(&repo, 1, Some("ada"), "Same here").await.unwrap();
        assert!(matches!(issues.comment(&repo, 1, None, " \n").await, Err(IssueError::Invalid(_))));
        assert!(matches!(issues.comment(&repo, 9, None, "x").await, Err(IssueError::NotFound(9))));
        assert_eq!(issues.comments(&repo, 1).await.unwrap()[0].body, "Same here");

        let numbers = async |filter: IssueFilter| {
            issues.list(&repo, &filter).await.unwrap().iter().map(|i| i.number).collect::<Vec<_>>()
        };
        assert_eq!(numbers(IssueFilter::default()).await, [3, 1]);
        assert_eq!(numbers(IssueFilter { before: Some(3), ..Default::default() }).await, [1]);
        assert_eq!(numbers(IssueFilter { label: Some("bug".into()), ..Default::default() }).await, [3]);
        assert_eq!(numbers(IssueFilter { text: Some("100%".into()), ..Default::default() }).await, [1]);
        assert_eq!(numbers(IssueFilter { text: Some("0_f".into()), ..Default::default() }).await, [0i64; 0]);
        assert_eq!(numbers(IssueFilter { text: Some("BREAKS".into()), ..Default::default() }).await, [1]);

        let state = |state| IssueChange { state: Some(state), ..Default::default() };
        let closed = issues.change(&repo, 1, Some("ada"), &state(Dropped)).await.unwrap();
        assert_eq!((closed.state, closed.closed_by.as_deref(), closed.comments), (Dropped, Some("ada"), 1));
        // Another change does not change who closed it.
        let title = IssueChange { title: Some("It broke".into()), ..Default::default() };
        assert_eq!(issues.change(&repo, 1, Some("lin"), &title).await.unwrap().closed_by.as_deref(), Some("ada"));
        assert_eq!(numbers(IssueFilter { open: Some(false), ..Default::default() }).await, [1]);
        let opened = issues.change(&repo, 1, Some("ada"), &state(Open)).await.unwrap();
        assert_eq!((opened.state, opened.closed_by), (Open, None));
        issues.done(&repo, &[3, 2, 77], Some("ada")).await.unwrap();
        assert_eq!(issues.get(&repo, 3).await.unwrap().state, Done);
        assert_eq!(numbers(IssueFilter { open: Some(true), ..Default::default() }).await, [1]);

        let labels = IssueChange { labels: Some(vec!["bug".into()]), ..Default::default() };
        assert_eq!(issues.change(&repo, 1, None, &labels).await.unwrap().labels, ["bug"]);
        issues.remove_label(&repo, "bug").await.unwrap();
        assert!(issues.get(&repo, 1).await.unwrap().labels.is_empty());
        assert!(matches!(issues.remove_label(&repo, "bug").await, Err(IssueError::NoLabel(_))));
        assert!(matches!(issues.change(&repo, 9, None, &title).await, Err(IssueError::NotFound(9))));
    }

    #[tokio::test]
    async fn issues_in_sqlite() {
        let root = std::env::temp_dir().join(format!("plektaro-issues-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        exercise(Database::open(&root, None).await.unwrap()).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Against PostgreSQL, if `PLEKTARO_TEST_DATABASE_URL` names one.
    #[tokio::test]
    async fn issues_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let _one = crate::database::POSTGRES_TESTS.lock().await;
        exercise(Database::open(std::path::Path::new("."), Some(&url)).await.unwrap()).await;
    }
}
