// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reading a repository to show it: its branches and tags, the files at a commit, the history and what a commit
//! changed – with the `git` program, as everything else here.
//!
//! What may be asked for is narrow on purpose: a revision is a branch, a tag or a full object id, never Git's revision
//! syntax (`HEAD~2`, `@{…}`, `:/text`); a path is made of plain parts, never `..`. Every answer has a limit.

use std::{path::Path, process::Stdio};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use crate::{GitError, Repo, Repositories, output::Output, std_git};

/// The most a file's content is read into memory to be shown; larger files are only offered to download.
pub const SHOW_MAX: u64 = 1 << 20;

/// The most a diff is read before it is cut off, in bytes of its patch.
pub const DIFF_MAX: usize = 4 << 20;

/// How much of the list of files a commit changed is read.
const LIST_MAX: usize = 8 << 20;

/// The most files and folders of a commit that is compared or handed out as an archive.
pub const TREE_MAX: usize = 500_000;

/// The most commits one page of a history has.
pub const PAGE_MAX: usize = 100;

/// A branch or a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// Its short name, such as `main` or `v1.0`.
    pub name: String,
    /// The commit it points at (a tag: the commit it tags).
    pub commit: String,
}

/// The branches and tags of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct References {
    /// The branch a clone checks out (`HEAD`), if it exists.
    pub default: Option<String>,
    /// Every branch, by name.
    pub branches: Vec<Reference>,
    /// Every tag, by name.
    pub tags: Vec<Reference>,
}

/// What an entry of a tree is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A folder.
    Tree,
    /// A file.
    File,
    /// A file that may be run.
    Executable,
    /// A symbolic link; its target is its content.
    Link,
    /// A submodule: a commit of another repository.
    Submodule,
}

impl Kind {
    fn from_mode(mode: &str) -> Option<Self> {
        match mode {
            "040000" => Some(Kind::Tree),
            "100644" | "100664" => Some(Kind::File),
            "100755" => Some(Kind::Executable),
            "120000" => Some(Kind::Link),
            "160000" => Some(Kind::Submodule),
            _ => None,
        }
    }
}

/// An entry of a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Its name in the folder.
    pub name: String,
    /// What it is.
    pub kind: Kind,
    /// Its object.
    pub id: String,
    /// Its size in bytes, for files and links.
    pub size: Option<u64>,
}

/// A file at a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    /// Its object.
    pub id: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its content, if it is at most [`SHOW_MAX`].
    pub content: Option<Vec<u8>>,
}

/// What a path at a commit is: a folder or a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// A folder and its entries: folders first, then by name.
    Tree(Vec<Entry>),
    /// A file.
    Blob(Blob),
}

/// A person and a time, as a commit names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// The name.
    pub name: String,
    /// The address.
    pub email: String,
    /// Seconds since 1970, UTC.
    pub time: i64,
}

/// A commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// Its object.
    pub id: String,
    /// The commits it follows.
    pub parents: Vec<String>,
    /// Who wrote it.
    pub author: Signature,
    /// Who committed it.
    pub committer: Signature,
    /// The first line of its message.
    pub summary: String,
    /// The rest of its message.
    pub body: String,
}

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// It is new.
    Added,
    /// It is gone.
    Deleted,
    /// Its content or mode changed.
    Modified,
    /// It moved, maybe with changes.
    Renamed,
    /// It was copied, maybe with changes.
    Copied,
    /// It became another kind of thing, such as a file a link.
    TypeChanged,
}

/// What a line of a hunk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// In both.
    Context,
    /// Only in the new.
    Added,
    /// Only in the old.
    Deleted,
}

/// A line of a hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// What it is.
    pub kind: LineKind,
    /// Its number in the old file, if it is there.
    pub old: Option<u32>,
    /// Its number in the new file, if it is there.
    pub new: Option<u32>,
    /// The line, without its end.
    pub text: String,
}

/// A part of a file that changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// Its header, `@@ -1,3 +1,4 @@` and what Git names as its context.
    pub header: String,
    /// Its lines.
    pub lines: Vec<Line>,
}

/// A file that changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    /// How.
    pub change: Change,
    /// Its path before, if it was there.
    pub old_path: Option<String>,
    /// Its path after, if it is still there.
    pub new_path: Option<String>,
    /// Whether Git takes it as binary: then there are no hunks.
    pub binary: bool,
    /// What changed.
    pub hunks: Vec<Hunk>,
}

/// What changed between two commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// Every file, in Git's order.
    pub files: Vec<FileDiff>,
    /// Whether it was too large and ends early ([`DIFF_MAX`]).
    pub truncated: bool,
}

/// `git` in a repository, without the configuration of the system or the user, paths not quoted.
fn git(path: &Path) -> Command {
    let mut command = std_git();
    command.arg("--git-dir").arg(path).args(["-c", "core.quotePath=false"]);
    Command::from(command)
}

async fn run(mut command: Command) -> Result<Vec<u8>, GitError> {
    let output = command.stdin(Stdio::null()).output().await?;
    match output.status.success() {
        true => Ok(output.stdout),
        false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

/// At most the first `max` bytes a command writes, and whether there were more.
async fn first(mut command: Command, max: usize) -> Result<(Vec<u8>, bool), GitError> {
    let mut child =
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
    let mut bytes = Vec::new();
    child.stdout.take().expect("a pipe").take(max as u64 + 1).read_to_end(&mut bytes).await?;
    let cut = bytes.len() > max;
    if cut {
        let _ = child.kill().await;
        bytes.truncate(max);
    } else if !child.wait().await?.success() {
        return Err(GitError::Git("git did not finish".into()));
    }
    Ok((bytes, cut))
}

/// Refuses a commit or tree with more than [`TREE_MAX`] files and folders. A few folders that hold each other many times
/// over are millions of files in a repository of some kilobytes, and other commands of git keep all of them in memory;
/// this one does not.
async fn bounded(repository: &Path, tree: &str) -> Result<(), GitError> {
    let mut list = git(repository);
    list.args(["ls-tree", "-r", "-t", "--format=", "--end-of-options", tree]);
    // A line, empty, for each.
    match first(list, TREE_MAX).await? {
        (_, true) => Err(GitError::TooMany(TREE_MAX)),
        (_, false) => Ok(()),
    }
}

fn text(bytes: Vec<u8>) -> Result<String, GitError> {
    String::from_utf8(bytes).map_err(|_| GitError::Invalid("git answered with text that is not UTF-8"))
}

/// A full object id: 40 (SHA-1) or 64 (SHA-256) lowercase hexadecimal digits.
pub fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The beginning of an object id, long enough to be meant as one: 7 to 63 lowercase hexadecimal digits.
pub fn is_short_id(text: &str) -> bool {
    (7..64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `text` may name a branch or a tag here: what `git check-ref-format` allows, and no more than plain
/// characters, so that it never reaches git as an option or Git's revision syntax.
fn is_ref_name(text: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+');
    !text.is_empty()
        && text.len() <= 255
        && text.chars().all(plain)
        && !text.starts_with(['-', '/', '.'])
        && !text.ends_with(['/', '.'])
        && !text.contains("..")
        && !text.contains("//")
        && !text.ends_with(".lock")
        && !text.split('/').any(|part| part.starts_with('.') || part.ends_with(".lock"))
}

/// A path in a tree: plain parts separated by `/`, without `.`, `..` or an empty part; `""` is the root.
pub fn tree_path(text: &str) -> Result<&str, GitError> {
    let text = text.trim_matches('/');
    let bad = |part: &str| part.is_empty() || part == "." || part == ".." || part.contains(['\0', '\n']);
    if text.len() > 4096 || (!text.is_empty() && text.split('/').any(bad)) {
        return Err(GitError::Invalid("not a path in a repository"));
    }
    Ok(text)
}

impl Repositories {
    /// The branches and tags of a repository.
    pub async fn references(&self, repo: &Repo) -> Result<References, GitError> {
        let path = self.find(repo)?;
        let mut list = git(&path);
        list.args([
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(*objectname)",
            "refs/heads/",
            "refs/tags/",
        ]);
        let list = text(run(list).await?)?;
        let (mut branches, mut tags) = (Vec::new(), Vec::new());
        for line in list.lines() {
            let mut parts = line.split('\0');
            let (Some(name), Some(object), peeled) = (parts.next(), parts.next(), parts.next()) else { continue };
            let commit = peeled.filter(|p| !p.is_empty()).unwrap_or(object).to_owned();
            if let Some(name) = name.strip_prefix("refs/heads/") {
                branches.push(Reference { name: name.to_owned(), commit });
            } else if let Some(name) = name.strip_prefix("refs/tags/") {
                tags.push(Reference { name: name.to_owned(), commit });
            }
        }
        let mut head = git(&path);
        head.args(["symbolic-ref", "--quiet", "HEAD"]);
        let head = run(head).await.ok().and_then(|bytes| text(bytes).ok());
        let default = head
            .and_then(|head| head.trim().strip_prefix("refs/heads/").map(str::to_owned))
            .filter(|name| branches.iter().any(|branch| &branch.name == name));
        Ok(References { default, branches, tags })
    }

    /// The commit a revision names: a full object id of a commit, or else a branch, then a tag. What looks like an id is
    /// never taken for a branch or tag of that name: who follows a link to a commit must see that commit. `None` if there
    /// is no such thing – or it is no revision this allows.
    pub async fn resolve(&self, repo: &Repo, revision: &str) -> Result<Option<String>, GitError> {
        let path = self.find(repo)?;
        let mut candidates = Vec::new();
        if is_object_id(revision) {
            candidates.push(format!("{revision}^{{commit}}"));
        } else if is_ref_name(revision) {
            candidates.push(format!("refs/heads/{revision}^{{commit}}"));
            candidates.push(format!("refs/tags/{revision}^{{commit}}"));
        }
        for candidate in candidates {
            let mut parse = git(&path);
            parse.args(["rev-parse", "--verify", "--quiet", "--end-of-options", &candidate]);
            let output = parse.stdin(Stdio::null()).output().await?;
            if output.status.success() {
                return Ok(Some(text(output.stdout)?.trim().to_owned()));
            }
        }
        Ok(None)
    }

    /// The commits whose ids begin with `short` ([`is_short_id`]); never what a branch or a tag of that name is at.
    pub async fn commits_called(&self, repo: &Repo, short: &str) -> Result<Vec<String>, GitError> {
        let path = self.find(repo)?;
        if !is_short_id(short) {
            return Ok(Vec::new());
        }
        let mut parse = git(&path);
        parse.arg("rev-parse").arg(format!("--disambiguate={short}"));
        let mut commits = Vec::new();
        for id in text(run(parse).await?)?.lines() {
            let mut kind = git(&path);
            kind.args(["cat-file", "-t", id]);
            if run(kind).await? == b"commit\n" {
                commits.push(id.to_owned());
            }
        }
        Ok(commits)
    }

    /// The commit a branch stands at, if there is such a branch.
    pub async fn branch(&self, repo: &Repo, name: &str) -> Result<Option<String>, GitError> {
        let path = self.find(repo)?;
        if !is_ref_name(name) {
            return Ok(None);
        }
        let mut parse = git(&path);
        parse.args(["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("refs/heads/{name}^{{commit}}")]);
        let output = parse.stdin(Stdio::null()).output().await?;
        match output.status.success() {
            true => Ok(Some(text(output.stdout)?.trim().to_owned())),
            false => Ok(None),
        }
    }

    /// What `path` is at `commit` (a full object id, from [`Repositories::resolve`]): a folder or a file. `None` if
    /// there is nothing at that path.
    pub async fn content(&self, repo: &Repo, commit: &str, path: &str) -> Result<Option<Content>, GitError> {
        let repository = self.find(repo)?;
        let commit = object(commit)?;
        let path = tree_path(path)?;
        let Some((kind, id, size)) = object_info(&repository, commit, path).await? else { return Ok(None) };
        match kind.as_str() {
            "tree" => {
                let mut list = git(&repository);
                list.args(["ls-tree", "-z", "--long", "--end-of-options", &id]);
                let list = text(run(list).await?)?;
                let mut entries = Vec::new();
                for entry in list.split('\0').filter(|e| !e.is_empty()) {
                    // `<mode> <type> <object> <size>\t<name>`, the size `-` for what is not a blob.
                    let Some((head, name)) = entry.split_once('\t') else { continue };
                    let mut parts = head.split_whitespace();
                    let (Some(mode), Some(_), Some(id), Some(size)) =
                        (parts.next(), parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    let Some(kind) = Kind::from_mode(mode) else { continue };
                    entries.push(Entry { name: name.to_owned(), kind, id: id.to_owned(), size: size.parse().ok() });
                }
                entries.sort_by(|a, b| (a.kind != Kind::Tree, &a.name).cmp(&(b.kind != Kind::Tree, &b.name)));
                Ok(Some(Content::Tree(entries)))
            }
            "blob" => {
                let content = match size <= SHOW_MAX {
                    true => {
                        let mut read = git(&repository);
                        read.args(["cat-file", "blob", &id]);
                        Some(run(read).await?)
                    }
                    false => None,
                };
                Ok(Some(Content::Blob(Blob { id, size, content })))
            }
            _ => Ok(None),
        }
    }

    /// A file at `commit` as it comes, to be downloaded, and its size. `None` if there is no file at that path.
    pub async fn raw(&self, repo: &Repo, commit: &str, path: &str) -> Result<Option<(u64, Output)>, GitError> {
        let repository = self.find(repo)?;
        let commit = object(commit)?;
        let path = tree_path(path)?;
        let Some((kind, id, size)) = object_info(&repository, commit, path).await? else { return Ok(None) };
        if kind != "blob" {
            return Ok(None);
        }
        let mut read = git(&repository);
        let child = read
            .args(["cat-file", "blob", &id])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Some((size, Output::of(child, None))))
    }

    /// The files at `commit` as a `.tar.gz`, as it comes, each below the folder `folder` – a plain name. Git leaves out
    /// what the commit's `.gitattributes` mark `export-ignore`.
    pub async fn archive(&self, repo: &Repo, commit: &str, folder: &str) -> Result<Output, GitError> {
        let repository = self.find(repo)?;
        let commit = object(commit)?;
        if !is_ref_name(folder) || folder.contains('/') {
            return Err(GitError::Invalid("not the name of a folder"));
        }
        let place = self.archives.clone().try_acquire_owned().map_err(|_| GitError::Busy)?;
        bounded(&repository, commit).await?;
        let mut archive = git(&repository);
        let child = archive
            .args(["archive", "--format=tar.gz", &format!("--prefix={folder}/"), commit])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Output::of(child, Some(place)))
    }

    /// The history from `commit`, newest first: `limit` commits (at most [`PAGE_MAX`]) after skipping `skip`; only
    /// those that changed `path`, if it is not the root.
    pub async fn commits(
        &self,
        repo: &Repo,
        commit: &str,
        path: &str,
        skip: usize,
        limit: usize,
    ) -> Result<Vec<Commit>, GitError> {
        let repository = self.find(repo)?;
        let commit = object(commit)?;
        let path = tree_path(path)?;
        let mut log = git(&repository);
        log.args(["log", "-z", FORMAT])
            .arg(format!("--skip={skip}"))
            .arg(format!("--max-count={}", limit.min(PAGE_MAX)))
            .args(["--end-of-options", commit, "--"]);
        if !path.is_empty() {
            log.arg(format!(":(literal){path}"));
        }
        let log = text(run(log).await?)?;
        log.split('\0').filter(|c| !c.is_empty()).map(parse_commit).collect()
    }

    /// The commits of `head` that `exclude` does not have, newest first, at most `limit` (and [`PAGE_MAX`]).
    pub(crate) async fn commits_excluding(
        &self,
        repo: &Repo,
        head: &str,
        exclude: &str,
        limit: usize,
    ) -> Result<Vec<Commit>, GitError> {
        let repository = self.find(repo)?;
        let (head, exclude) = (object(head)?, object(exclude)?);
        let mut log = git(&repository);
        log.args(["log", "-z", FORMAT]).arg(format!("--max-count={}", limit.min(PAGE_MAX))).args([
            "--end-of-options",
            head,
            &format!("^{exclude}"),
            "--",
        ]);
        let log = text(run(log).await?)?;
        log.split('\0').filter(|c| !c.is_empty()).map(parse_commit).collect()
    }

    /// One commit, if the repository has it.
    pub async fn commit(&self, repo: &Repo, id: &str) -> Result<Option<Commit>, GitError> {
        let repository = self.find(repo)?;
        let id = object(id)?;
        let mut show = git(&repository);
        show.args(["log", "-z", "--no-walk", FORMAT, "--end-of-options", &format!("{id}^{{commit}}"), "--"]);
        let output = show.stdin(Stdio::null()).output().await?;
        if !output.status.success() {
            return Ok(None);
        }
        let log = text(output.stdout)?;
        log.split('\0').find(|c| !c.is_empty()).map(parse_commit).transpose()
    }

    /// What changed from `from` to `to` (full object ids of commits); from nothing, if `from` is none – a first
    /// commit. Renames are found; the patch is cut off at [`DIFF_MAX`].
    pub async fn diff(&self, repo: &Repo, from: Option<&str>, to: &str) -> Result<Diff, GitError> {
        let repository = self.find(repo)?;
        let to = object(to)?;
        let from = match from {
            Some(from) => object(from)?.to_owned(),
            None => empty_tree(&repository).await?,
        };
        bounded(&repository, &from).await?;
        bounded(&repository, to).await?;
        // The list of files with their exact paths, then the patch, in the same order.
        let mut raw = git(&repository);
        raw.args(["diff-tree", "-r", "-z", "-M", "--no-commit-id", "--raw", "--end-of-options", &from, to]);
        let (raw, cut) = first(raw, LIST_MAX).await?;
        let mut files = parse_raw(&text(raw)?, cut)?;
        let mut patch = git(&repository);
        patch.args(["diff-tree", "-r", "-M", "--no-commit-id", "--patch", "--no-color", "--no-ext-diff"]).args([
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--end-of-options",
            &from,
            to,
        ]);
        let (bytes, truncated) = first(patch, DIFF_MAX).await?;
        let patch = String::from_utf8_lossy(&bytes);
        let mut sections = split_patch(&patch);
        if truncated {
            sections.pop(); // the last one may be cut off
        }
        let mut sections = sections.into_iter();
        let mut shown = 0;
        for file in &mut files {
            // A type change is two sections of the patch: the old thing deleted, the new one added.
            let parts = if file.change == Change::TypeChanged { 2 } else { 1 };
            let parts: Vec<&str> = sections.by_ref().take(parts).collect();
            if parts.is_empty() {
                break;
            }
            for part in parts {
                parse_section(file, part);
            }
            shown += 1;
        }
        if truncated {
            files.truncate(shown);
        }
        Ok(Diff { files, truncated: truncated || cut })
    }
}

const FORMAT: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%cn%x1f%ce%x1f%ct%x1f%B";

fn object(id: &str) -> Result<&str, GitError> {
    match is_object_id(id) {
        true => Ok(id),
        false => Err(GitError::Invalid("not an object id")),
    }
}

/// The type, object and size of `<commit>:<path>`, if there is something at that path.
async fn object_info(repository: &Path, commit: &str, path: &str) -> Result<Option<(String, String, u64)>, GitError> {
    let mut check = git(repository);
    let mut child = check
        .args(["cat-file", "--batch-check=%(objecttype) %(objectname) %(objectsize)"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("a pipe");
    stdin.write_all(format!("{commit}^{{tree}}{}{path}\n", if path.is_empty() { "" } else { ":" }).as_bytes()).await?;
    // `<tree>:<path>` of the commit's tree; the root is the tree itself.
    drop(stdin);
    let output = child.wait_with_output().await?;
    if !output.status.success() {
        return Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
    }
    let answer = text(output.stdout)?;
    let mut parts = answer.split_whitespace();
    match (parts.next(), parts.next(), parts.next().and_then(|s| s.parse().ok())) {
        (Some(kind), Some(id), Some(size)) if is_object_id(id) => Ok(Some((kind.to_owned(), id.to_owned(), size))),
        _ => Ok(None),
    }
}

/// The empty tree in the repository's object format.
async fn empty_tree(repository: &Path) -> Result<String, GitError> {
    let mut hash = git(repository);
    hash.args(["hash-object", "-t", "tree", "--stdin"]);
    Ok(text(run(hash).await?)?.trim().to_owned())
}

fn signature(name: &str, email: &str, time: &str) -> Signature {
    Signature { name: name.to_owned(), email: email.to_owned(), time: time.parse().unwrap_or(0) }
}

fn parse_commit(record: &str) -> Result<Commit, GitError> {
    let fields: Vec<&str> = record.splitn(9, '\x1f').collect();
    let [id, parents, an, ae, at, cn, ce, ct, message] = fields[..] else {
        return Err(GitError::Invalid("git answered with a commit it did not describe"));
    };
    let message = message.trim_end();
    let (summary, body) = message.split_once('\n').unwrap_or((message, ""));
    Ok(Commit {
        id: id.trim_start_matches('\n').to_owned(),
        parents: parents.split_whitespace().map(str::to_owned).collect(),
        author: signature(an, ae, at),
        committer: signature(cn, ce, ct),
        summary: summary.to_owned(),
        body: body.trim().to_owned(),
    })
}

/// `diff-tree --raw -z`: `:<modes> <objects> <status>\0<path>\0[<path>\0]` for each file.
/// The files `git diff-tree --raw -z` names; without the last one if the list was `cut` off.
fn parse_raw(raw: &str, cut: bool) -> Result<Vec<FileDiff>, GitError> {
    let mut files = Vec::new();
    let whole = if cut { raw.rsplit_once('\0').map_or("", |(whole, _)| whole) } else { raw };
    let mut parts = whole.split('\0');
    while let Some(head) = parts.next() {
        if head.is_empty() {
            continue;
        }
        let status = head.rsplit(' ').next().unwrap_or_default();
        let change = match status.chars().next() {
            Some('A') => Change::Added,
            Some('D') => Change::Deleted,
            Some('M') => Change::Modified,
            Some('R') => Change::Renamed,
            Some('C') => Change::Copied,
            Some('T') => Change::TypeChanged,
            _ => return Err(GitError::Invalid("git answered with a change it did not describe")),
        };
        let Some(first) = parts.next().map(str::to_owned) else {
            return if cut { Ok(files) } else { Err(GitError::Invalid("a change without a path")) };
        };
        let (old_path, new_path) = match change {
            Change::Renamed | Change::Copied => {
                let Some(second) = parts.next() else {
                    return if cut { Ok(files) } else { Err(GitError::Invalid("a rename without its new path")) };
                };
                (Some(first), Some(second.to_owned()))
            }
            Change::Added => (None, Some(first)),
            Change::Deleted => (Some(first), None),
            Change::Modified | Change::TypeChanged => (Some(first.clone()), Some(first)),
        };
        files.push(FileDiff { change, old_path, new_path, binary: false, hunks: Vec::new() });
    }
    Ok(files)
}

/// The patch split at each `diff --git`.
fn split_patch(patch: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    let mut offset = 0;
    for line in patch.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            starts.push(offset);
        }
        offset += line.len();
    }
    let mut sections = Vec::with_capacity(starts.len());
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(patch.len());
        sections.push(&patch[*start..end]);
    }
    sections
}

/// Adds the hunks of a section of the patch to `file`.
fn parse_section(file: &mut FileDiff, section: &str) {
    let (hunks, binary) = (&mut file.hunks, &mut file.binary);
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    for line in section.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            (old, new) = hunk_starts(header);
            in_hunk = true;
            hunks.push(Hunk { header: line.to_owned(), lines: Vec::new() });
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        let hunk = match hunks.last_mut() {
            Some(hunk) if in_hunk => hunk,
            _ => {
                if line.starts_with("Binary files ") || line == "GIT binary patch" {
                    *binary = true;
                }
                continue;
            }
        };
        let (kind, text) = match line.as_bytes().first() {
            Some(b'+') => (LineKind::Added, &line[1..]),
            Some(b'-') => (LineKind::Deleted, &line[1..]),
            Some(b' ') => (LineKind::Context, &line[1..]),
            Some(b'\\') => continue, // "\ No newline at end of file"
            _ => (LineKind::Context, line),
        };
        let (old_number, new_number) = match kind {
            LineKind::Added => (None, Some(new)),
            LineKind::Deleted => (Some(old), None),
            LineKind::Context => (Some(old), Some(new)),
        };
        match kind {
            LineKind::Added => new += 1,
            LineKind::Deleted => old += 1,
            LineKind::Context => (old, new) = (old + 1, new + 1),
        }
        hunk.lines.push(Line { kind, old: old_number, new: new_number, text: text.to_owned() });
    }
}

/// The first lines of a hunk, from `-<old>[,<n>] +<new>[,<n>] @@…`.
fn hunk_starts(header: &str) -> (u32, u32) {
    let mut parts = header.split_whitespace();
    let number = |part: Option<&str>, sign: char| {
        part.and_then(|p| p.strip_prefix(sign))
            .and_then(|p| p.split(',').next())
            .and_then(|p| p.parse().ok())
            .unwrap_or(0)
    };
    (number(parts.next(), '-'), number(parts.next(), '+'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::scratch;

    /// Runs git in `dir` without the user's configuration; its output.
    fn sh(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.org", "-c", "commit.gpgSign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn only_plain_revisions_and_paths_are_taken() {
        for good in ["main", "feature/x", "v1.0", "release-2026_12+1"] {
            assert!(is_ref_name(good), "{good}");
        }
        for bad in ["", "-x", "HEAD~1", "main@{1}", ":/fix", "a..b", ".hidden", "a/.b", "x.lock", "a//b", "/a", "a b"] {
            assert!(!is_ref_name(bad), "{bad}");
        }
        assert_eq!(tree_path("/src/main.rs/").unwrap(), "src/main.rs");
        assert_eq!(tree_path("").unwrap(), "");
        for bad in ["../x", "a/../b", "a/./b", "a//b"] {
            assert!(tree_path(bad).is_err(), "{bad}");
        }
        assert_eq!(hunk_starts("-1,3 +2 @@ fn x"), (1, 2));
        // A list cut off anywhere is that of the files before.
        let list = ":100644 100644 a b M\0one\0:100644 100644 a b R100\0two\0three\0:100644 100644 a b M\0four\0";
        assert_eq!(parse_raw(list, false).unwrap().len(), 3);
        for end in 0..list.len() {
            assert!(parse_raw(&list[..end], true).unwrap().len() < 3, "{end}");
        }
    }

    #[tokio::test]
    async fn a_repository_is_read() {
        let folder = scratch();
        let repositories = Repositories::open(folder.join("repos")).unwrap();
        let repo = Repo::new("ada", "notes").unwrap();
        repositories.create(&repo).await.unwrap();
        let empty = repositories.references(&repo).await.unwrap();
        assert_eq!(empty, References { default: None, branches: vec![], tags: vec![] });
        assert_eq!(repositories.resolve(&repo, "main").await.unwrap(), None);

        let work = folder.join("work");
        std::fs::create_dir_all(work.join("src")).unwrap();
        sh(&work, &["init", "--quiet", "--object-format=sha256", "--initial-branch=main"]);
        std::fs::write(work.join("README.md"), "# Notes\n\nOne\nTwo\nThree\n").unwrap();
        std::fs::write(work.join("src/old.txt"), "moved\nalong\n").unwrap();
        std::fs::write(work.join("gone.txt"), "bye\n").unwrap();
        sh(&work, &["add", "."]);
        sh(&work, &["commit", "--quiet", "-m", "First\n\nThe beginning."]);
        let first = sh(&work, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("README.md"), "# Notes\n\nOne\n2\nThree\n").unwrap();
        sh(&work, &["mv", "src/old.txt", "src/new.txt"]);
        sh(&work, &["rm", "--quiet", "gone.txt"]);
        std::fs::write(work.join("image.bin"), [0u8, 1, 2, 0, 255]).unwrap();
        sh(&work, &["add", "."]);
        sh(&work, &["commit", "--quiet", "-m", "Second"]);
        let second = sh(&work, &["rev-parse", "HEAD"]);
        sh(&work, &["tag", "-a", "v1", "-m", "One"]);
        let remote = repositories.path(&repo);
        sh(&work, &["push", "--quiet", remote.to_str().unwrap(), "main", "v1"]);

        let mut archive = repositories.archive(&repo, &second, "notes-v1").await.unwrap();
        let mut bytes = Vec::new();
        archive.read_to_end(&mut bytes).await.unwrap();
        std::fs::write(folder.join("v1.tar.gz"), bytes).unwrap();
        let listed =
            std::process::Command::new("tar").args(["-tzf", "v1.tar.gz"]).current_dir(&folder).output().unwrap();
        let listed = String::from_utf8(listed.stdout).unwrap();
        let mut files: Vec<&str> = listed.lines().filter(|l| !l.ends_with('/')).collect();
        files.sort_unstable();
        assert_eq!(files, ["notes-v1/README.md", "notes-v1/image.bin", "notes-v1/src/new.txt"]);
        for bad in ["--output=x", "a/b", "..", ""] {
            assert!(repositories.archive(&repo, &second, bad).await.is_err(), "{bad}");
        }
        assert!(repositories.archive(&repo, "main", "notes").await.is_err(), "only a commit's id");

        let refs = repositories.references(&repo).await.unwrap();
        assert_eq!(refs.default.as_deref(), Some("main"));
        assert_eq!(refs.branches, vec![Reference { name: "main".into(), commit: second.clone() }]);
        assert_eq!(refs.tags, vec![Reference { name: "v1".into(), commit: second.clone() }]);
        assert_eq!(repositories.resolve(&repo, "main").await.unwrap(), Some(second.clone()));
        assert_eq!(repositories.resolve(&repo, "v1").await.unwrap(), Some(second.clone()));
        assert_eq!(repositories.resolve(&repo, &first).await.unwrap(), Some(first.clone()));
        assert_eq!(repositories.resolve(&repo, "HEAD~1").await.unwrap(), None);
        assert_eq!(repositories.resolve(&repo, &"0".repeat(64)).await.unwrap(), None);

        let Some(Content::Tree(root)) = repositories.content(&repo, &second, "").await.unwrap() else { panic!() };
        let names: Vec<_> = root.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        assert_eq!(names, [("src", Kind::Tree), ("README.md", Kind::File), ("image.bin", Kind::File)]);
        assert_eq!(root[2].size, Some(5));
        let Some(Content::Blob(readme)) = repositories.content(&repo, &second, "README.md").await.unwrap() else {
            panic!()
        };
        assert_eq!(readme.content.as_deref(), Some(&b"# Notes\n\nOne\n2\nThree\n"[..]));
        assert!(matches!(repositories.content(&repo, &second, "src").await.unwrap(), Some(Content::Tree(_))));
        assert_eq!(repositories.content(&repo, &second, "gone.txt").await.unwrap(), None);
        assert!(repositories.content(&repo, &second, "../x").await.is_err());
        let (size, mut raw) = repositories.raw(&repo, &first, "gone.txt").await.unwrap().unwrap();
        let mut bytes = Vec::new();
        raw.read_to_end(&mut bytes).await.unwrap();
        assert_eq!((size, &bytes[..]), (4, &b"bye\n"[..]));
        assert!(repositories.raw(&repo, &first, "src").await.unwrap().is_none());

        // A branch or tag named like a commit does not stand in for it.
        sh(&work, &["push", "--quiet", remote.to_str().unwrap(), &format!("{second}:refs/heads/{first}")]);
        sh(&work, &["push", "--quiet", remote.to_str().unwrap(), &format!("{second}:refs/tags/{first}")]);
        assert_eq!(repositories.resolve(&repo, &first).await.unwrap(), Some(first.clone()));
        let made_up = "1".repeat(64);
        sh(&work, &["push", "--quiet", remote.to_str().unwrap(), &format!("{second}:refs/heads/{made_up}")]);
        assert_eq!(repositories.resolve(&repo, &made_up).await.unwrap(), None);

        // Ten folders of ten folders of … : a million files in seven objects.
        let mut tree = sh(&work, &["rev-parse", "HEAD:README.md"]);
        for level in 0..6 {
            let kind = if level == 0 { "100644 blob" } else { "040000 tree" };
            let entries: String = (0..10).map(|n| format!("{kind} {tree}\t{n}\n")).collect();
            std::fs::write(folder.join("tree"), entries).unwrap();
            tree = sh(&work, &["-c", &format!("alias.t=!git mktree < '{}'", folder.join("tree").display()), "t"]);
        }
        let bomb = sh(&work, &["commit-tree", "-m", "Many", "-p", &second, &tree]);
        sh(&work, &["push", "--quiet", remote.to_str().unwrap(), &format!("{bomb}:refs/heads/bomb")]);
        assert!(matches!(repositories.archive(&repo, &bomb, "x").await, Err(GitError::TooMany(_))));
        assert!(matches!(repositories.diff(&repo, Some(&second), &bomb).await, Err(GitError::TooMany(_))));

        // Only so many archives at once, as long as no one reads them.
        let mut noise = 1u32;
        let large: Vec<u8> = std::iter::repeat_with(|| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        })
        .take(1 << 20)
        .collect();
        std::fs::write(work.join("large.bin"), large).unwrap();
        sh(&work, &["add", "."]);
        sh(&work, &["commit", "--quiet", "-m", "Large"]);
        let large = sh(&work, &["rev-parse", "HEAD"]);
        sh(&work, &["push", "--quiet", remote.to_str().unwrap(), "HEAD:refs/heads/large"]);
        let mut open = Vec::new();
        for _ in 0..crate::ARCHIVES {
            open.push(repositories.archive(&repo, &large, "x").await.unwrap());
        }
        assert!(matches!(repositories.archive(&repo, &large, "x").await, Err(GitError::Busy)));

        let history = repositories.commits(&repo, &second, "", 0, 10).await.unwrap();
        assert_eq!(history.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [second.as_str(), first.as_str()]);
        assert_eq!(history[1].summary, "First");
        assert_eq!(history[1].body, "The beginning.");
        assert_eq!(history[0].parents, [first.as_str()]);
        assert_eq!(history[0].author.email, "ada@example.org");
        assert!(history[0].author.time > 1_700_000_000);
        let gone = repositories.commits(&repo, &second, "gone.txt", 0, 10).await.unwrap();
        assert_eq!(gone.len(), 2);
        let readme = repositories.commits(&repo, &second, "README.md", 1, 10).await.unwrap();
        assert_eq!(readme.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [first.as_str()]);
        assert_eq!(repositories.commit(&repo, &first).await.unwrap().unwrap().summary, "First");
        assert_eq!(repositories.commit(&repo, &"0".repeat(64)).await.unwrap(), None);

        let diff = repositories.diff(&repo, Some(&first), &second).await.unwrap();
        assert!(!diff.truncated);
        let changes: Vec<_> =
            diff.files.iter().map(|f| (f.change, f.old_path.as_deref(), f.new_path.as_deref(), f.binary)).collect();
        assert_eq!(
            changes,
            [
                (Change::Modified, Some("README.md"), Some("README.md"), false),
                (Change::Deleted, Some("gone.txt"), None, false),
                (Change::Added, None, Some("image.bin"), true),
                (Change::Renamed, Some("src/old.txt"), Some("src/new.txt"), false),
            ]
        );
        let lines = &diff.files[0].hunks[0].lines;
        let changed: Vec<_> =
            lines.iter().filter(|l| l.kind != LineKind::Context).map(|l| (l.kind, l.old, l.new, &l.text[..])).collect();
        assert_eq!(changed, [(LineKind::Deleted, Some(4), None, "Two"), (LineKind::Added, None, Some(4), "2")]);
        assert!(diff.files[3].hunks.is_empty());
        let root = repositories.diff(&repo, None, &first).await.unwrap();
        assert_eq!(root.files.len(), 3);
        assert!(root.files.iter().all(|f| f.change == Change::Added && f.hunks.len() == 1));
    }
}
