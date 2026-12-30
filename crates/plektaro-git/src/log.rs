// SPDX-License-Identifier: AGPL-3.0-or-later
//! The log of a work in Git (RFC 0001, 6.1): the ref `refs/plektaro/log`, a chain of commits that only ever add files
//! `events/<xx>/<id>.json`. Read, checked for files that were changed or removed, and added to – with the `git`
//! program, in any repository (bare or not).

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use crate::GitError;

/// The ref that holds a work's log.
pub const LOG_REF: &str = "refs/plektaro/log";
/// Where the commits of squashed proposals stay: `refs/plektaro/merged/<commit>`, at the commit of its name.
pub const MERGED_REFS: &str = "refs/plektaro/merged/";

fn git(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args(crate::DURABLE)
        .arg("-C")
        .arg(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE");
    command
}

fn run(mut command: Command, input: Option<&[u8]>) -> Result<Vec<u8>, GitError> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdin = child.stdin.take();
    // Written while the answer is read: git answers as it goes, and with a long log both pipes would be full, each side
    // waiting for the other.
    let output = std::thread::scope(|scope| {
        let writing = scope.spawn(move || match (stdin, input) {
            (Some(mut stdin), Some(input)) => stdin.write_all(input),
            _ => Ok(()),
        });
        let output = child.wait_with_output()?;
        let written = writing.join().unwrap_or_else(|_| Err(std::io::Error::other("the writer failed")));
        // What git itself says about a failure tells more than the pipe it closed.
        if output.status.success() {
            written?;
        }
        Ok::<_, std::io::Error>(output)
    })?;
    match output.status.success() {
        true => Ok(output.stdout),
        false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

/// The commit `refs/plektaro/log` points at, if the repository has the ref.
pub fn log_head(repo: &Path) -> Result<Option<String>, GitError> {
    let mut command = git(repo);
    command.args(["rev-parse", "--verify", "--quiet", &format!("{LOG_REF}^{{commit}}")]);
    let output = command.output()?;
    match output.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())),
        Some(1) => Ok(None),
        _ => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

/// Every file of the log at its head: path and content. Empty without the ref.
pub fn log_files(repo: &Path) -> Result<Vec<(String, Vec<u8>)>, GitError> {
    match log_head(repo)? {
        Some(head) => log_files_at(repo, &head),
        None => Ok(Vec::new()),
    }
}

/// Every file of the log at a commit of it – such as one a push brings, before the ref moves.
pub fn log_files_at(repo: &Path, commit: &str) -> Result<Vec<(String, Vec<u8>)>, GitError> {
    let commit = object_id(commit)?;
    let mut list = git(repo);
    list.args(["ls-tree", "-r", "-z", "--format=%(objecttype) %(objectname) %(path)", commit]);
    let list = run(list, None)?;
    let mut entries = Vec::new();
    for entry in list.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = String::from_utf8(entry.to_vec()).map_err(|_| GitError::Invalid("a path that is not UTF-8"))?;
        let mut parts = entry.splitn(3, ' ');
        let (kind, object, path) = (parts.next(), parts.next(), parts.next());
        match (kind, object, path) {
            (Some("blob"), Some(object), Some(path)) => entries.push((object.to_owned(), path.to_owned())),
            _ => return Err(GitError::Invalid("the log holds something other than files")),
        }
    }
    // One `cat-file --batch` for every blob: `<id> blob <size>\n<content>\n` each.
    let mut batch = git(repo);
    batch.args(["cat-file", "--batch"]);
    let request: String = entries.iter().map(|(object, _)| format!("{object}\n")).collect();
    let output = run(batch, Some(request.as_bytes()))?;
    let mut rest = &output[..];
    let mut files = Vec::with_capacity(entries.len());
    for (_, path) in entries {
        let newline = rest.iter().position(|b| *b == b'\n').ok_or(GitError::Invalid("git's answer ended early"))?;
        let header = std::str::from_utf8(&rest[..newline]).map_err(|_| GitError::Invalid("git's answer"))?;
        let size: usize =
            header.rsplit(' ').next().and_then(|s| s.parse().ok()).ok_or(GitError::Invalid("git's answer"))?;
        let start = newline + 1;
        let content = rest.get(start..start + size).ok_or(GitError::Invalid("git's answer ended early"))?;
        files.push((path, content.to_vec()));
        rest = &rest[(start + size + 1).min(rest.len())..];
    }
    Ok(files)
}

/// The paths that a commit of the log changed, removed or renamed – each against every parent, so a merge that drops
/// a file of either side is caught. Empty if the log only ever added files.
pub fn log_rewrites(repo: &Path) -> Result<Vec<String>, GitError> {
    match log_head(repo)? {
        Some(head) => log_rewrites_since(repo, &head, None),
        None => Ok(Vec::new()),
    }
}

/// The paths that the commits of the log up to `tip`, but not those up to `since`, changed or removed.
pub fn log_rewrites_since(repo: &Path, tip: &str, since: Option<&str>) -> Result<Vec<String>, GitError> {
    let mut command = git(repo);
    command.args(["log", "-m", "--no-renames", "--format=", "--name-only", "--diff-filter=DMT", object_id(tip)?]);
    if let Some(since) = since {
        command.arg(format!("^{}", object_id(since)?));
    }
    command.arg("--");
    let output = run(command, None)?;
    let mut paths: Vec<String> =
        String::from_utf8_lossy(&output).lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Keeps other writers of this repository's log waiting until it is dropped – on this machine, and on a volume whose
/// file system knows locks. Without it they would sign again and again on top of each other's events
/// ([`append_log`] refuses what was signed on an older log).
pub fn lock_log(repo: &Path) -> Result<std::fs::File, GitError> {
    let file = git_dir(repo)?.join("plektaro-log.lock");
    let held = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(file)?;
    held.lock()?;
    Ok(held)
}

/// Adds files to the log as one new commit on `refs/plektaro/log`, unless they are all there already. Files that are
/// there are left as they are. The new head, if there is one.
///
/// `head` is the log's head the files were made on top of (none: there was no log). If the log has moved since, nothing
/// is added: an event signed on top of an older log may share its place in its device's chain with one that came
/// meanwhile, which would break the chain for good. The caller reads the log again and signs anew.
pub fn append_log(
    repo: &Path,
    head: Option<&str>,
    files: &[(String, Vec<u8>)],
    message: &str,
) -> Result<Option<String>, GitError> {
    if log_head(repo)?.as_deref() != head {
        return Err(GitError::Git("the log has moved meanwhile".into()));
    }
    let known = match head {
        Some(head) => tree_paths(repo, head)?,
        None => Default::default(),
    };
    let new: Vec<&(String, Vec<u8>)> = files.iter().filter(|(path, _)| !known.contains(path)).collect();
    if new.is_empty() {
        return Ok(None);
    }
    let parents: Vec<&str> = head.into_iter().collect();
    commit_log(repo, head, &new, &parents, message).map(Some)
}

/// Sets this copy's log back from `from` to `to`, a commit before it – to drop an event that no other copy has seen.
pub fn set_log_back(repo: &Path, from: &str, to: &str) -> Result<(), GitError> {
    if !is_ancestor(repo, to, from)? {
        return Err(GitError::Invalid("not an earlier commit of the log"));
    }
    move_log(repo, Some(object_id(from)?), object_id(to)?)
}

/// What merging another copy of the log into `refs/plektaro/log` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Merged {
    /// The other copy had nothing new.
    Nothing,
    /// The log moved forward to the other copy.
    Forward(String),
    /// A merge commit whose tree is the union of both (RFC 0001, 6.1).
    Union(String),
}

/// Merges another copy of the log – the commit `other`, fetched into the repository – into `refs/plektaro/log`: as a
/// fast-forward where one holds the other, otherwise as a merge commit with the union of both trees. Two copies never
/// disagree about a file, as a file's name is its content's id; if they do, one is broken and nothing is merged.
pub fn merge_log(repo: &Path, other: &str) -> Result<Merged, GitError> {
    let other = object_id(other)?.to_owned();
    let Some(head) = log_head(repo)? else {
        move_log(repo, None, &other)?;
        return Ok(Merged::Forward(other));
    };
    if is_ancestor(repo, &other, &head)? {
        return Ok(Merged::Nothing);
    }
    if is_ancestor(repo, &head, &other)? {
        move_log(repo, Some(&head), &other)?;
        return Ok(Merged::Forward(other));
    }
    let ours: std::collections::BTreeMap<String, Vec<u8>> = log_files_at(repo, &head)?.into_iter().collect();
    let mut new = Vec::new();
    for (path, content) in log_files_at(repo, &other)? {
        match ours.get(&path) {
            Some(same) if *same == content => {}
            Some(_) => return Err(GitError::Invalid("the two copies of the log hold different files of one name")),
            None => new.push((path, content)),
        }
    }
    let new: Vec<&(String, Vec<u8>)> = new.iter().collect();
    commit_log(repo, Some(&head), &new, &[&head, &other], "Merge another copy of the log").map(Merged::Union)
}

/// The paths of the files in a commit of the log.
fn tree_paths(repo: &Path, commit: &str) -> Result<std::collections::BTreeSet<String>, GitError> {
    let mut list = git(repo);
    list.args(["ls-tree", "-r", "-z", "--name-only", object_id(commit)?]);
    Ok(run(list, None)?
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect())
}

/// Moves `refs/plektaro/log` to `to`, only from where it was (`from`, or from nowhere): of two writers at once, one
/// fails.
fn move_log(repo: &Path, from: Option<&str>, to: &str) -> Result<(), GitError> {
    let mut update = git(repo);
    update.args(["update-ref", LOG_REF, to, from.unwrap_or("")]);
    run(update, None).map(|_| ())
}

/// A commit of the log: the tree of `base` (or none) with `new` added, with `parents`; `refs/plektaro/log` moved to
/// it from `base`. The commit.
fn commit_log(
    repo: &Path,
    base: Option<&str>,
    new: &[&(String, Vec<u8>)],
    parents: &[&str],
    message: &str,
) -> Result<String, GitError> {
    // A private index, so that a work tree and its index stay as they are.
    let index = tempfile_path(repo)?;
    let with_index = |args: &[&str]| {
        let mut command = git(repo);
        command.env("GIT_INDEX_FILE", &index).args(args);
        command
    };
    let result = (|| {
        if let Some(base) = base {
            run(with_index(&["read-tree", object_id(base)?]), None)?;
        }
        for (path, content) in new {
            if !is_log_path(path) {
                return Err(GitError::Invalid("not a path of the log"));
            }
            let blob = run(with_index(&["hash-object", "-w", "--stdin"]), Some(content))?;
            let blob = String::from_utf8_lossy(&blob).trim().to_owned();
            run(with_index(&["update-index", "--add", "--cacheinfo", &format!("100644,{blob},{path}")]), None)?;
        }
        let tree = run(with_index(&["write-tree"]), None)?;
        let tree = String::from_utf8_lossy(&tree).trim().to_owned();
        let mut commit = with_index(&["commit-tree", &tree, "-m", message]);
        for parent in parents {
            commit.args(["-p", object_id(parent)?]);
        }
        commit
            .env("GIT_AUTHOR_NAME", "plektaro")
            .env("GIT_AUTHOR_EMAIL", "plektaro@localhost")
            .env("GIT_COMMITTER_NAME", "plektaro")
            .env("GIT_COMMITTER_EMAIL", "plektaro@localhost");
        let commit = run(commit, None)?;
        let commit = String::from_utf8_lossy(&commit).trim().to_owned();
        move_log(repo, base, &commit)?;
        Ok(commit)
    })();
    let _ = std::fs::remove_file(&index);
    result
}

fn is_log_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    matches!(parts.as_slice(), ["events", dir, file]
        if dir.len() == 2 && file.strip_suffix(".json").is_some_and(|hex| hex.len() == 64 && hex.starts_with(dir)
            && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))))
}

/// A path for a private index in the repository's own Git folder.
fn tempfile_path(repo: &Path) -> Result<std::path::PathBuf, GitError> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    Ok(git_dir(repo)?.join(format!("plektaro-index-{}-{nanos}", std::process::id())))
}

/// The repository's own Git folder.
fn git_dir(repo: &Path) -> Result<std::path::PathBuf, GitError> {
    let dir = run(
        {
            let mut command = git(repo);
            command.args(["rev-parse", "--absolute-git-dir"]);
            command
        },
        None,
    )?;
    Ok(String::from_utf8_lossy(&dir).trim().into())
}

/// Whether the repository names its objects by SHA-256 – what a work needs (RFC 0001, 3).
pub fn is_sha256(repo: &Path) -> Result<bool, GitError> {
    let mut command = git(repo);
    command.args(["rev-parse", "--show-object-format"]);
    Ok(run(command, None)?.trim_ascii() == b"sha256")
}

/// Where a ref stands, as events write it: `git:` and the object id. `None` if the repository has no such ref.
pub fn ref_value(repo: &Path, reference: &str) -> Result<Option<String>, GitError> {
    if !reference.starts_with("refs/") || reference.contains("..") || reference.starts_with('-') {
        return Err(GitError::Invalid("not a full ref name"));
    }
    let mut command = git(repo);
    command.args(["rev-parse", "--verify", "--quiet", "--end-of-options", reference]);
    let output = command.output()?;
    match output.status.code() {
        Some(0) => Ok(Some(format!("git:{}", String::from_utf8_lossy(&output.stdout).trim()))),
        Some(1) => Ok(None),
        _ => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

/// Whether `ancestor` is `descendant` or one of its ancestors – whether a move from one to the other is a
/// fast-forward.
pub fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, GitError> {
    let mut command = git(repo);
    command.args(["merge-base", "--is-ancestor", object_id(ancestor)?, object_id(descendant)?]);
    let output = command.output()?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

/// An object id as git writes it: 40 or 64 lower-case hexadecimal digits – nothing that could be taken for an option.
/// Keeps `commit` and what it is made of, whatever becomes of the branches that have it ([`MERGED_REFS`]).
pub fn keep_commit(repo: &Path, commit: &str) -> Result<(), GitError> {
    let mut command = git(repo);
    command.args(["update-ref", &format!("{MERGED_REFS}{}", object_id(commit)?), commit]);
    let output = command.output()?;
    match output.status.success() {
        true => Ok(()),
        false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

fn object_id(text: &str) -> Result<&str, GitError> {
    match (text.len() == 64 || text.len() == 40)
        && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        true => Ok(text),
        false => Err(GitError::Invalid("not an object id")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// More files than fit into the pipes to and from git at once.
    #[test]
    fn a_long_log_is_read() {
        let repo = crate::tests::scratch();
        std::fs::create_dir_all(&repo).unwrap();
        run(git_at(&repo, &["init", "-q", "--bare", "--object-format=sha256"]), None).unwrap();
        let mut stream = String::from("commit refs/plektaro/log\ncommitter T <t@example.org> 0 +0000\ndata 0\n");
        for n in 0..5000 {
            let content = format!("{n:04}").repeat(500);
            stream +=
                &format!("M 100644 inline events/{:02x}/{n:064x}.json\ndata {}\n{content}\n", n % 256, content.len());
        }
        run(git_at(&repo, &["fast-import", "--quiet"]), Some(stream.as_bytes())).unwrap();
        let (say, said) = std::sync::mpsc::channel();
        let at = repo.clone();
        std::thread::spawn(move || say.send(log_files(&at).map(|files| files.len())));
        let read = said.recv_timeout(std::time::Duration::from_secs(60)).expect("reading the log hangs");
        assert_eq!(read.unwrap(), 5000);
        let _ = std::fs::remove_dir_all(&repo);
    }

    fn git_at(repo: &Path, args: &[&str]) -> Command {
        let mut command = git(repo);
        command.args(args);
        command
    }
}
