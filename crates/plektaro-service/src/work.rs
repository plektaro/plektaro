// SPDX-License-Identifier: AGPL-3.0-or-later
//! A work in a Git repository: its log in `refs/plektaro/log` read and verified (`plk verify`), events signed into it
//! by this device, and every push checked against it on a server (RFC 0001, 11).

use std::path::{Path, PathBuf};

use plektaro_git::{
    GitError,
    log::{LOG_REF, append_log, is_ancestor, log_files_at, log_head, log_rewrites_since, ref_value},
};
use plektaro_sdk::{
    events::{Founder, Payload},
    log::{Device, WorkLog, id_of_path},
    rules::{History, RuleSet},
    verify::{Answer, Outcome, Verifier},
};

use crate::AppError;

/// The log of a work in a Git repository on this device (`refs/plektaro/log`), replayed against its rules – what
/// `plk verify` answers from.
#[derive(Debug)]
pub struct LocalWork {
    repo: PathBuf,
    log: WorkLog,
    verifier: Verifier,
    /// Files of the log that are not records, or not the record their name says.
    unreadable: Vec<String>,
    /// Files a commit of the log changed or removed.
    rewritten: Vec<String>,
}

impl LocalWork {
    /// Reads the log of the repository at `repo` (a work tree or a bare repository).
    pub fn open(repo: impl Into<PathBuf>) -> Result<Self, AppError> {
        let repo = repo.into();
        let head = log_head(&repo)?;
        Self::at(repo, head.as_deref(), None)
    }

    /// Reads the log at a commit of it; `since`: a commit whose changes were checked already.
    fn at(repo: PathBuf, commit: Option<&str>, since: Option<&str>) -> Result<Self, AppError> {
        let mut log = WorkLog::new();
        let mut unreadable = Vec::new();
        let mut rewritten = Vec::new();
        if let Some(commit) = commit {
            for (path, content) in log_files_at(&repo, commit)? {
                match (id_of_path(&path), log.insert(&content)) {
                    (Some(expected), Ok((id, _))) if expected == id => {}
                    (_, Err(error)) => unreadable.push(format!("{path}: {error}")),
                    (_, Ok(_)) => unreadable.push(format!("{path}: not where the record's id puts it")),
                }
            }
            rewritten = log_rewrites_since(&repo, commit, since)?;
        }
        Ok(LocalWork { verifier: Verifier::new(&log), log, repo, unreadable, rewritten })
    }

    /// The work's id and name, if the log has its genesis.
    pub fn work(&self) -> Option<(String, String)> {
        self.verifier.work().map(|(id, name)| (id.to_string(), name.to_owned()))
    }

    /// What the verifier does not check yet.
    pub fn unchecked(&self) -> &'static [&'static str] {
        self.verifier.unchecked()
    }

    /// `plk verify log`.
    pub fn verify_log(&self) -> Answer {
        let mut answer = self.verifier.log();
        let broken = self.broken();
        if !broken.is_empty() {
            answer.outcome = Outcome::Invalid;
            answer.reasons.splice(0..0, broken);
        }
        answer
    }

    fn broken(&self) -> Vec<String> {
        self.unreadable
            .iter()
            .cloned()
            .chain(self.rewritten.iter().map(|path| format!("{path}: changed or removed by a commit of the log")))
            .collect()
    }

    /// `plk verify ref <ref>`, against where the ref stands in the repository.
    pub fn verify_ref(&self, reference: &str) -> Result<Answer, AppError> {
        let current = ref_value(&self.repo, reference)?;
        Ok(self.verifier.reference(reference, current.as_deref()))
    }

    /// `plk verify deploy --request <id>`, at `now_ms` – milliseconds since 1970-01-01 UTC.
    pub fn verify_deploy(&self, request: &str, now_ms: u64) -> Result<Answer, AppError> {
        let id = request.parse().map_err(|_| AppError::Id(request.to_owned()))?;
        Ok(self.verifier.deploy(&id, now_ms))
    }

    /// Where the repository is.
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// Founds a work in the repository: the genesis, signed by this device, with its person as the only founder. The
    /// work's id.
    pub fn init(
        repo: impl Into<PathBuf>,
        device: &mut Device,
        name: &str,
        handle: &str,
        device_name: &str,
        rules: RuleSet,
    ) -> Result<String, AppError> {
        let work = Self::open(repo)?;
        if !work.log.is_empty() {
            return Err(AppError::Work("the repository has a log already".into()));
        }
        let founder = Founder { handle: handle.into(), device: device_name.into(), public: device.public() };
        let genesis = Payload::Work { name: name.into(), founders: vec![founder], rules };
        work.write(device, &genesis, "Found the work")
    }

    /// Signs an event with this device and adds it to the repository's log. The event's id.
    pub fn sign(repo: impl Into<PathBuf>, device: &mut Device, payload: &Payload) -> Result<String, AppError> {
        let work = Self::open(repo)?;
        if work.verifier.work().is_none() {
            return Err(AppError::Work("the repository has no work yet – found one first".into()));
        }
        work.write(device, payload, "Add an event")
    }

    /// Signs the move of `reference` to where it stands now, from where `from` (a revision, such as
    /// `refs/remotes/origin/main`) stands – or from nowhere. The event's id.
    pub fn sign_ref(
        repo: impl Into<PathBuf>,
        device: &mut Device,
        reference: &str,
        from: Option<&str>,
    ) -> Result<String, AppError> {
        let repo = repo.into();
        let to = ref_value(&repo, reference)?;
        let from = match from {
            Some(from) => Some(ref_value(&repo, from)?.ok_or_else(|| AppError::Work(format!("no ref {from}")))?),
            None => None,
        };
        let payload = Payload::RefUpdate { reference: reference.into(), from, to, by: None, proposal: None };
        Self::sign(repo, device, &payload)
    }

    fn write(mut self, device: &mut Device, payload: &Payload, message: &str) -> Result<String, AppError> {
        let id = device.write(&mut self.log, now_ms(), payload).map_err(|e| AppError::Work(e.to_string()))?;
        let files: Vec<_> = self.log.files().collect();
        append_log(&self.repo, &files, message)?;
        Ok(id.to_string())
    }
}

/// A ref a push moves: from `old` to `new`, object ids as git writes them, all zeros for none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefChange {
    /// Where it stood.
    pub old: String,
    /// Where it is to stand.
    pub new: String,
    /// The ref's full name.
    pub reference: String,
}

impl RefChange {
    /// Reads a line of a pre-receive hook's input: `<old> <new> <ref>`.
    pub fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split(' ');
        let (old, new, reference) = (parts.next()?, parts.next()?, parts.next()?);
        Some(RefChange { old: old.into(), new: new.into(), reference: reference.into() })
    }

    fn value(id: &str) -> Option<String> {
        (!id.bytes().all(|b| b == b'0')).then(|| format!("git:{id}"))
    }
}

/// Checks a push against the work's rules before any ref moves, as a server's pre-receive hook (RFC 0001, 11):
/// `refs/plektaro/log` only moves forward and only gains files; a protected ref moves only as an allowed
/// `ref_update` of the log – the one the push brings or one there was – says, as a fast-forward unless `force`, and
/// without merges if its history is `linear`. A repository without a work is not checked. Why not, if not.
pub fn pre_receive(repo: &Path, changes: &[RefChange]) -> Result<(), Vec<String>> {
    let fail = |error: AppError| vec![error.to_string()];
    let current = log_head(repo).map_err(|e| fail(e.into()))?;
    let mut refused = Vec::new();
    let log_commit = match changes.iter().find(|c| c.reference == LOG_REF) {
        None => current.clone(),
        Some(change) => {
            let (old, new) = (RefChange::value(&change.old), RefChange::value(&change.new));
            if new.is_none() {
                return Err(vec![format!("{LOG_REF} may not be deleted")]);
            }
            if old.is_some() && !is_ancestor(repo, &change.old, &change.new).map_err(|e| fail(e.into()))? {
                return Err(vec![format!("{LOG_REF} only moves forward: merge the server's log into yours first")]);
            }
            Some(change.new.clone())
        }
    };
    let Some(commit) = log_commit else { return Ok(()) };
    let since =
        changes.iter().find(|c| c.reference == LOG_REF).and_then(|c| RefChange::value(&c.old).map(|_| c.old.as_str()));
    let work = LocalWork::at(repo.to_owned(), Some(&commit), since).map_err(fail)?;
    if changes.iter().any(|c| c.reference == LOG_REF) {
        refused.extend(work.broken());
    }
    let Some((_, rules)) = work.verifier.rules() else {
        return match refused.is_empty() {
            true => Ok(()),
            false => Err(refused),
        };
    };
    for change in changes.iter().filter(|c| c.reference != LOG_REF) {
        if let Err(why) = check_move(repo, &work, rules, change) {
            refused.push(format!("{}: {why}", change.reference));
        }
    }
    match refused.is_empty() {
        true => Ok(()),
        false => Err(refused),
    }
}

fn check_move(repo: &Path, work: &LocalWork, rules: &RuleSet, change: &RefChange) -> Result<(), String> {
    let Some(protect) = rules.protection(&change.reference) else { return Ok(()) };
    let (from, to) = (RefChange::value(&change.old), RefChange::value(&change.new));
    let mut reasons = Vec::new();
    let allowed = work.verifier.moves().iter().any(|m| {
        let same = m.reference == change.reference && m.from == from && m.to == to;
        if same && let Err(why) = &m.allowed {
            reasons.push(why.clone());
        }
        same && m.allowed.is_ok()
    });
    if !allowed {
        return Err(match reasons.is_empty() {
            true => format!(
                "protected – push a signed ref_update from {} to {} in {LOG_REF} with it (plektaro sign-ref)",
                from.as_deref().unwrap_or("nothing"),
                to.as_deref().unwrap_or("nothing")
            ),
            false => reasons.join("; "),
        });
    }
    if let (Some(_), Some(_)) = (&from, &to) {
        let git = |e: GitError| e.to_string();
        if !protect.force && !is_ancestor(repo, &change.old, &change.new).map_err(git)? {
            return Err("not a fast-forward, and force is not allowed".into());
        }
        if protect.history == History::Linear && has_merges(repo, &change.old, &change.new).map_err(git)? {
            return Err("its history is linear: no merge commits".into());
        }
    }
    Ok(())
}

fn has_merges(repo: &Path, old: &str, new: &str) -> Result<bool, GitError> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--min-parents=2", "--max-count=1", new, &format!("^{old}"), "--"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    match output.status.success() {
        true => Ok(!output.stdout.is_empty()),
        false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Where this device's key is kept unless said otherwise: `$PLEKTARO_KEY`, or `plektaro/device.key` in
/// `$XDG_CONFIG_HOME` or `~/.config`. OPEN: the system's keychain instead of a file.
pub fn default_key_file() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PLEKTARO_KEY") {
        return Some(path.into());
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("plektaro").join("device.key"))
}

/// Makes a new key for this device and keeps its seed in `file` (readable by its owner only). Refuses to replace a
/// key that is there.
pub fn new_device(file: &Path) -> Result<Device, AppError> {
    if file.exists() {
        return Err(AppError::Work(format!("{} exists – a device keeps its key", file.display())));
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(GitError::from)?;
    }
    let device = Device::generate();
    let hex: String = device.seed().iter().map(|b| format!("{b:02x}")).collect();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut handle = options.open(file).map_err(GitError::from)?;
    handle.write_all(format!("{hex}\n").as_bytes()).map_err(GitError::from)?;
    Ok(device)
}

/// This device, from the seed in `file`.
pub fn load_device(file: &Path) -> Result<Device, AppError> {
    let text = std::fs::read_to_string(file).map_err(|e| {
        AppError::Work(format!("no key in {} ({e}) – make one with `plektaro key new`", file.display()))
    })?;
    let text = text.trim();
    let bytes: Option<Vec<u8>> = (text.len() == 64)
        .then(|| (0..32).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()).collect())
        .flatten();
    let seed: [u8; 32] = bytes
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| AppError::Work(format!("{} holds no key", file.display())))?;
    Ok(Device::from_seed(seed))
}
