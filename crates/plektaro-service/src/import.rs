// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bringing a repository over from GitHub, with its issues, labels, pull requests, reviews and comments, under the same
//! numbers. It is the operator's to run, on the server's folder and database. Everything is fetched first; then the
//! repository is put into its place and the rest written in one transaction – an import that fails leaves nothing.
//!
//! People there are not accounts here: what they wrote is theirs as `<login>@<host>`, which no handle can be, unless the
//! operator says which account a login is. Nothing imported is signed, so no review counts for a work's rules.

use std::collections::{BTreeMap, HashMap};

use base64::Engine as _;
use kernoid_http::{Client, Url};
use plektaro_core::Repo;
use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    AccountError, AppError, Git, GitError, IssueState, PullState, Side, Verdict,
    accounts::now,
    database::{Database, with_pool},
};

/// GitHub's API.
pub const GITHUB_API: &str = "https://api.github.com";

/// The most bytes taken of one answer: a page has at most 100 entries of at most 64 KiB of text.
const LARGEST_PAGE: usize = 64 << 20;

/// Why an import failed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// What was asked is not valid.
    #[error("{0}")]
    Invalid(String),
    /// GitHub did not answer as expected.
    #[error("GitHub: {0}")]
    Source(String),
    /// The repository or the database here.
    #[error(transparent)]
    App(#[from] AppError),
    /// The database.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
}

impl From<GitError> for ImportError {
    fn from(error: GitError) -> Self {
        ImportError::App(error.into())
    }
}

/// What to import, and as what.
#[derive(Clone)]
pub struct Import {
    /// The API: [`GITHUB_API`], or `https://<host>/api/v3` of a GitHub Enterprise server.
    pub api: String,
    /// The repository there, `<owner>/<name>`.
    pub source: String,
    /// A token that may read it; without one, only public repositories, and slowly.
    pub token: Option<String>,
    /// The repository here, which must not exist.
    pub into: Repo,
    /// Private or public; as there if not given.
    pub private: Option<bool>,
    /// The accounts here of logins there.
    pub people: BTreeMap<String, String>,
}

impl std::fmt::Debug for Import {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Import").field("source", &self.source).field("into", &self.into).finish_non_exhaustive()
    }
}

/// What an import brought.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Imported {
    /// Issues.
    pub issues: usize,
    /// Pull requests.
    pub pulls: usize,
    /// Comments and reviews.
    pub comments: usize,
    /// Whether only some may see it.
    pub private: bool,
    /// Whether it has files in Git LFS, which are not brought.
    pub lfs: bool,
}

#[derive(Debug, Deserialize)]
struct User {
    login: String,
}

#[derive(Debug, Deserialize)]
struct SourceRepo {
    full_name: String,
    clone_url: String,
    default_branch: Option<String>,
    private: bool,
}

#[derive(Debug, Deserialize)]
struct SourceLabel {
    name: String,
    color: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SourceIssue {
    number: i64,
    title: String,
    body: Option<String>,
    user: Option<User>,
    state: String,
    state_reason: Option<String>,
    closed_by: Option<User>,
    #[serde(default)]
    labels: Vec<SourceLabel>,
    created_at: jiff::Timestamp,
    updated_at: jiff::Timestamp,
    /// The list has the pull requests too.
    pull_request: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct SourceBranch {
    #[serde(rename = "ref")]
    name: String,
    sha: String,
    repo: Option<BranchRepo>,
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BranchRepo {
    full_name: String,
}

#[derive(Debug, Deserialize)]
struct SourcePull {
    number: i64,
    title: String,
    body: Option<String>,
    user: Option<User>,
    state: String,
    merged_at: Option<jiff::Timestamp>,
    merge_commit_sha: Option<String>,
    head: SourceBranch,
    base: SourceBranch,
    created_at: jiff::Timestamp,
    updated_at: jiff::Timestamp,
}

#[derive(Debug, Deserialize)]
struct SourceComment {
    body: Option<String>,
    user: Option<User>,
    created_at: jiff::Timestamp,
    /// Of a comment on an issue or a pull request.
    issue_url: Option<String>,
    /// Of a comment on a line of a pull request.
    pull_request_url: Option<String>,
    path: Option<String>,
    line: Option<i64>,
    original_line: Option<i64>,
    side: Option<String>,
    commit_id: Option<String>,
    original_commit_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SourceReview {
    body: Option<String>,
    user: Option<User>,
    state: String,
    commit_id: Option<String>,
    submitted_at: Option<jiff::Timestamp>,
}

/// GitHub's REST API, read only.
struct GitHub {
    client: Client,
    api: Url,
    token: Option<String>,
}

impl GitHub {
    fn new(api: &str, token: Option<String>) -> Result<Self, ImportError> {
        let api = Url::parse(&format!("{}/", api.trim_end_matches('/')))
            .map_err(|e| ImportError::Invalid(format!("{api}: {e}")))?;
        secure(&api)?;
        let client = Client::builder()
            .user_agent("plektaro")
            // A renamed repository is answered with one.
            .redirects(5)
            .connect_timeout(std::time::Duration::from_secs(20))
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|e| ImportError::Source(e.to_string()))?;
        Ok(GitHub { client, api, token })
    }

    /// The answer at `path`, and the address of the next page, if there is one.
    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<(T, Option<Url>), ImportError> {
        let failed = |e: kernoid_http::Error| ImportError::Source(e.to_string());
        let path = url.path().to_owned();
        let mut request = self
            .client
            .get(url)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28");
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let answer = request.send().await.map_err(failed)?;
        let status = answer.status();
        let header = |name: &str| answer.headers().get(name).map(str::to_owned);
        if !status.is_success() {
            let spent = header("x-ratelimit-remaining").as_deref() == Some("0");
            let until = header("x-ratelimit-reset").and_then(|at| jiff::Timestamp::from_second(at.parse().ok()?).ok());
            return Err(ImportError::Source(match (status.as_u16(), spent, until) {
                (403 | 429, true, Some(until)) if self.token.is_none() => {
                    format!("no more requests without a token until {until}")
                }
                (403 | 429, true, Some(until)) => format!("no more requests until {until}"),
                (404, ..) => format!("{path}: not found – or the token may not see it"),
                _ => format!("{path}: {status}"),
            }));
        }
        let next = header("link").as_deref().and_then(next_page).map(|next| self.api.join(&next));
        let next = next.transpose().map_err(|e| ImportError::Source(format!("the next page: {e}")))?;
        // The token goes nowhere else.
        if next.as_ref().is_some_and(|next| next.origin() != self.api.origin()) {
            return Err(ImportError::Source("the next page is on another host".into()));
        }
        let body = answer.bytes(LARGEST_PAGE).await.map_err(failed)?;
        let found = serde_json::from_slice(&body).map_err(|e| ImportError::Source(format!("{path}: {e}")))?;
        Ok((found, next))
    }

    fn url(&self, path: &str) -> Result<Url, ImportError> {
        self.api.join(path).map_err(|e| ImportError::Invalid(format!("{path}: {e}")))
    }

    async fn one<T: DeserializeOwned>(&self, path: &str) -> Result<T, ImportError> {
        Ok(self.get(self.url(path)?).await?.0)
    }

    async fn all<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, ImportError> {
        let (mut all, mut next) = (Vec::new(), Some(self.url(path)?));
        while let Some(url) = next {
            let (page, more): (Vec<T>, _) = self.get(url).await?;
            all.extend(page);
            next = more;
        }
        Ok(all)
    }
}

/// HTTPS, or plain HTTP to this machine.
fn secure(url: &Url) -> Result<(), ImportError> {
    let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match url.scheme() {
        "https" => Ok(()),
        "http" if here => Ok(()),
        _ => Err(ImportError::Invalid(format!("{url}: only https://"))),
    }
}

/// The address of the next page in a `Link` header.
fn next_page(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, about) = part.split_once(';')?;
        about.contains("rel=\"next\"").then(|| url.trim().trim_start_matches('<').trim_end_matches('>').to_owned())
    })
}

/// The number at the end of an address.
fn number_of(url: Option<&str>) -> Option<i64> {
    url?.rsplit('/').next()?.parse().ok()
}

/// A text as the database takes it: PostgreSQL takes no NUL.
fn clean(text: Option<String>) -> String {
    text.unwrap_or_default().replace('\0', "\u{fffd}").replace("\r\n", "\n").trim_end().to_owned()
}

/// A comment on a pull request, as it is written.
struct Said {
    number: i64,
    author: Option<String>,
    body: String,
    place: Option<(String, i64, Side, String)>,
    created: i64,
}

/// Imports a repository; `tell` hears how far it is.
pub async fn import(
    git: &Git,
    database: &Database,
    what: &Import,
    tell: &(dyn Fn(String) + Sync),
) -> Result<Imported, ImportError> {
    let into = &what.into;
    let known: Option<i64> = with_pool!(database, pool => {
        sqlx::query_scalar("SELECT created FROM plektaro_repos WHERE owner = $1 AND name = $2")
            .bind(&into.owner).bind(&into.name).fetch_optional(pool).await?
    });
    if known.is_some() || git.repositories.find(into).is_ok() {
        return Err(AppError::from(AccountError::RepoExists(into.owner.clone(), into.name.clone())).into());
    }
    let parts: Vec<&str> = what.source.split('/').collect();
    let plain = |part: &&str| {
        !matches!(*part, "" | "." | "..")
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if parts.len() != 2 || !parts.iter().all(plain) {
        return Err(ImportError::Invalid(format!("{:?}: not <owner>/<name>", what.source)));
    }
    let hub = GitHub::new(&what.api, what.token.clone())?;
    let base = format!("repos/{}", what.source);
    let source: SourceRepo = hub.one(&base).await?;
    let clone = Url::parse(&source.clone_url).map_err(|e| ImportError::Source(e.to_string()))?;
    secure(&clone).map_err(|_| ImportError::Source(format!("clones from {clone}, which is not https://")))?;
    let host = clone.host_str().unwrap_or("github.com").to_owned();
    let who = |user: Option<User>| {
        let login = user.map_or("ghost".into(), |u| u.login);
        // Logins are the same in any case.
        let mapped = what.people.iter().find(|(there, _)| there.eq_ignore_ascii_case(&login));
        Some(mapped.map_or_else(|| format!("{login}@{host}"), |(_, here)| here.clone()))
    };

    tell(format!("{}: issues, pull requests and comments", source.full_name));
    let labels: Vec<SourceLabel> = hub.all(&format!("{base}/labels?per_page=100")).await?;
    let mut issues: Vec<SourceIssue> =
        hub.all(&format!("{base}/issues?state=all&sort=created&direction=asc&per_page=100")).await?;
    issues.retain(|issue| issue.pull_request.is_none());
    let pulls: Vec<SourcePull> =
        hub.all(&format!("{base}/pulls?state=all&sort=created&direction=asc&per_page=100")).await?;
    let comments: Vec<SourceComment> =
        hub.all(&format!("{base}/issues/comments?sort=created&direction=asc&per_page=100")).await?;
    let on_lines: Vec<SourceComment> =
        hub.all(&format!("{base}/pulls/comments?sort=created&direction=asc&per_page=100")).await?;
    let mut reviews: Vec<(i64, SourceReview)> = Vec::new();
    for (index, pull) in pulls.iter().enumerate() {
        if index % 100 == 0 {
            tell(format!("reviews of {} pull requests, {index} done", pulls.len()));
        }
        let of: Vec<SourceReview> = hub.all(&format!("{base}/pulls/{}/reviews?per_page=100", pull.number)).await?;
        reviews.extend(of.into_iter().map(|review| (pull.number, review)));
    }

    tell(format!("{}: the repository", source.full_name));
    let basic = |token: &String| {
        let pair = format!("x-access-token:{token}");
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair))
    };
    // The token is for the host of the API and its own repositories: github.com for api.github.com.
    let own = hub.api.host_str().is_some_and(|api| api == host || api == format!("api.{host}"));
    let authorization = what.token.as_ref().filter(|_| own).map(basic);
    let fetched =
        git.repositories.fetch(clone.as_str(), authorization.as_deref(), source.default_branch.as_deref()).await?;
    let named = pulls.iter().flat_map(|p| [Some(&p.head.sha), p.merge_commit_sha.as_ref()]).flatten().cloned();
    let there = fetched.commits(named.collect()).await?;
    let lfs = fetched.uses_lfs().await?;

    let mut on_pulls: Vec<Said> = Vec::new();
    let mut on_issues: Vec<Said> = Vec::new();
    let is_pull: HashMap<i64, ()> = pulls.iter().map(|p| (p.number, ())).collect();
    let is_issue: HashMap<i64, ()> = issues.iter().map(|i| (i.number, ())).collect();
    for comment in comments {
        let Some(number) = number_of(comment.issue_url.as_deref()) else { continue };
        let created = comment.created_at.as_millisecond();
        let said = Said { number, author: who(comment.user), body: clean(comment.body), place: None, created };
        if is_pull.contains_key(&number) {
            on_pulls.push(said);
        } else if is_issue.contains_key(&number) {
            on_issues.push(said);
        }
    }
    for comment in on_lines {
        let Some(number) = number_of(comment.pull_request_url.as_deref()).filter(|n| is_pull.contains_key(n)) else {
            continue;
        };
        let side = if comment.side.as_deref() == Some("LEFT") { Side::Old } else { Side::New };
        // The line as it was when it was said: later commits may have moved or removed it.
        let line = comment.original_line.or(comment.line).filter(|line| *line > 0);
        let commit = comment.original_commit_id.or(comment.commit_id);
        let mut body = clean(comment.body);
        let place = match (comment.path, line, commit) {
            (Some(path), Some(line), Some(commit)) => Some((path, line, side, commit)),
            (Some(path), ..) => {
                body = format!("{path}: {body}");
                None
            }
            _ => None,
        };
        on_pulls.push(Said {
            number,
            author: who(comment.user),
            body,
            place,
            created: comment.created_at.as_millisecond(),
        });
    }
    on_pulls.sort_by_key(|said| said.created);

    struct Judged {
        number: i64,
        author: Option<String>,
        verdict: Verdict,
        body: String,
        commit: String,
        created: i64,
    }
    let mut judged: Vec<Judged> = Vec::new();
    for (number, review) in reviews {
        let body = clean(review.body);
        let verdict = match review.state.as_str() {
            "APPROVED" => Verdict::Approve,
            "CHANGES_REQUESTED" => Verdict::Changes,
            // One without words only holds comments on lines; a dismissed one holds no more, but what it said stays.
            "COMMENTED" | "DISMISSED" if !body.is_empty() => Verdict::Comment,
            _ => continue,
        };
        let (Some(at), Some(commit)) = (review.submitted_at, review.commit_id) else { continue };
        judged.push(Judged { number, author: who(review.user), verdict, body, commit, created: at.as_millisecond() });
    }
    judged.sort_by_key(|review| review.created);

    // An open pull request from another copy brings its branch along, as pull requests here are between branches.
    let mut heads: HashMap<i64, String> = HashMap::new();
    for pull in &pulls {
        let same = pull.head.repo.as_ref().is_some_and(|r| r.full_name.eq_ignore_ascii_case(&source.full_name));
        let head = match (same, pull.state.as_str()) {
            (true, _) => pull.head.name.clone(),
            (false, "open") => {
                let name = format!("github-pull-{}", pull.number);
                if let Some(commit) = fetched.commit(&format!("refs/pull/{}/head", pull.number)).await? {
                    fetched.branch(&name, &commit).await?;
                }
                name
            }
            (false, _) => pull.head.label.clone().unwrap_or_else(|| format!("{host}:{}", pull.head.name)),
        };
        heads.insert(pull.number, head);
    }

    let private = what.private.unwrap_or(source.private);
    let done = Imported {
        issues: issues.len(),
        pulls: pulls.len(),
        comments: on_issues.len() + on_pulls.len() + judged.len(),
        private,
        lfs,
    };
    let next = pulls.iter().map(|p| p.number).chain(issues.iter().map(|i| i.number)).max().unwrap_or(0) + 1;
    // What issues carry may be missing from the list, if a label was made meanwhile.
    let mut looks: BTreeMap<String, (String, String)> = BTreeMap::new();
    for label in issues.iter().flat_map(|i| &i.labels).chain(&labels) {
        let color = label.color.clone().filter(|c| c.len() == 6 && c.bytes().all(|b| b.is_ascii_hexdigit()));
        let color = color.unwrap_or_else(|| "888888".into()).to_ascii_lowercase();
        looks.insert(label.name.clone(), (color, label.description.clone().unwrap_or_default()));
    }
    let commit = |id: Option<&String>| id.filter(|id| there.contains(*id)).cloned();
    let (owner, name) = (&into.owner, &into.name);

    tell(format!("writing {} issues and {} pull requests", issues.len(), pulls.len()));
    with_pool!(database, pool => {
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO plektaro_repos (owner, name, private, created, next_number) VALUES ($1, $2, $3, $4, $5)")
            .bind(owner).bind(name).bind(private).bind(now()).bind(next).execute(&mut *tx).await?;
        for (label, (color, description)) in &looks {
            sqlx::query(
                "INSERT INTO plektaro_labels (owner, name, label, color, description) VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(owner).bind(name).bind(label).bind(color).bind(description).execute(&mut *tx).await?;
        }
        for issue in issues {
            let state = match (issue.state.as_str(), issue.state_reason.as_deref()) {
                ("open", _) => IssueState::Open,
                (_, Some("not_planned" | "duplicate")) => IssueState::Dropped,
                _ => IssueState::Done,
            };
            let closed_by = issue.closed_by.filter(|_| state != IssueState::Open).and_then(|user| who(Some(user)));
            sqlx::query(
                "INSERT INTO plektaro_issues (owner, name, number, title, body, author, state, closed_by, created, updated)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(owner).bind(name).bind(issue.number).bind(clean(Some(issue.title))).bind(clean(issue.body))
            .bind(who(issue.user)).bind(state.as_str()).bind(closed_by)
            .bind(issue.created_at.as_millisecond()).bind(issue.updated_at.as_millisecond())
            .execute(&mut *tx).await?;
            for label in issue.labels {
                sqlx::query("INSERT INTO plektaro_issue_labels (owner, name, number, label) VALUES ($1, $2, $3, $4)")
                    .bind(owner).bind(name).bind(issue.number).bind(label.name).execute(&mut *tx).await?;
            }
        }
        for said in on_issues {
            sqlx::query(
                "INSERT INTO plektaro_issue_comments (owner, name, number, author, body, created)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(owner).bind(name).bind(said.number).bind(said.author).bind(said.body).bind(said.created)
            .execute(&mut *tx).await?;
        }
        for pull in pulls {
            let state = match (&pull.merged_at, pull.state.as_str()) {
                (Some(_), _) => PullState::Merged,
                (None, "open") => PullState::Open,
                _ => PullState::Closed,
            };
            let over = state != PullState::Open;
            // GitHub names a commit that would merge an open or closed one, too.
            let merge = pull.merge_commit_sha.as_ref().filter(|_| state == PullState::Merged);
            sqlx::query(
                "INSERT INTO plektaro_pulls
                 (owner, name, number, title, body, author, base, head, state, head_commit, merge_commit, created, updated)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            )
            .bind(owner).bind(name).bind(pull.number).bind(clean(Some(pull.title))).bind(clean(pull.body))
            .bind(who(pull.user)).bind(pull.base.name).bind(heads.get(&pull.number)).bind(state.as_str())
            .bind(over.then(|| commit(Some(&pull.head.sha))).flatten()).bind(commit(merge))
            .bind(pull.created_at.as_millisecond()).bind(pull.updated_at.as_millisecond())
            .execute(&mut *tx).await?;
        }
        for said in on_pulls {
            let (path, line, side, on) = match said.place {
                Some((path, line, side, on)) => (Some(path), Some(line), Some(side.as_str()), Some(on)),
                None => (None, None, None, None),
            };
            sqlx::query(
                "INSERT INTO plektaro_pull_comments
                 (owner, name, number, author, body, path, line, side, commit_id, created)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(owner).bind(name).bind(said.number).bind(said.author).bind(said.body)
            .bind(path).bind(line).bind(side).bind(on).bind(said.created)
            .execute(&mut *tx).await?;
        }
        for review in judged {
            sqlx::query(
                "INSERT INTO plektaro_pull_reviews (owner, name, number, author, verdict, body, commit_id, created)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(owner).bind(name).bind(review.number).bind(review.author).bind(review.verdict.as_str())
            .bind(review.body).bind(review.commit).bind(review.created)
            .execute(&mut *tx).await?;
        }
        // The last thing that may fail but the commit itself: before it, nothing of the import is there.
        git.repositories.place(into, fetched)?;
        tx.commit().await?;
    });
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_follow_their_links() {
        let link = r#"<https://api.github.com/x?page=1>; rel="prev", <https://api.github.com/x?page=3>; rel="next""#;
        assert_eq!(next_page(link).as_deref(), Some("https://api.github.com/x?page=3"));
        assert_eq!(next_page(r#"<https://api.github.com/x?page=1>; rel="first""#), None);
        assert_eq!(number_of(Some("https://api.github.com/repos/a/b/issues/12")), Some(12));
        for (url, good) in
            [("https://a.b", true), ("http://127.0.0.1:1", true), ("http://a.b", false), ("file:///", false)]
        {
            assert_eq!(secure(&Url::parse(url).unwrap()).is_ok(), good, "{url}");
        }
        assert_eq!(clean(Some("a\r\nb\0 \n".into())), "a\nb\u{fffd}");
    }
}
