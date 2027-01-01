// SPDX-License-Identifier: AGPL-3.0-or-later
//! A work in a Git repository: its log in `refs/plektaro/log` read and verified (`plk verify`), events signed into it
//! by this device, and every push checked against it on a server (RFC 0001, 11).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use plektaro_core::{
    events::{Founder, Payload},
    log::{AHEAD_MS, Device, FOLLOW_MS, WorkLog, id_of_path},
    rules::{History, RuleSet},
    time::utc,
    verify::{Answer, KnownKey, MERGES, Outcome, RefMove, Verifier, WORK},
};
use plektaro_git::{
    GitError, Repositories,
    log::{
        LOG_REF, MERGED_REFS, Merged, append_log, is_ancestor, is_sha256, keep_commit, lock_log, log_files_at,
        log_head, log_rewrites_since, merge_log, ref_value,
    },
    merge,
};

use kernoid_core::{Sha256Hash, log::EventHash};

use crate::{
    AppError, checked,
    pushes::{self, By, Push},
};

/// The log of a work in a Git repository on this device (`refs/plektaro/log`), replayed against its rules – what
/// `plk verify` answers from.
#[derive(Debug)]
pub struct LocalWork {
    repo: PathBuf,
    /// The commit of the log this is.
    head: Option<String>,
    log: WorkLog,
    verifier: Verifier,
    /// Files of the log that are not records, or not the record their name says.
    unreadable: Vec<String>,
    /// Files a commit of the log changed or removed.
    rewritten: Vec<String>,
}

impl LocalWork {
    /// Reads the log of the repository at `repo` (a work tree or a bare repository). On a server, signatures it checked
    /// before are not checked again ([`crate::checked`]).
    pub fn open(repo: impl Into<PathBuf>) -> Result<Self, AppError> {
        let repo = repo.into();
        let head = log_head(&repo)?;
        let checked = checked::read(&repo);
        Self::read(repo, head.as_deref(), None, &checked)
    }

    /// As [`Self::open`], but believes nothing that was checked before: to verify a log for oneself.
    pub fn open_afresh(repo: impl Into<PathBuf>) -> Result<Self, AppError> {
        let repo = repo.into();
        let head = log_head(&repo)?;
        Self::read(repo, head.as_deref(), None, &HashSet::new())
    }

    /// Reads the log at a commit of it; `since`: a commit whose changes were checked already.
    fn at(repo: PathBuf, commit: Option<&str>, since: Option<&str>) -> Result<Self, AppError> {
        let checked = checked::read(&repo);
        Self::read(repo, commit, since, &checked)
    }

    fn read(
        repo: PathBuf,
        commit: Option<&str>,
        since: Option<&str>,
        checked: &HashSet<Sha256Hash>,
    ) -> Result<Self, AppError> {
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
        log.trust(checked);
        Ok(LocalWork {
            verifier: Verifier::new(&log),
            head: commit.map(str::to_owned),
            log,
            repo,
            unreadable,
            rewritten,
        })
    }

    /// The records of the log in canonical JSON, as `refs/plektaro/log` keeps them – what a device signs on top of.
    pub fn records(&self) -> Vec<String> {
        self.log
            .records()
            .map(|(_, signed)| String::from_utf8(signed.to_canonical()).expect("canonical JSON is UTF-8"))
            .collect()
    }

    /// Whether the log has the event `id`.
    pub(crate) fn has(&self, id: &str) -> bool {
        id.parse().is_ok_and(|id| self.log.get(&id).is_some())
    }

    /// The keys the work knows.
    pub fn keys(&self) -> Vec<KnownKey> {
        self.verifier.keys()
    }

    /// The log replayed against its rules.
    pub fn verifier(&self) -> &Verifier {
        &self.verifier
    }

    /// The work's id and name, if the log has its genesis.
    pub fn work(&self) -> Option<(String, String)> {
        self.verifier.work().map(|(id, name)| (id.to_string(), name.to_owned()))
    }

    /// What is not checked yet: by [`Self::verify_log`], which reads the log only – or by the others, which read the
    /// commits too.
    pub fn unchecked(&self, log_only: bool) -> Vec<&'static str> {
        self.verifier.unchecked().iter().copied().filter(|what| log_only || *what != MERGES).collect()
    }

    /// Whether a move that says it merges a proposal does so, by the commits of this copy. Why not, if not – or if it
    /// cannot be told.
    fn merge_holds(&self, m: &RefMove) -> Result<(), (Outcome, String)> {
        let Some(head) = &m.merges else { return Ok(()) };
        match brings_only(&self.repo, m.from.as_deref(), m.to.as_deref(), head) {
            Ok(true) => Ok(()),
            Ok(false) => Err((Outcome::Invalid, format!("{}: {NOT_ITS_MERGE}", m.event))),
            Err(error) => {
                let why = format!("{}: whether it merges its proposal and nothing else is not known: {error}", m.event);
                Err((Outcome::Undecidable, why))
            }
        }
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

    /// A log without events.
    fn empty(repo: &Path) -> Self {
        let (log, verifier) = (WorkLog::new(), Verifier::new(&WorkLog::new()));
        LocalWork { repo: repo.to_owned(), head: None, log, verifier, unreadable: Vec::new(), rewritten: Vec::new() }
    }

    /// Whether a device of the work itself signed something ahead of `now_ms`.
    fn own_ahead(&self, now_ms: u64) -> bool {
        let signer = |id| self.verifier.holder(self.log.get(id)?.key());
        self.log.ahead(now_ms).iter().any(|(id, _)| signer(id) == Some(WORK))
    }

    /// The events dated ahead of the clock here by more than it may be off: how many, and the last of them with its time. The
    /// verdicts do not follow from it, as another copy has another clock – but who reads them has to know.
    pub fn dated_ahead(&self) -> Option<String> {
        let now_ms = now_ms();
        let ahead = self.log.ahead(now_ms);
        let (id, wall_ms) = ahead.iter().max_by_key(|(_, wall_ms)| *wall_ms)?;
        let count = match ahead.len() {
            1 => "1 event is".to_owned(),
            n => format!("{n} events are"),
        };
        let own = if self.own_ahead(now_ms) { format!("; {OWN_AHEAD}") } else { String::new() };
        let mut kinds = BTreeSet::new();
        for (id, _) in &ahead {
            kinds.extend(match self.log.get(id).and_then(|signed| signed.event().payload().ok()) {
                Some(Payload::Rules { .. } | Payload::RulesApproval { .. }) => Some("rules"),
                Some(Payload::Person { .. } | Payload::KeyAdded { .. }) => Some("new persons or keys"),
                Some(Payload::KeyRevoked { .. } | Payload::PersonLeft { .. }) => {
                    Some("revoked keys or persons who left")
                }
                Some(Payload::RefUpdate { .. } | Payload::Baseline { .. } | Payload::BaselineApproval { .. }) => {
                    Some("moves of refs")
                }
                _ => None,
            });
        }
        let among = match kinds.is_empty() {
            true => String::new(),
            false => format!("; among them: {}", kinds.into_iter().collect::<Vec<_>>().join(", ")),
        };
        Some(format!(
            "{count} dated ahead of the clock here, which says {}, up to {} ({id}): what was signed since counts as \
             earlier{among}{own}",
            utc(now_ms),
            utc(*wall_ms)
        ))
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
        let mut answer = self.verifier.reference(reference, current.as_deref());
        for m in self.verifier.moves_since(reference).filter(|m| m.allowed.is_ok()) {
            if let Err((outcome, why)) = self.merge_holds(m) {
                answer.reasons.push(why);
                if outcome == Outcome::Invalid || answer.outcome == Outcome::Valid {
                    answer.outcome = outcome;
                }
            }
        }
        Ok(answer)
    }

    /// `plk verify deploy --request <id>`, at `now_ms` – milliseconds since 1970-01-01 UTC.
    pub fn verify_deploy(&self, request: &str, now_ms: u64) -> Result<Answer, AppError> {
        let id = request.parse().map_err(|_| AppError::Id(request.to_owned()))?;
        let mut answer = self.verifier.deploy(&id, now_ms);
        // One move that holds is enough; if none does, one that may hold leaves it open.
        let moves: Vec<_> = self.verifier.moves_behind(&id).into_iter().map(|m| self.merge_holds(m)).collect();
        if !moves.is_empty() && moves.iter().all(Result::is_err) && !self.verifier.rests_on_baseline(&id) {
            let failed: Vec<_> = moves.into_iter().filter_map(Result::err).collect();
            let open = failed.iter().any(|(outcome, _)| *outcome == Outcome::Undecidable);
            answer.outcome = match (answer.outcome, open) {
                (Outcome::Valid, true) => Outcome::Undecidable,
                (outcome, true) => outcome,
                (_, false) => Outcome::Invalid,
            };
            answer.reasons.extend(failed.into_iter().map(|(_, why)| why));
        }
        Ok(answer)
    }

    /// [`Self::verify_deploy`] on the server that has the repository: it looked at every merge as it came in
    /// ([`pre_receive`]), and may no longer have the commits of a branch that is gone.
    pub(crate) fn may_deploy(&self, request: &str, now_ms: u64) -> Result<bool, AppError> {
        let id = request.parse().map_err(|_| AppError::Id(request.to_owned()))?;
        Ok(self.verifier.deploy(&id, now_ms).outcome == Outcome::Valid)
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
        if !is_sha256(&work.repo)? {
            return Err(AppError::Work(
                "the repository uses SHA-1, and a work needs SHA-256: nothing in it could be verified. New ones: git init \
                 --object-format=sha256"
                    .into(),
            ));
        }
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
        // What is in the log stays there.
        if let Payload::KeyAdded { public, .. } = payload
            && plektaro_core::log::verifying_key(public).is_none()
        {
            return Err(AppError::Work("not a device's key: `plk key show` prints one as `public`".into()));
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
        append_log(&self.repo, self.head.as_deref(), &files, message)?;
        Ok(id.to_string())
    }
}

/// Where a server keeps its key: `.plektaro/server.key` in its folder.
pub fn server_key_file(data: &Path) -> PathBuf {
    data.join(".plektaro").join("server.key")
}

/// A server's side of a push: its key – a key of the work, if the work added it (`key_added` with the handle
/// `work`) – and the account that pushes.
#[derive(Debug)]
pub struct ServerPush {
    pub device: Device,
    pub pusher: Option<String>,
    /// The proposal a push merges: a merge of a pull request on the server.
    pub proposal: Option<String>,
}

impl ServerPush {
    /// What the server tells its hooks: `PLEKTARO_SERVER_KEY` (the key's file), `PLEKTARO_PUSHER` and, when it merges
    /// a proposal, `PLEKTARO_PROPOSAL` – none without a key.
    pub fn from_env() -> Result<Option<Self>, AppError> {
        let Some(file) = std::env::var_os("PLEKTARO_SERVER_KEY") else { return Ok(None) };
        let device = load_device(Path::new(&file))?;
        let pusher = std::env::var("PLEKTARO_PUSHER").ok().filter(|p| !p.is_empty());
        let proposal = std::env::var("PLEKTARO_PROPOSAL").ok().filter(|p| !p.is_empty());
        Ok(Some(ServerPush { device, pusher, proposal }))
    }

    fn by(&self) -> By {
        By { pusher: self.pusher.clone(), proposal: self.proposal.clone() }
    }
}

/// The `ref_update`s a server signs for a push, on top of `log`: one for every move that no allowed
/// `ref_update` attests yet – by the pusher (`by`), or by the work itself where the pusher is no person of it and the
/// ref is not protected. A move the rules do not allow either way gets none. The log with them, the refs they
/// attest, and why the rules allow the others not, as far as the server tried. As every candidate is replayed by the
/// verifier, a server whose key the work did not add signs nothing.
fn server_moves(
    mut log: WorkLog,
    device: &mut Device,
    push: &By,
    changes: &[RefChange],
) -> (WorkLog, Vec<String>, BTreeMap<String, String>) {
    let mut attested = Vec::new();
    let mut refused = BTreeMap::new();
    let mut verifier = Verifier::new(&log);
    if verifier.rules().is_none() {
        return (log, attested, refused);
    }
    for change in changes.iter().filter(|c| c.recorded()) {
        let (from, to) = (RefChange::value(&change.old), RefChange::value(&change.new));
        if verifier.way(&change.reference, from.as_deref(), to.as_deref()).is_some() {
            continue;
        }
        let mut whom = vec![push.pusher.clone()];
        if push.pusher.is_some() {
            whom.push(None);
        }
        for by in whom {
            let mut trial = log.clone();
            let payload = Payload::RefUpdate {
                reference: change.reference.clone(),
                from: from.clone(),
                to: to.clone(),
                by,
                proposal: push.proposal.clone(),
            };
            let Ok(id) = device.write(&mut trial, now_ms(), &payload) else { break };
            let checked = Verifier::new(&trial);
            // Without a move, the work did not take the server's key: no reason of the rules.
            let Some(allowed) = checked.moves().iter().find(|m| m.event == id).map(|m| m.allowed.clone()) else {
                break;
            };
            match allowed {
                Ok(()) if !checked.problems().iter().any(|p| p.event == Some(id)) => {
                    // What is dated ahead – rules, someone who left – holds all the same.
                    let signed = checked.moves().iter().find(|m| m.event == id).expect("found above");
                    if let Err(why) = checked.allowed_now(signed) {
                        refused.entry(change.reference.clone()).or_insert(why);
                        continue;
                    }
                    (log, verifier) = (trial, checked);
                    attested.push(change.reference.clone());
                    refused.remove(&change.reference);
                    break;
                }
                Ok(()) => {}
                // The first reason is the pusher's own; the work's own key is only the fallback.
                Err(why) => {
                    refused.entry(change.reference.clone()).or_insert(why);
                }
            }
        }
    }
    (log, attested, refused)
}

/// The log with the server's head of it added (KPR 0013, 3), if the work takes the server's key.
fn with_head(mut log: WorkLog, server: &mut Device) -> Option<WorkLog> {
    let head = Payload::head_of(log.events());
    let id = server.write(&mut log, now_ms(), &head).ok()?;
    let checked = Verifier::new(&log);
    let taken =
        checked.heads().iter().any(|h| h.event == id) && !checked.problems().iter().any(|p| p.event == Some(id));
    taken.then_some(log)
}

/// After a push, as a server's post-receive hook: writes the `ref_update`s the server signs for it into
/// `refs/plektaro/log` (RFC 0001, 7.3), and a head of the log as it now is (RFC 0001, 10). What it wrote, to tell the
/// pusher.
///
/// Earlier moves of the same refs that are not in the log – their push came just before, or the server stopped before
/// it recorded them – are signed first, by their notes ([`crate::pushes`]): signed after it, or not at all, they would
/// leave a gap.
pub fn post_receive(repo: &Path, changes: &[RefChange], server: &mut ServerPush) -> Result<Vec<String>, AppError> {
    record(repo, Some((&server.by(), changes)), &mut server.device)
}

/// Records what the notes say of the refs as they stand now, without a push of its own.
pub(crate) fn record_noted(repo: &Path, server: &mut Device) -> Result<(), AppError> {
    record(repo, None, server).map(|_| ())
}

fn record(repo: &Path, push: Option<(&By, &[RefChange])>, server: &mut Device) -> Result<Vec<String>, AppError> {
    let _held = lock_log(repo)?;
    // Something else may move the log all the same, such as a push of it; then the moves are signed again on top of it.
    for _ in 0..5 {
        let work = LocalWork::open(repo)?;
        if work.verifier.rules().is_none() {
            return Ok(Vec::new());
        }
        let noted = pushes::noted(repo).map_err(GitError::from)?;
        let mut log = work.log.clone();
        // What came before: up to where this push found its refs, or up to where they stand.
        let mut ends = Vec::new();
        match push {
            Some((_, changes)) => ends.extend(changes.iter().map(|c| (c.reference.clone(), c.old.clone()))),
            None => {
                let mut names: Vec<_> = noted.iter().flat_map(|n| &n.push.changes).map(|c| &c.reference).collect();
                names.sort();
                names.dedup();
                for name in names {
                    let at = ref_value(repo, name)?;
                    let at = at.as_deref().map_or("0", |at| at.strip_prefix("git:").unwrap_or(at)).to_owned();
                    ends.push((name.clone(), at));
                }
            }
        }
        let mut earlier = 0;
        for (reference, at) in &ends {
            let known = |at: &str| work.verifier.stands_at(reference, RefChange::value(at).as_deref());
            for (by, change) in pushes::way_to(&noted, reference, at, known) {
                let (with, attested, _) = server_moves(log, server, by, std::slice::from_ref(change));
                (log, earlier) = (with, earlier + attested.len());
            }
        }
        let mut done = Vec::new();
        if let Some((by, changes)) = push {
            // A later push of the ref may have recorded this one already, from its note.
            let verifier = Verifier::new(&log);
            let open = |c: &&RefChange| {
                let (from, to) = (RefChange::value(&c.old), RefChange::value(&c.new));
                let past = verifier.stands_elsewhere(&c.reference, from.as_deref())
                    && verifier
                        .moves()
                        .iter()
                        .any(|m| m.allowed.is_ok() && m.reference == c.reference && m.from == from && m.to == to);
                !past
            };
            let open: Vec<RefChange> = changes.iter().filter(open).cloned().collect();
            let (with, attested, _) = server_moves(log, server, by, &open);
            log = with;
            done.extend(attested.into_iter().map(|r| format!("signed the move of {r}")));
        } else if earlier == 0 {
            return Ok(done);
        }
        let Some(log) = with_head(log, server) else {
            // A work that does not take the server's key gets nothing signed by it.
            return Ok(Vec::new());
        };
        let files: Vec<_> = log.files().collect();
        match append_log(repo, work.head.as_deref(), &files, "Record a push") {
            Ok(_) => {
                checked::add(repo, &log);
                done.push("signed a head of the log".into());
                return Ok(done);
            }
            Err(GitError::Git(_)) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(AppError::Work("the log kept moving; the push is not recorded".into()))
}

/// Notes a push that pre-receive lets through, before its refs move ([`crate::pushes`]). A hook that no server runs
/// (`PLEKTARO_PUSH` names no push) notes nothing.
pub fn note_push(repo: &Path, changes: &[RefChange], server: Option<&ServerPush>) -> Result<(), AppError> {
    let Ok(id) = std::env::var("PLEKTARO_PUSH") else { return Ok(()) };
    let push = Push { by: server.map(ServerPush::by).unwrap_or_default(), changes: changes.to_vec() };
    pushes::note(repo, &id, &push)
        .map_err(|error| AppError::Work(format!("the server cannot note the push, so it does not take it: {error}")))
}

/// The push this hook runs for is recorded and its jobs are started.
pub fn push_done(repo: &Path) {
    if let Ok(id) = std::env::var("PLEKTARO_PUSH") {
        pushes::done(repo, &id);
    }
}

/// After a push, as a server's post-receive hook, once the moves are in the log: keeps the commits of proposals that
/// were squashed – no branch may have them for long, and without them no copy can tell what was merged.
pub fn keep_merged(repo: &Path, changes: &[RefChange]) -> Result<(), AppError> {
    let work = LocalWork::open(repo)?;
    for m in work.verifier.moves().iter().filter(|m| m.allowed.is_ok()) {
        let of_push = |c: &RefChange| {
            c.reference == m.reference && RefChange::value(&c.old) == m.from && RefChange::value(&c.new) == m.to
        };
        let (Some(head), Some(to)) = (&m.merges, &m.to) else { continue };
        let [head, to] = [head, to].map(|id| id.strip_prefix("git:").unwrap_or(id));
        if changes.iter().any(of_push) && !is_ancestor(repo, head, to)? {
            keep_commit(repo, head)?;
        }
    }
    Ok(())
}

/// A record signed elsewhere – by a person's device, such as a browser's key – as the work takes it.
#[derive(Debug)]
pub struct Taken {
    /// The event's id.
    pub id: String,
    /// Whose key signed it.
    pub signer: String,
    /// What it says.
    pub payload: Payload,
}

/// Adds a record signed elsewhere to `refs/plektaro/log` if the work takes it: well formed, new, signed by a key the
/// work knows, without a problem the verifier finds – and if `check`, given the log with it, the signer and what it
/// says, agrees.
pub fn add_record(
    repo: &Path,
    record: &[u8],
    check: impl Fn(&Verifier, &str, &Payload) -> Result<(), String>,
) -> Result<Taken, AppError> {
    let _held = lock_log(repo)?;
    // A push of the log may move it all the same; then the record is added again on top of it.
    for _ in 0..5 {
        let work = LocalWork::open(repo)?;
        if work.verifier.rules().is_none() {
            return Err(AppError::NoWork);
        }
        let mut log = work.log.clone();
        let (id, new) = log.insert(record).map_err(|e| AppError::Record(format!("not a record: {e}")))?;
        if !new {
            return Err(AppError::Record("the log has it already".into()));
        }
        // Said before anything else that is wrong: a wrong clock is often why.
        if let Some(why) = Some(ahead(&log, &work, now_ms())).filter(|why| !why.is_empty()) {
            let why = why.join("; ");
            // Who runs the server sees it, too: it may be the server's clock.
            eprintln!("plektaro: {}: {why}", repo.display());
            return Err(AppError::Record(why));
        }
        if let Some(whose) = log.get(&id).and_then(|signed| work.verifier.over(signed.key())) {
            return Err(AppError::Record(format!("signed by {whose}: nothing new of it is taken")));
        }
        let verifier = Verifier::new(&log);
        let signed = log.get(&id).expect("just inserted");
        let wrong = new_problem(&work.verifier, &verifier).map(str::to_owned);
        let wrong = wrong.or_else(|| Some(verifier.outdated(&log, &work.verifier, now_ms()).into_iter().next()?.1));
        if let Some(why) = wrong {
            return Err(AppError::Record(format!("{why}{}", behind(signed.event().time.wall_ms, now_ms()))));
        }
        let payload: Payload = signed.event().payload().map_err(|e| AppError::Record(format!("not readable: {e}")))?;
        let signer = verifier.holder(signed.key()).ok_or_else(|| AppError::Record("an unknown key".into()))?.to_owned();
        check(&verifier, &signer, &payload).map_err(AppError::Record)?;
        let files: Vec<_> = log.files().collect();
        match append_log(repo, work.head.as_deref(), &files, "Record a signed event") {
            Ok(_) => return Ok(Taken { id: id.to_string(), signer, payload }),
            Err(GitError::Git(_)) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(AppError::Work("the log kept moving; the event is not recorded".into()))
}

/// What a server says of the events of `log` that `known` does not have and that are dated too far ahead of its clock
/// (RFC 0001, 10). Taken, such an event would come after everything signed since – also after the end of a revoked key.
/// Either clock may be the wrong one, so both times are named.
fn ahead(log: &WorkLog, known: &LocalWork, now_ms: u64) -> Vec<String> {
    let new = log.ahead(now_ms).into_iter().filter(|(id, _)| known.log.get(id).is_none());
    let mut said: Vec<String> = new
        .map(|(id, wall_ms)| {
            format!(
                "{id} is dated {}, {} ahead of this server's clock, which says {}; no more than {} are taken. Set the clock \
                 that is wrong: that of the device that signed it, or the server's",
                utc(wall_ms),
                span(wall_ms - now_ms),
                utc(now_ms),
                span(AHEAD_MS)
            )
        })
        .collect();
    if !said.is_empty() && known.own_ahead(now_ms) {
        said.push(OWN_AHEAD.into());
    }
    said
}

/// What a server says of the events of `log` that it does not have and whose key was revoked before they came, or whose
/// signer had left: they may claim an earlier time, and nobody could tell. A log of which the server has nothing yet is
/// taken as it is – there, all is new.
fn late(log: &WorkLog, known: &LocalWork) -> Vec<String> {
    let mut found: BTreeMap<String, Vec<EventHash>> = BTreeMap::new();
    for (id, signed) in log.records().filter(|(id, _)| known.log.get(id).is_none()) {
        if let Some(whose) = known.verifier.over(signed.key()) {
            found.entry(whose).or_default().push(*id);
        }
    }
    let said = |(whose, ids): (String, Vec<EventHash>)| {
        let count = match ids.len() {
            1 => "1 event".to_owned(),
            n => format!("{n} events"),
        };
        format!(
            "{count} signed by {whose}, such as {}: this server did not have them before, and takes none now, whatever time they \
             claim. {GO_ON}",
            ids[0]
        )
    };
    found.into_iter().map(said).collect()
}

/// What a server says of a log that brings events whose time claims a right that is gone, or that undo what it had
/// ([`Verifier::outdated`]).
fn outdated(work: &LocalWork, known: &LocalWork) -> Vec<String> {
    let wrong = work.verifier.outdated(&work.log, &known.verifier, now_ms());
    let mut said: Vec<String> = wrong.iter().take(5).map(|(id, why)| format!("{id}: {why}")).collect();
    if wrong.len() > said.len() {
        said.push(format!("and {} more", wrong.len() - said.len()));
    }
    if !said.is_empty() {
        said.push(format!(
            "the log brings events dated before some this server has already. {GO_ON}, and sign again what is to hold"
        ));
    }
    said
}

/// The way out for a copy whose log a server does not take.
const GO_ON: &str = "If the server was restored from a backup, keep your log and tell who runs it. Otherwise your copy can go on with \
                     the server's log, without what it has not pushed: \
                     git fetch origin refs/plektaro/log && git update-ref refs/plektaro/log FETCH_HEAD";

/// A word on the clock for an event that is not taken and is dated well before now: what it names may only seem to come later.
fn behind(wall_ms: u64, now_ms: u64) -> String {
    if now_ms.saturating_sub(wall_ms) <= AHEAD_MS {
        return String::new();
    }
    format!(
        " (dated {}, and this server's clock says {}: if it was signed just now, one of the clocks is wrong)",
        utc(wall_ms),
        utc(now_ms)
    )
}

/// The longest a ref waits for the clock of the server: a day. If its last move is dated further ahead, the clock was wrong
/// then, not now.
const WAIT_MS: u64 = 24 * 60 * 60 * 1000;

/// Why a server signs no move of these refs now: its clock is behind the last one, further than it goes along. Signed now,
/// the move would come before that one and leave a gap.
fn overtaken(work: &LocalWork, changes: &[RefChange], now_ms: u64) -> Vec<String> {
    let last = |c: &RefChange| Some(work.log.get(&work.verifier.last_move(&c.reference)?)?.event().time.wall_ms);
    let waits = |wall_ms: &u64| (FOLLOW_MS + 1..=WAIT_MS).contains(&wall_ms.saturating_sub(now_ms));
    let said = |c: &RefChange| {
        let wall_ms = last(c).filter(waits)?;
        Some(format!(
            "{}: its last move is dated {}, and this server's clock says {}: whoever runs the server sets the clock if it is \
             behind. Otherwise the ref moves again after that time",
            c.reference,
            utc(wall_ms),
            utc(now_ms)
        ))
    };
    changes.iter().filter(|c| c.recorded()).filter_map(said).collect()
}

/// What it means if the work's own devices, its server above all, signed something that is ahead of the clock now.
const OWN_AHEAD: &str =
    "the server itself signed events with a later time than its clock has now: its clock is behind, or was ahead then";

/// What the operator of a server has to know of its works: those whose logs have events dated ahead of its clock.
pub(crate) fn dated_ahead(repositories: &Repositories) -> Result<Vec<String>, AppError> {
    let mut said = Vec::new();
    for repo in repositories.list().map_err(GitError::from)? {
        let path = repositories.path(&repo);
        // One that cannot be read keeps none of the others from being looked at.
        let why = match log_head(&path).map_err(AppError::from) {
            Ok(None) => None,
            Ok(Some(_)) => LocalWork::open(&path).map_or_else(|e| Some(e.to_string()), |work| work.dated_ahead()),
            Err(error) => Some(error.to_string()),
        };
        said.extend(why.map(|why| format!("the log of {}/{}: {why}", repo.owner, repo.name)));
    }
    Ok(said)
}

/// Refuses a repository that comes from elsewhere with the log of a work in which something is dated too far ahead.
pub(crate) fn check_brought(repo: &Path) -> Result<(), AppError> {
    let work = LocalWork::open_afresh(repo)?;
    match ahead(&work.log, &LocalWork::empty(repo), now_ms()) {
        why if why.is_empty() => Ok(()),
        why => Err(AppError::Work(format!("the log of the work is not taken: {}", why.join("; ")))),
    }
}

/// A span of time in words: `90 minutes`, `3 days`.
fn span(ms: u64) -> String {
    match ms.div_ceil(60_000) {
        minutes @ ..=120 => format!("{minutes} minutes"),
        minutes @ ..=2880 => format!("{} hours", minutes / 60),
        minutes => format!("{} days", minutes / 1440),
    }
}

/// What is wrong with a log that was not wrong with it before an event came – with the event itself, or with its
/// device's chain: a fork, when it was signed on top of an older log.
fn new_problem<'a>(before: &Verifier, after: &'a Verifier) -> Option<&'a str> {
    after.problems().iter().find(|p| !before.problems().contains(p)).map(|p| p.text.as_str())
}

/// Signs `payload` with the server's key into `refs/plektaro/log`, if the work takes it from the server. Its id.
pub fn server_sign(repo: &Path, server: &mut Device, payload: &Payload) -> Result<String, AppError> {
    sign_taken(repo, server, payload, "Record an event of the server", |_, _| Ok(()))
}

/// The log of `work` with `payload` signed on top, the event's id, and what the verifier says – if the work takes it.
fn signed_on_top(
    work: &LocalWork,
    device: &mut Device,
    payload: &Payload,
) -> Result<(WorkLog, EventHash, Verifier), AppError> {
    let mut log = work.log.clone();
    let id = device.write(&mut log, now_ms(), payload).map_err(|e| AppError::Work(e.to_string()))?;
    let verifier = Verifier::new(&log);
    match new_problem(&work.verifier, &verifier) {
        Some(problem) => {
            let clock = match work.log.ahead(now_ms()).is_empty() {
                true => "",
                false => " (the log has events dated ahead of this device's clock: is it behind?)",
            };
            Err(AppError::Record(format!("the work does not take it from this key: {problem}{clock}")))
        }
        None => Ok((log, id, verifier)),
    }
}

/// Signs `payload` with this device's key on top of `work`'s log without writing it there: the record in canonical
/// JSON, for a server to add, and whose key it is.
pub(crate) fn sign_record(
    work: &LocalWork,
    device: &mut Device,
    payload: &Payload,
    check: impl Fn(&Verifier) -> Result<(), String>,
) -> Result<(String, String), AppError> {
    let key = device.key_id();
    let Some(signer) = work.verifier.holder(&key).map(str::to_owned) else {
        return Err(AppError::Record(format!(
            "this device's key is not one of the work's; who may add keys signs \
             {{\"kind\":\"key_added\",\"handle\":\"<you>\",\"device\":\"<name>\",\"public\":\"{}\"}}",
            device.public()
        )));
    };
    check(&work.verifier).map_err(AppError::Record)?;
    let (log, id, _) = signed_on_top(work, device, payload)?;
    let record = log.get(&id).expect("just written").to_canonical();
    Ok((String::from_utf8(record).expect("canonical JSON is UTF-8"), signer))
}

/// Signs `payload` with this device's key into `refs/plektaro/log`, if the work takes it – no problem the verifier
/// finds – and `check`, given the log with it and whose key it is, agrees. Its id.
pub(crate) fn sign_taken(
    repo: &Path,
    device: &mut Device,
    payload: &Payload,
    message: &str,
    check: impl Fn(&Verifier, &str) -> Result<(), String>,
) -> Result<String, AppError> {
    let key = device.key_id();
    let _held = lock_log(repo)?;
    for _ in 0..5 {
        let work = LocalWork::open(repo)?;
        if work.verifier.rules().is_none() {
            return Err(AppError::NoWork);
        }
        let (log, id, verifier) = signed_on_top(&work, device, payload)?;
        let signer = verifier.holder(&key).ok_or_else(|| AppError::Record("an unknown key".into()))?;
        check(&verifier, signer).map_err(AppError::Record)?;
        let files: Vec<_> = log.files().collect();
        match append_log(repo, work.head.as_deref(), &files, message) {
            Ok(_) => return Ok(id.to_string()),
            Err(GitError::Git(_)) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(AppError::Work("the log kept moving; the event is not recorded".into()))
}

/// Merges the log of a remote copy – fetched from `remote` into `refs/plektaro/remote-log` – into this repository's,
/// as `plk log pull` does: a server adds its `ref_update`s to the log, so a device merges before it pushes its own.
/// What was merged.
pub fn merge_remote_log(repo: &Path, remote: &str) -> Result<String, AppError> {
    let fetched = "refs/plektaro/remote-log";
    let output = plektaro_git::program()
        .arg("-C")
        .arg(repo)
        .args(["fetch", "--quiet", "--no-tags", remote, &format!("+{LOG_REF}:{fetched}")])
        // What was squashed, so that this copy can tell what was merged.
        .arg(format!("{MERGED_REFS}*:{MERGED_REFS}*"))
        .output()
        .map_err(GitError::from)?;
    if !output.status.success() {
        return Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()).into());
    }
    let Some(other) = ref_value(repo, fetched)? else { return Err(AppError::Work("the remote has no log".into())) };
    let other = other.strip_prefix("git:").unwrap_or(&other).to_owned();
    // The other copy is checked as one's own is: a log that is broken is not merged.
    let theirs = LocalWork::at(repo.to_owned(), Some(&other), None)?;
    if !theirs.broken().is_empty() {
        return Err(AppError::Work(format!("the remote's log is broken: {}", theirs.broken().join("; "))));
    }
    // Nor one older than what the heads held here name – events withheld from it, or the log rolled back
    // (RFC 0001, 10).
    let ours = LocalWork::open(repo)?;
    let lacking: Vec<String> = ours.verifier.heads().iter().flat_map(|head| head.lacking(&theirs.log)).collect();
    if !lacking.is_empty() {
        return Err(AppError::Work(format!(
            "the remote's log is older than heads held here – withheld or rolled back: {}",
            lacking.join("; ")
        )));
    }
    Ok(match merge_log(repo, &other)? {
        Merged::Nothing => "nothing new".into(),
        Merged::Forward(commit) => format!("moved forward to {commit}"),
        Merged::Union(commit) => format!("merged as {commit}"),
    })
}

/// A ref a push moves: from `old` to `new`, object ids as git writes them, all zeros for none.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

    /// Whether its moves are recorded: not those of the log itself, nor of what is kept beside it.
    fn recorded(&self) -> bool {
        self.reference != LOG_REF && !self.reference.starts_with(MERGED_REFS)
    }

    fn value(id: &str) -> Option<String> {
        (!id.bytes().all(|b| b == b'0')).then(|| format!("git:{id}"))
    }
}

/// Why a ref may not be there, whatever the work's rules say: it would show something else than what a commit's id names.
fn misleads(change: &RefChange) -> Option<String> {
    RefChange::value(&change.new)?;
    let name = &change.reference;
    if name.starts_with("refs/replace/") {
        return Some(format!("{name}: no ref here replaces one object by another"));
    }
    let short = name.strip_prefix("refs/heads/").or_else(|| name.strip_prefix("refs/tags/"))?;
    plektaro_git::browse::is_object_id(short).then(|| format!("{name}: a branch or tag is not named like a commit"))
}

/// Checks a push against the work's rules before any ref moves, as a server's pre-receive hook (RFC 0001, 11):
/// `refs/plektaro/log` only moves forward and only gains files; a protected ref moves only as an allowed
/// `ref_update` of the log – the one the push brings or one there was – says, as a fast-forward unless `force`, and
/// without merges if its history is `linear`. A repository without a work is not checked. Why not, if not.
///
/// With `server`, a move that no `ref_update` attests is allowed if the server may attest it for the pusher – as it
/// does after the push ([`post_receive`]).
pub fn pre_receive(repo: &Path, changes: &[RefChange], server: Option<&mut ServerPush>) -> Result<(), Vec<String>> {
    let fail = |error: AppError| vec![error.to_string()];
    let misleading: Vec<_> = changes.iter().filter_map(misleads).collect();
    if !misleading.is_empty() {
        return Err(misleading);
    }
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
        // What the log has already stays: refusing it now would only keep everyone from pushing.
        let now = now_ms();
        let known = match &current {
            Some(current) => LocalWork::at(repo.to_owned(), Some(current), Some(current)).map_err(fail)?,
            None => LocalWork::empty(repo),
        };
        let early = ahead(&work.log, &known, now);
        if !early.is_empty() {
            refused.extend(early);
            refused
                .push(format!("a clock set right does not change what is signed already. {GO_ON}, and sign it again"));
        }
        refused.extend(late(&work.log, &known));
        refused.extend(outdated(&work, &known));
        refused.extend(wrong_baselines(repo, &work, current.as_deref(), changes).map_err(fail)?);
    }
    let Some((_, rules)) = work.verifier.rules() else {
        return match refused.is_empty() {
            true => Ok(()),
            false => Err(refused),
        };
    };
    // Where the proposal stands that a merge on the server brings.
    let merged = server.as_ref().and_then(|s| s.proposal.as_ref()?.parse().ok());
    let merged = merged.and_then(|id| work.verifier.proposal(&id)).map(|p| p.head.clone());
    let (by_server, why_not) = match server {
        Some(server) => {
            let by = server.by();
            refused.extend(overtaken(&work, changes, now_ms()));
            let (_, attested, refused) = server_moves(work.log.clone(), &mut server.device, &by, changes);
            (attested, refused)
        }
        None => Default::default(),
    };
    for change in changes.iter().filter(|c| c.reference != LOG_REF) {
        if let Some(name) = change.reference.strip_prefix(MERGED_REFS) {
            // Copies rely on them. Whoever brings the log of a work to another server brings them, too.
            let head = RefChange::value(&change.new);
            let named = head.is_some() && work.verifier.moves().iter().any(|m| m.merges == head);
            if change.new != name || !named {
                refused.push(format!("{}: keeps a commit that was merged, and does not change", change.reference));
            }
            continue;
        }
        let server = by_server.contains(&change.reference).then_some(merged.as_deref());
        if let Err(why) = check_move(repo, &work, rules, change, server, why_not.get(&change.reference)) {
            refused.push(format!("{}: {why}", change.reference));
        }
    }
    match refused.is_empty() {
        true => Ok(()),
        false => Err(refused),
    }
}

/// What is wrong with the baselines a push brings (RFC 0003, 8): one names a ref at another commit than it stands at,
/// before or after the push – unless the log has later moves of the ref. A help for who signed it: a copy finds out
/// anyway.
fn wrong_baselines(
    repo: &Path,
    work: &LocalWork,
    before: Option<&str>,
    changes: &[RefChange],
) -> Result<Vec<String>, AppError> {
    let mut wrong = Vec::new();
    if work.verifier.baselines().next().is_none() {
        return Ok(wrong);
    }
    let before = LocalWork::at(repo.to_owned(), before, before)?;
    for baseline in work.verifier.baselines().filter(|b| !before.has(&b.event.to_string())) {
        for (reference, stand) in &baseline.refs {
            if stand.after.as_ref().and_then(|a| a.parse().ok()) != work.verifier.last_move(reference) {
                continue;
            }
            let stands = match changes.iter().find(|c| c.reference == *reference) {
                Some(change) => vec![RefChange::value(&change.old), RefChange::value(&change.new)],
                None => vec![ref_value(repo, reference)?],
            };
            if !stands.iter().any(|s| s.as_ref() == Some(&stand.at)) {
                let stands = stands.last().cloned().flatten().unwrap_or_else(|| "nothing".into());
                wrong.push(format!(
                    "the baseline {} says {reference} stands at {}, but it stands at {stands}",
                    baseline.event, stand.at
                ));
            }
        }
    }
    Ok(wrong)
}

fn check_move(
    repo: &Path,
    work: &LocalWork,
    rules: &RuleSet,
    change: &RefChange,
    // Allowed as a move the server signs – as a merge of this head, if it is one.
    by_server: Option<Option<&str>>,
    server_why: Option<&String>,
) -> Result<(), String> {
    let Some(protect) = rules.protection(&change.reference) else { return Ok(()) };
    let (from, to) = (RefChange::value(&change.old), RefChange::value(&change.new));
    let mut reasons = Vec::new();
    let mut allowed = false;
    // A merge is allowed for what its proposal is: it brings that and nothing else.
    let holds = |from: Option<&str>, to: Option<&str>, merges: Option<&str>| match merges
        .map(|head| brings_only(repo, from, to, head))
    {
        None | Some(Ok(true)) => Ok(()),
        Some(Ok(false)) => Err(NOT_ITS_MERGE.to_owned()),
        Some(Err(error)) => Err(error.to_string()),
    };
    let move_holds = |m: &RefMove| holds(m.from.as_deref(), m.to.as_deref(), m.merges.as_deref());
    for m in work.verifier.moves().iter().filter(|m| m.reference == change.reference && m.from == from && m.to == to) {
        match m.allowed.clone().and_then(|()| move_holds(m)) {
            Ok(()) => allowed = true,
            Err(why) => reasons.push(why),
        }
    }
    // Or several moves, signed one by one and pushed at once.
    if !allowed && let Some(way) = work.verifier.way(&change.reference, from.as_deref(), to.as_deref()) {
        allowed = way.len() > 1
            && way.iter().all(|m| match move_holds(m) {
                Ok(()) => true,
                Err(why) => {
                    reasons.push(why);
                    false
                }
            });
    }
    if !allowed && let Some(merges) = by_server {
        match holds(from.as_deref(), to.as_deref(), merges) {
            Ok(()) => allowed = true,
            Err(why) => reasons.push(why),
        }
    }
    if !allowed {
        return Err(match reasons.is_empty() {
            true => format!(
                "protected, and you may not move it from {} to {}{} (or push a signed ref_update in {LOG_REF} with it: plektaro sign-ref)",
                from.as_deref().unwrap_or("nothing"),
                to.as_deref().unwrap_or("nothing"),
                server_why.map(|why| format!(": {why}")).unwrap_or_default(),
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

/// The tree without files, in repositories with SHA-256: as the source of attributes, it has none.
const EMPTY_TREE: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

const NOT_ITS_MERGE: &str = "it is not the merge of its proposal and nothing else (after conflicts, merge the base into \
                             the branch first)";

/// Whether a move brings the commit `head` into the ref and nothing else (all `git:…`): its files are those of a merge
/// without conflicts, and at most one commit is new beside those of `head` – the merge, or all of them squashed. An
/// error if the repository lacks commits, so that it cannot be told.
fn brings_only(repo: &Path, from: Option<&str>, to: Option<&str>, head: &str) -> Result<bool, GitError> {
    if to == Some(head) {
        return Ok(true);
    }
    let (Some(from), Some(to)) = (from, to) else { return Ok(false) };
    let [from, to, head] = [from, to, head].map(|id| id.strip_prefix("git:").unwrap_or(id));
    // The same answer everywhere: whoever asks may have set how git merges.
    let git = |args: &[&str]| {
        plektaro_git::program()
            .arg(format!("--attr-source={EMPTY_TREE}"))
            .args(merge::SETTINGS)
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
            .output()
    };
    let read = |args: &[&str]| -> Result<String, GitError> {
        let output = git(args)?;
        match output.status.success() {
            true => Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
            false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
        }
    };
    // It would end the history early, and so hide commits.
    if read(&["rev-parse", "--is-shallow-repository"])? != "false" {
        return Err(GitError::Git("the copy is shallow: git fetch --unshallow".into()));
    }
    for commit in [from, to, head] {
        read(&["cat-file", "-e", &format!("{commit}^{{commit}}")]).map_err(|_| {
            GitError::Git(format!("this copy lacks the commit {commit} – plk log pull brings those that were squashed"))
        })?;
    }
    let new = read(&["rev-list", "--count", to, &format!("^{from}"), &format!("^{head}"), "--"])?;
    if new != "1" {
        return Ok(false);
    }
    let merged = git(&["merge-tree", "--write-tree", "--no-messages", from, head])?;
    match merged.status.code() {
        Some(0) => {
            let tree = read(&["rev-parse", "--verify", &format!("{to}^{{tree}}")])?;
            Ok(String::from_utf8_lossy(&merged.stdout).trim() == tree)
        }
        Some(1) => Ok(false),
        _ => Err(GitError::Git(String::from_utf8_lossy(&merged.stderr).trim().to_owned())),
    }
}

fn has_merges(repo: &Path, old: &str, new: &str) -> Result<bool, GitError> {
    let output = plektaro_git::program()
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

pub(crate) fn now_ms() -> u64 {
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
/// key that is there. The file appears whole or not at all – written beside it and linked into place – so that of two
/// programs making it at once (two instances of a server), one wins and the other, like every reader, finds it complete.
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
    let name = file.file_name().and_then(|name| name.to_str()).unwrap_or("key");
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let partial = file.with_file_name(format!(".{name}.{}-{nanos}", std::process::id()));
    let written = options.open(&partial).and_then(|mut handle| {
        handle.write_all(format!("{hex}\n").as_bytes())?;
        handle.sync_all()
    });
    // A hard link, unlike a rename, never replaces what is there.
    let linked = written.and_then(|()| std::fs::hard_link(&partial, file));
    let _ = std::fs::remove_file(&partial);
    match linked {
        Ok(()) => Ok(device),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(AppError::Work(format!("{} exists – a device keeps its key", file.display())))
        }
        Err(error) => Err(GitError::from(error).into()),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_brings_its_proposal_and_nothing_else() {
        let repo = std::env::temp_dir().join(format!("plektaro-brings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
                .args(args)
                .current_dir(&repo)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        // A commit that writes `file`, on top of what is checked out.
        let commit = |file: &str, text: &str| {
            std::fs::write(repo.join(file), text).unwrap();
            git(&["add", "."]);
            git(&["commit", "-q", "-m", file]);
            git(&["rev-parse", "HEAD"])
        };
        git(&["init", "-q", "--object-format=sha256"]);
        let first = commit("a", "1");
        commit("b", "1");
        let head = commit("b", "2");
        git(&["checkout", "-q", &first]);
        let base = commit("c", "1");
        let brings = |old: &str, new: &str| {
            let [old, new] = [old, new].map(|id| format!("git:{id}"));
            brings_only(&repo, Some(&old), Some(&new), &format!("git:{head}")).unwrap()
        };
        let tree = git(&["merge-tree", "--write-tree", &base, &head]);
        let merge = git(&["commit-tree", &tree, "-p", &base, "-p", &head, "-m", "Merge"]);
        let squash = git(&["commit-tree", &tree, "-p", &base, "-m", "Squash"]);
        assert!(brings(&base, &merge) && brings(&base, &squash) && brings(&first, &head));

        // Other files, or none of them; something on top; a commit beside those of the head.
        git(&["checkout", "-q", &merge]);
        let more = commit("d", "1");
        let changed = git(&["commit-tree", &format!("{more}^{{tree}}"), "-p", &base, "-p", &head, "-m", "Merge"]);
        let nothing = git(&["commit-tree", &format!("{base}^{{tree}}"), "-p", &base, "-p", &head, "-m", "Merge"]);
        let beside = git(&["commit-tree", &tree, "-p", &squash, "-p", &head, "-m", "Merge"]);
        for wrong in [&more, &changed, &nothing, &beside] {
            assert!(!brings(&base, wrong));
        }
        // Whatever the person who checks has set or replaced; without all commits, there is no answer.
        git(&["config", "merge.renames", "false"]);
        git(&["replace", &changed, &merge]);
        assert!(!brings(&base, &changed));
        git(&["checkout", "-q", &first]);
        let lines = commit("a", "one\ntwo\nthree\nfour\n");
        git(&["mv", "a", "moved"]);
        git(&["commit", "-q", "-m", "Rename"]);
        let renamed = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", &lines]);
        let edited = commit("a", "one\ntwo\nthree\nfour\nfive\n");
        let tree_of_rename = git(&["-c", "merge.renames=true", "merge-tree", "--write-tree", &edited, &renamed]);
        let merged = git(&["commit-tree", &tree_of_rename, "-p", &edited, "-p", &renamed, "-m", "Merge"]);
        let [from, to, of] = [&edited, &merged, &renamed].map(|id| format!("git:{id}"));
        assert!(brings_only(&repo, Some(&from), Some(&to), &of).unwrap());
        let absent = format!("git:{}", "1".repeat(64));
        let why = brings_only(&repo, Some(&from), Some(&to), &absent).unwrap_err().to_string();
        assert!(why.contains("this copy lacks the commit 1111"), "{why}");

        // The proposal is merged already: another commit is not its merge.
        assert!(!brings(&merge, &more));
        // Conflicts are resolved on the branch.
        git(&["checkout", "-q", &first]);
        let other = commit("b", "3");
        let resolved = git(&["commit-tree", &tree, "-p", &other, "-p", &head, "-m", "Merge"]);
        assert!(!brings(&other, &resolved));
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A work in a bare repository, founded by ada, with sam in it, as of an hour ago.
    fn founded(name: &str) -> (PathBuf, PathBuf, WorkLog, Device, Device) {
        let root = std::env::temp_dir().join(format!("plektaro-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("ada/notes.git");
        std::fs::create_dir_all(&repo).unwrap();
        let init = ["init", "-q", "--bare", "--object-format=sha256"];
        assert!(std::process::Command::new("git").args(init).arg(&repo).status().unwrap().success());
        let (mut ada, sam) = (Device::from_seed([1; 32]), Device::from_seed([2; 32]));
        let mut log = WorkLog::new();
        for event in [
            serde_json::json!({"kind": "work", "name": "notes",
                "founders": [{"handle": "ada", "device": "laptop", "public": ada.public()}],
                "rules": {"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
                    "groups": {"maintainers": ["ada"]}}}),
            serde_json::json!({"kind": "person", "handle": "sam"}),
            serde_json::json!({"kind": "key_added", "handle": "sam", "device": "laptop", "public": sam.public()}),
        ] {
            ada.write(&mut log, now_ms() - 3_600_000, &serde_json::from_value(event).unwrap()).unwrap();
        }
        append_log(&repo, None, &log.files().collect::<Vec<_>>(), "Found").unwrap();
        (root, repo, log, ada, sam)
    }

    fn review() -> Payload {
        let head = format!("git:{}", "1".repeat(64));
        serde_json::from_value(serde_json::json!({"kind": "review", "head": head, "verdict": "comment"})).unwrap()
    }

    #[test]
    fn a_server_takes_nothing_dated_far_ahead() {
        let (root, repo, mut log, mut ada, mut sam) = founded("ahead");
        let repositories = Repositories::open(&root).unwrap();
        let record = |log: &WorkLog, id: EventHash| log.get(&id).unwrap().to_canonical();
        let add = |record: &[u8]| add_record(&repo, record, |_, _, _| Ok(())).map_err(|e| e.to_string());
        let files = |log: &WorkLog| log.files().collect::<Vec<_>>();
        for (ahead, said) in [(90 * 60_000, "90 minutes ahead"), (400 * 86_400_000, "400 days ahead")] {
            let mut trial = log.clone();
            let id = sam.write(&mut trial, now_ms() + ahead, &review()).unwrap();
            let refused = add(&record(&trial, id)).unwrap_err();
            assert!(
                refused.contains(said) && refused.contains("that of the device") && refused.contains(" UTC"),
                "{refused}"
            );
            sam = Device::from_seed([2; 32]);
        }
        // What a clock may be off is taken.
        let id = sam.write(&mut log, now_ms() + AHEAD_MS - 60_000, &review()).unwrap();
        add(&record(&log, id)).unwrap();

        // The same with a push of the log – and with a repository that is brought.
        let before = log_head(&repo).unwrap().unwrap();
        check_brought(&repo).unwrap();
        assert!(dated_ahead(&repositories).unwrap().is_empty());
        sam.write(&mut log, now_ms() + 400 * 86_400_000, &review()).unwrap();
        append_log(&repo, Some(&before), &files(&log), "False").unwrap();
        let after = log_head(&repo).unwrap().unwrap();
        assert!(check_brought(&repo).unwrap_err().to_string().contains("400 days ahead"));
        let set = |to: &str| {
            let args = ["update-ref", LOG_REF, to];
            assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap().success());
        };
        let push = |old: &str, new: &str| {
            pre_receive(&repo, &[RefChange { old: old.into(), new: new.into(), reference: LOG_REF.into() }], None)
        };
        set(&before);
        let refused = push(&before, &after).unwrap_err();
        assert!(refused.len() == 2 && refused[0].contains("400 days ahead"), "{refused:?}");
        assert!(refused[1].contains("git update-ref"), "says the way out: {refused:?}");

        // A log that an earlier version let it into goes on: what is signed now has the true time.
        set(&after);
        let told = dated_ahead(&repositories).unwrap();
        assert!(told.len() == 1 && told[0].contains("the log of ada/notes: 1 event is dated ahead"), "{told:?}");
        assert!(!told[0].contains("the server itself"));
        let id = ada.write(&mut log, now_ms(), &review()).unwrap();
        assert!(log.get(&id).unwrap().event().time.wall_ms <= now_ms() + AHEAD_MS);
        append_log(&repo, Some(&after), &files(&log), "True").unwrap();
        let last = log_head(&repo).unwrap().unwrap();
        set(&after);
        push(&after, &last).unwrap();
        set(&last);

        // The server's own clock falls back: what it signed before says so.
        let mut server = Device::from_seed([3; 32]);
        let key =
            serde_json::json!({"kind": "key_added", "handle": "work", "device": "server", "public": server.public()});
        ada.write(&mut log, now_ms(), &serde_json::from_value(key).unwrap()).unwrap();
        server.write(&mut log, now_ms() + 3_600_000, &review()).unwrap();
        append_log(&repo, Some(&last), &files(&log), "Of the server").unwrap();
        assert!(dated_ahead(&repositories).unwrap()[0].contains("the server itself signed events with a later time"));
        let mut trial = log.clone();
        let id = sam.write(&mut trial, now_ms() + 3_600_000, &review()).unwrap();
        let refused = add(&record(&trial, id)).unwrap_err();
        assert!(refused.contains("the server itself signed events with a later time"), "{refused}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_server_takes_no_record_of_a_revoked_key_whatever_its_time() {
        for (name, over) in [
            ("revoked", serde_json::json!({"kind": "key_revoked", "key": "", "reason": "lost"})),
            ("left", serde_json::json!({"kind": "person_left", "handle": "sam"})),
        ] {
            let (root, repo, mut log, mut ada, mut sam) = founded(name);
            let mut over = over;
            if name == "revoked" {
                over["key"] = sam.key_id().to_string().into();
            }
            // Signed before the end, but not seen by the server until after it.
            let mut trial = log.clone();
            let id = sam.write(&mut trial, now_ms() - 1_800_000, &review()).unwrap();
            let record = trial.get(&id).unwrap().to_canonical();
            ada.write(&mut log, now_ms(), &serde_json::from_value(over).unwrap()).unwrap();
            let head = log_head(&repo).unwrap();
            append_log(&repo, head.as_deref(), &log.files().collect::<Vec<_>>(), "Over").unwrap();
            let refused = add_record(&repo, &record, |_, _, _| Ok(())).err().unwrap().to_string();
            assert!(refused.contains("sam"), "{refused}");

            // With a push of the log neither – but what comes together with the end of the key is.
            let over = log_head(&repo).unwrap().unwrap();
            log.insert(&record).unwrap();
            append_log(&repo, Some(&over), &log.files().collect::<Vec<_>>(), "Late").unwrap();
            let late = log_head(&repo).unwrap().unwrap();
            let push = |old: &str| {
                pre_receive(&repo, &[RefChange { old: old.into(), new: late.clone(), reference: LOG_REF.into() }], None)
            };
            let set = |to: &str| {
                let args = ["update-ref", LOG_REF, to];
                assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap().success());
            };
            set(&over);
            let refused = push(&over).unwrap_err();
            assert!(refused.len() == 1 && refused[0].starts_with("1 event signed by"), "{refused:?}");
            set(head.as_deref().unwrap());
            push(head.as_deref().unwrap()).unwrap();
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// A work whose maintainers are ada and sam, each alone, until ada takes sam out; main is protected. With its commits,
    /// each on top of the one before, and the log as the server has it.
    struct Changed {
        root: PathBuf,
        repo: PathBuf,
        log: WorkLog,
        ada: Device,
        sam: Device,
        commits: Vec<String>,
        /// When sam was taken out.
        out: u64,
    }

    fn event(json: serde_json::Value) -> Payload {
        serde_json::from_value(json).unwrap()
    }

    fn git_in(repo: &Path, args: &[&str]) -> String {
        let mut git = std::process::Command::new("git");
        git.args(["-c", "user.name=T", "-c", "user.email=t@example.org", "-C"]).arg(repo).args(args);
        let output = git.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    impl Changed {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("plektaro-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let repo = root.join("ada/notes.git");
            std::fs::create_dir_all(&repo).unwrap();
            git_in(&repo, &["init", "-q", "--bare", "--object-format=sha256"]);
            let tree = git_in(&repo, &["write-tree"]);
            let mut commits = vec![git_in(&repo, &["commit-tree", &tree, "-m", "0"])];
            for n in 1..4 {
                let parent = commits[n - 1].clone();
                commits.push(git_in(&repo, &["commit-tree", &tree, "-p", &parent, "-m", &n.to_string()]));
            }
            git_in(&repo, &["update-ref", "refs/heads/main", &commits[0]]);
            let (mut ada, sam) = (Device::from_seed([1; 32]), Device::from_seed([2; 32]));
            let rules = |who: &[&str]| {
                serde_json::json!({"rules": {"group": "m"}, "members": {"group": "m"}, "groups": {"m": who},
                    "protect": [{"refs": "refs/heads/main", "push": {"group": "m"}}]})
            };
            let start = now_ms() - 3_600_000;
            let mut log = WorkLog::new();
            let founders = serde_json::json!([{"handle": "ada", "device": "d", "public": ada.public()},
                {"handle": "sam", "device": "d", "public": sam.public()}]);
            let genesis =
                serde_json::json!({"kind": "work", "name": "n", "founders": founders, "rules": rules(&["ada", "sam"])});
            let first = ada.write(&mut log, start, &event(genesis)).unwrap();
            let main = serde_json::json!({"kind": "ref_update", "ref": "refs/heads/main", "from": null,
                "to": format!("git:{}", commits[0])});
            ada.write(&mut log, start + 1_000, &event(main)).unwrap();
            let out = start + 1_800_000;
            let without = serde_json::json!({"kind": "rules", "version": 2, "replaces": first, "set": rules(&["ada"])});
            let without = ada.write(&mut log, out, &event(without)).unwrap();
            ada.write(&mut log, out, &event(serde_json::json!({"kind": "rules_approval", "rules": without}))).unwrap();
            append_log(&repo, None, &log.files().collect::<Vec<_>>(), "Found").unwrap();
            Changed { root, repo, log, ada, sam, commits, out }
        }

        /// What the server says to a push of main to the commit `to`, if given, with a log that has `events`, each signed by
        /// sam's own program at its time, whatever the log says.
        fn push(&mut self, to: Option<usize>, events: &[(u64, serde_json::Value)]) -> Result<(), Vec<String>> {
            // A program of one's own leaves out what it does not want to follow: here, all that came later.
            let mut before = WorkLog::new();
            for (_, signed) in self.log.records().filter(|(_, s)| s.event().time.wall_ms < self.out) {
                before.insert(&signed.to_canonical()).unwrap();
            }
            for (at, json) in events {
                self.sam.write(&mut before, *at, &event(json.clone())).unwrap();
            }
            self.sam = Device::from_seed([2; 32]);
            let mut log = self.log.clone();
            log.merge(&before).unwrap();
            self.brought(to, &log)
        }

        fn brought(&self, to: Option<usize>, log: &WorkLog) -> Result<(), Vec<String>> {
            let old = log_head(&self.repo).unwrap().unwrap();
            append_log(&self.repo, Some(&old), &log.files().collect::<Vec<_>>(), "Brought").unwrap();
            let new = log_head(&self.repo).unwrap().unwrap();
            git_in(&self.repo, &["update-ref", LOG_REF, &old]);
            let mut changes = vec![RefChange { old, new, reference: LOG_REF.into() }];
            changes.extend(to.map(|to| RefChange {
                old: self.commits[0].clone(),
                new: self.commits[to].clone(),
                reference: "refs/heads/main".into(),
            }));
            pre_receive(&self.repo, &changes, None)
        }

        fn moved(&self, to: usize) -> serde_json::Value {
            serde_json::json!({"kind": "ref_update", "ref": "refs/heads/main", "from": format!("git:{}", self.commits[0]),
                "to": format!("git:{}", self.commits[to])})
        }
    }

    #[test]
    fn what_the_rules_took_from_someone_is_not_had_back_by_an_earlier_time() {
        let mut work = Changed::new("backdated");
        let early = work.out - 60_000;
        // Now, sam may not move main; and not with the time when sam could either – nor leave that in the log for later.
        let moved = work.moved(1);
        assert!(work.push(Some(1), &[(now_ms(), moved.clone())]).is_err());
        let refused = work.push(Some(1), &[(early, moved.clone())]);
        assert!(refused.is_err(), "main moved by rules that are no longer in force");
        assert!(
            work.push(None, &[(early, moved)]).is_err(),
            "the log says it moved by rules that are no longer in force"
        );

        // Rules of one's own instead of those that took the right.
        let first = work.log.events().ordered()[0].0;
        let own = serde_json::json!({"kind": "rules", "version": 2, "replaces": first, "set": {"rules": {"group": "m"},
            "members": {"group": "m"}, "groups": {"m": ["sam"]}}});
        let mut copy = WorkLog::new();
        copy.insert(&work.log.get(&first).unwrap().to_canonical()).unwrap();
        let id = Device::from_seed([2; 32]).write(&mut copy, early, &event(own.clone())).unwrap();
        let agreed = serde_json::json!({"kind": "rules_approval", "rules": id});
        assert!(work.push(None, &[(early, own), (early + 1, agreed)]).is_err(), "the rules in force are replaced");

        // A key of the work, or a person, from someone who may no longer add any.
        let public = Device::from_seed([9; 32]).public();
        let key = serde_json::json!({"kind": "key_added", "handle": "work", "device": "d", "public": public});
        assert!(work.push(None, &[(early, key)]).is_err(), "a key of the work");
        assert!(
            work.push(None, &[(early, serde_json::json!({"kind": "person", "handle": "eve"}))]).is_err(),
            "a person"
        );

        // What needs no right is taken, signed offline yesterday or now; and ada goes on.
        let comment = serde_json::to_value(review()).unwrap();
        work.push(None, &[(early, comment.clone())]).unwrap();
        let (moved, mut log) = (work.moved(1), work.log.clone());
        work.ada.write(&mut log, now_ms(), &event(moved)).unwrap();
        work.brought(Some(1), &log).unwrap();
        std::fs::remove_dir_all(&work.root).unwrap();
    }

    /// Writes the log as the server has it now.
    fn kept(work: &Changed) {
        let head = log_head(&work.repo).unwrap();
        append_log(&work.repo, head.as_deref(), &work.log.files().collect::<Vec<_>>(), "Kept").unwrap();
    }

    /// The server's log up to `until`, as a copy that leaves out the rest.
    fn up_to(work: &Changed, until: u64) -> WorkLog {
        let mut before = WorkLog::new();
        for (_, signed) in work.log.records().filter(|(_, s)| s.event().time.wall_ms <= until) {
            before.insert(&signed.to_canonical()).unwrap();
        }
        before
    }

    #[test]
    fn a_move_before_the_protection_names_no_proposal_in_vain() {
        let mut work = Changed::new("names-a-proposal");
        // Main was open until now: whoever is in no group moves it only as the merge of a proposal that ada approved.
        let open = work.out + 60_000;
        for (version, at, protect) in [
            (3, open, serde_json::json!([])),
            (
                4,
                open + 1_200_000,
                serde_json::json!([{"refs": "refs/heads/main",
                "reviews": {"group": "m", "threshold": 1}}]),
            ),
        ] {
            let replaces = *Verifier::new(&work.log).rules().unwrap().0;
            let set = serde_json::json!({"rules": {"group": "m"}, "members": {"group": "m"}, "groups": {"m": ["ada"]},
                "protect": protect});
            let set = serde_json::json!({"kind": "rules", "version": version, "replaces": replaces, "set": set});
            let id = work.ada.write(&mut work.log, at, &event(set)).unwrap();
            work.ada
                .write(&mut work.log, at, &event(serde_json::json!({"kind": "rules_approval", "rules": id})))
                .unwrap();
        }
        // Of another device of sam's: one alone would fork its chain.
        let public = Device::from_seed([6; 32]).public();
        let key = serde_json::json!({"kind": "key_added", "handle": "sam", "device": "e", "public": public});
        work.sam.write(&mut work.log, open + 500, &event(key)).unwrap();
        let head = format!("git:{}", work.commits[1]);
        let proposal = serde_json::json!({"kind": "proposal", "title": "t", "into": "refs/heads/main", "from": "refs/heads/topic", "head": head});
        let proposal = work.sam.write(&mut work.log, open + 300_000, &event(proposal)).unwrap();
        let approve = serde_json::json!({"kind": "review", "proposal": proposal, "head": head, "verdict": "approve"});
        work.ada.write(&mut work.log, open + 1_300_000, &event(approve)).unwrap();
        kept(&work);
        // Something else than the proposal, with a time when main was open – after the proposal, and before it.
        for at in [open + 400_000, open + 1_000] {
            let mut moved = work.moved(2);
            moved["proposal"] = proposal.to_string().into();
            let mut log = up_to(&work, at);
            Device::from_seed([6; 32]).write(&mut log, at, &event(moved)).unwrap();
            log.merge(&work.log).unwrap();
            let verifier = Verifier::new(&log);
            let to = Some(format!("git:{}", work.commits[2]));
            let taken = verifier.moves().iter().any(|m| m.to == to && m.allowed.is_ok());
            assert!(taken, "allowed at its time: {:?}", verifier.problems());
            let refused = work.brought(Some(2), &log).expect_err("main moved to what nobody approved").join("; ");
            assert!(refused.contains("names a proposal"), "{refused}");
        }
        std::fs::remove_dir_all(&work.root).unwrap();
    }

    #[test]
    fn a_restored_server_takes_the_newer_log() {
        let mut work = Changed::new("restored");
        let server = Device::from_seed([3; 32]);
        for json in [
            serde_json::json!({"kind": "person", "handle": "lin"}),
            serde_json::json!({"kind": "key_added", "handle": "lin", "device": "d", "public": Device::from_seed([5; 32]).public()}),
            serde_json::json!({"kind": "key_added", "handle": "work", "device": "s", "public": server.public()}),
        ] {
            work.ada.write(&mut work.log, work.out + 1_000, &event(json)).unwrap();
        }
        let set = serde_json::json!({"rules": {"group": "m"}, "members": {"group": "m"}, "groups": {"m": ["ada"], "w": ["lin"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "w"}}]});
        let replaces = *Verifier::new(&work.log).rules().unwrap().0;
        let set = serde_json::json!({"kind": "rules", "version": 3, "replaces": replaces, "set": set});
        let id = work.ada.write(&mut work.log, work.out + 2_000, &event(set)).unwrap();
        let agreed = serde_json::json!({"kind": "rules_approval", "rules": id});
        work.ada.write(&mut work.log, work.out + 2_000, &event(agreed)).unwrap();
        // The backup is from here. After it, lin moved main and left.
        kept(&work);
        let mut log = work.log.clone();
        let mut moved = work.moved(1);
        moved["by"] = "lin".into();
        Device::from_seed([3; 32]).write(&mut log, work.out + 10_000, &event(moved)).unwrap();
        let left = serde_json::json!({"kind": "person_left", "handle": "lin"});
        Device::from_seed([1; 32]).write(&mut log, work.out + 20_000, &event(left.clone())).unwrap();
        work.brought(Some(1), &log).unwrap();

        // A server that knows of the leaving takes no move by lin from before it.
        work.ada.write(&mut work.log, work.out + 20_000, &event(left)).unwrap();
        kept(&work);
        log.merge(&work.log).unwrap();
        let refused = work.brought(Some(1), &log).expect_err("lin had left").join("; ");
        assert!(refused.contains("lin is no person of the work"), "{refused}");
        std::fs::remove_dir_all(&work.root).unwrap();
    }

    #[test]
    fn nobody_undoes_what_they_signed_by_an_earlier_end_of_their_key() {
        let mut work = Changed::new("undone");
        let key = serde_json::json!({"kind": "key_added", "handle": "sam", "device": "e", "public": Device::from_seed([6; 32]).public()});
        work.sam.write(&mut work.log, work.out + 1_000, &event(key)).unwrap();
        let comment = serde_json::to_value(review()).unwrap();
        work.sam.write(&mut work.log, work.out + 900_000, &event(comment)).unwrap();
        kept(&work);
        let revoke = |reason: &str| serde_json::json!({"kind": "key_revoked", "key": Device::from_seed([2; 32]).key_id(), "reason": reason});
        let mut log = up_to(&work, work.out + 1_000);
        Device::from_seed([6; 32]).write(&mut log, work.out + 2_000, &event(revoke("retired"))).unwrap();
        log.merge(&work.log).unwrap();
        assert!(work.brought(None, &log).is_err(), "what sam signed is undone");

        // Revoked as compromised, a key does not become a lost one by an earlier time.
        work.ada.write(&mut work.log, work.out + 1_000_000, &event(revoke("compromised"))).unwrap();
        kept(&work);
        let mut log = up_to(&work, work.out + 900_000);
        Device::from_seed([6; 32]).write(&mut log, work.out + 950_000, &event(revoke("lost"))).unwrap();
        log.merge(&work.log).unwrap();
        assert!(work.brought(None, &log).is_err(), "compromised became lost");

        std::fs::remove_dir_all(&work.root).unwrap();

        // Nor does one that was revoked as compromised with a time far ahead.
        let mut work = Changed::new("undone-ahead");
        let public = Device::from_seed([6; 32]).public();
        let key = serde_json::json!({"kind": "key_added", "handle": "sam", "device": "e", "public": public});
        work.sam.write(&mut work.log, work.out + 1_000, &event(key)).unwrap();
        work.ada.write(&mut work.log, now_ms() + 365 * 86_400_000, &event(revoke("compromised"))).unwrap();
        kept(&work);
        let mut log = work.log.clone();
        Device::from_seed([6; 32]).write(&mut log, now_ms(), &event(revoke("lost"))).unwrap();
        assert!(work.brought(None, &log).is_err(), "compromised became lost");
        std::fs::remove_dir_all(&work.root).unwrap();
    }

    #[test]
    fn rules_dated_ahead_hold_for_what_the_server_signs() {
        let mut work = Changed::new("rules-ahead");
        let server = Device::from_seed([3; 32]);
        let key = serde_json::json!({"kind": "key_added", "handle": "work", "device": "s", "public": server.public()});
        work.ada.write(&mut work.log, now_ms(), &event(key)).unwrap();
        let rules = |who: &[&str]| {
            serde_json::json!({"rules": {"group": "m"}, "members": {"group": "m"}, "groups": {"m": who},
                "protect": [{"refs": "refs/heads/main", "push": {"group": "m"}}]})
        };
        // Sam is back – and out again, by rules that a version before 0.3.1 took with a time a year ahead.
        for (version, who, at) in [(3, &["ada", "sam"][..], now_ms()), (4, &["ada"][..], now_ms() + 365 * 86_400_000)] {
            let replaces = *Verifier::new(&work.log).rules().unwrap().0;
            let set = serde_json::json!({"kind": "rules", "version": version, "replaces": replaces, "set": rules(who)});
            let id = work.ada.write(&mut work.log, at, &event(set)).unwrap();
            work.ada
                .write(&mut work.log, at, &event(serde_json::json!({"kind": "rules_approval", "rules": id})))
                .unwrap();
        }
        let head = log_head(&work.repo).unwrap();
        append_log(&work.repo, head.as_deref(), &work.log.files().collect::<Vec<_>>(), "Later").unwrap();
        assert!(LocalWork::open(&work.repo).unwrap().dated_ahead().unwrap().contains("among them: rules"));
        let push = |pusher: &str| {
            let mut push =
                ServerPush { device: Device::from_seed([3; 32]), pusher: Some(pusher.into()), proposal: None };
            let [old, new] = [0, 1].map(|n| work.commits[n].clone());
            pre_receive(&work.repo, &[RefChange { old, new, reference: "refs/heads/main".into() }], Some(&mut push))
        };
        assert!(push("sam").is_err(), "sam moves main again by the rules before");
        push("ada").unwrap();
        std::fs::remove_dir_all(&work.root).unwrap();
    }

    #[test]
    fn a_revocation_is_taken_though_events_of_the_key_come_after_it() {
        let mut work = Changed::new("revoked-late");
        let comment = serde_json::to_value(review()).unwrap();
        work.sam.write(&mut work.log, now_ms(), &event(comment)).unwrap();
        let head = log_head(&work.repo).unwrap();
        append_log(&work.repo, head.as_deref(), &work.log.files().collect::<Vec<_>>(), "A comment").unwrap();
        // Ada signed it on a copy without the comment, with a clock a little behind.
        let mut before = WorkLog::new();
        for (_, signed) in work.log.records().filter(|(_, s)| s.event().time.wall_ms <= work.out) {
            before.insert(&signed.to_canonical()).unwrap();
        }
        let revoked = serde_json::json!({"kind": "key_revoked", "key": work.sam.key_id(), "reason": "compromised"});
        Device::from_seed([1; 32]).write(&mut before, now_ms() - 60_000, &event(revoked)).unwrap();
        let mut log = work.log.clone();
        log.merge(&before).unwrap();
        work.brought(None, &log).unwrap();
        std::fs::remove_dir_all(&work.root).unwrap();
    }

    #[test]
    fn a_server_whose_clock_fell_back_leaves_no_gap() {
        let mut work = Changed::new("fell-back");
        let mut server = Device::from_seed([3; 32]);
        let key = serde_json::json!({"kind": "key_added", "handle": "work", "device": "s", "public": server.public()});
        work.ada.write(&mut work.log, now_ms(), &event(key)).unwrap();
        let mut moved = work.moved(1);
        moved["by"] = "ada".into();
        server.write(&mut work.log, now_ms() + 3_600_000, &event(moved)).unwrap();
        let head = log_head(&work.repo).unwrap();
        append_log(&work.repo, head.as_deref(), &work.log.files().collect::<Vec<_>>(), "Later").unwrap();
        let [old, new] = [1, 2].map(|n| work.commits[n].clone());
        git_in(&work.repo, &["update-ref", "refs/heads/main", &old]);
        let mut push = ServerPush { device: server, pusher: Some("ada".into()), proposal: None };
        let refused =
            pre_receive(&work.repo, &[RefChange { old, new, reference: "refs/heads/main".into() }], Some(&mut push));
        assert!(refused.as_ref().is_err_and(|why| why.join(" ").contains("clock")), "{refused:?}");
        std::fs::remove_dir_all(&work.root).unwrap();
    }
}
