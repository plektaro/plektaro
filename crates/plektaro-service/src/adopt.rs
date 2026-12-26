// SPDX-License-Identifier: AGPL-3.0-or-later
//! Confirming what a repository had before its work was founded, or where a gap in the log left it (RFC 0003): a
//! `baseline` says where refs stand, and enough persons agree. Here: what there is to confirm, as a person should see it
//! before they sign, and the signing – over the log of a remote, or in this repository alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use kernoid_base::log::EventHash;
use plektaro_core::{
    events::{Payload, Stand, valid_baseline_ref},
    log::Device,
    rules::glob,
    verify::{Baseline, Outcome, Verifier},
};
use plektaro_git::{
    GitError,
    log::{LOG_REF, is_ancestor},
};

use crate::{
    AppError,
    deploy::{git, sign_and_push},
    work::{LocalWork, merge_remote_log, sign_taken},
};

/// What this copy knew of a commit before it was fetched to be confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// A ref of this copy stands there, or further on.
    Reached,
    /// The commit is here, but on no branch or tag.
    Present,
    /// It is new to this copy: whoever signs has not had it before.
    New,
}

/// Where a ref stands, as a person sees it before they sign.
#[derive(Debug, Clone)]
pub struct Standing {
    /// The ref's full name.
    pub reference: String,
    /// What it stands at, `git:…`.
    pub at: String,
    /// The last allowed move of it in the log.
    pub after: Option<String>,
    /// The commit's date, author and subject, as git has them; empty if it is no commit.
    pub commit: String,
    /// How many commits it stands for, itself included; `None` in a shallow copy, which cannot tell.
    pub commits: Option<u64>,
    /// Whether this copy knew it.
    pub known: Known,
}

/// What there is to confirm.
#[derive(Debug, Clone, Default)]
pub struct Adoption {
    /// The refs a baseline would name.
    pub refs: Vec<Standing>,
    /// Baselines that wait for more persons and name refs where they still stand, and those refs: they are not in
    /// `refs`.
    pub waiting: Vec<(EventHash, Vec<String>)>,
}

fn output(command: &mut std::process::Command) -> Result<String, AppError> {
    let output = command.output().map_err(GitError::from)?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned()),
        false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()).into()),
    }
}

/// Every ref of the remote – or of this repository, without one – and what it stands at, `git:…`.
fn refs_of(repo: &Path, remote: Option<&str>) -> Result<BTreeMap<String, String>, AppError> {
    let list = match remote {
        Some(remote) => output(git(repo).args(["ls-remote", "--refs", "--quiet", "--", remote]))?,
        None => output(git(repo).args(["for-each-ref", "--format=%(objectname)%09%(refname)"]))?,
    };
    let entry = |line: &str| line.split_once('\t').map(|(id, name)| (name.to_owned(), format!("git:{id}")));
    Ok(list.lines().filter_map(entry).collect())
}

/// Reads the refs, and brings the log of the remote here, if it has one.
fn refs_and_log(repo: &Path, remote: Option<&str>) -> Result<BTreeMap<String, String>, AppError> {
    let refs = refs_of(repo, remote)?;
    if let Some(remote) = remote.filter(|_| refs.contains_key(LOG_REF)) {
        merge_remote_log(repo, remote)?;
    }
    Ok(refs)
}

/// The branches and tags of `refs` whose moves the log does not account for, as far as rules protect them or an
/// environment takes commits from them – with `all`, any.
fn open_refs<'a>(
    verifier: &'a Verifier,
    refs: &'a BTreeMap<String, String>,
    all: bool,
) -> impl Iterator<Item = (&'a String, &'a String)> {
    refs.iter().filter(move |(name, at)| {
        let matters = verifier.rules().is_some_and(|(_, rules)| {
            rules.protection(name).is_some() || rules.environments.iter().any(|e| glob(&e.commits, name))
        });
        let branch_or_tag = name.starts_with("refs/heads/") || name.starts_with("refs/tags/");
        (matters || (all && branch_or_tag))
            && valid_baseline_ref(name)
            && verifier.reference(name, Some(at)).outcome != Outcome::Valid
    })
}

/// A ref the rules care for that the log does not account for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unconfirmed {
    /// Its full name.
    pub reference: String,
    /// Whether the log has allowed moves or baselines of it: then something is wrong with them, or it was moved past the
    /// log. Otherwise it was there before the rules.
    pub recorded: bool,
    /// The baseline that waits and says where it stands now, if there is one.
    pub waiting: Option<Waiting>,
}

/// A baseline that waits for more persons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    /// Its event.
    pub baseline: EventHash,
    /// How many agree.
    pub agreed: usize,
    /// How many must.
    pub threshold: u32,
}

/// The refs of this repository that the rules care for and the log does not account for. None without a work.
pub fn unconfirmed(work: &LocalWork) -> Result<Vec<Unconfirmed>, AppError> {
    let verifier = work.verifier();
    let refs = refs_of(work.repo(), None)?;
    let view = |(name, at): (&String, &String)| {
        let names_it = |b: &&Baseline| {
            !b.in_effect && b.refs.get(name).is_some_and(|s| s.at == *at && is_current(verifier, name, s))
        };
        // The one most agree to, if there are several.
        let waiting = verifier.baselines().filter(names_it).max_by_key(|b| b.agreed.len());
        Unconfirmed {
            reference: name.clone(),
            recorded: verifier.follows(name),
            waiting: waiting.map(|b| Waiting { baseline: b.event, agreed: b.agreed.len(), threshold: b.threshold }),
        }
    };
    Ok(open_refs(verifier, &refs, false).map(view).collect())
}

/// What there is to confirm: the refs `names` – or, without any, those of [`open_refs`].
pub fn to_adopt(repo: &Path, remote: Option<&str>, names: &[String], all: bool) -> Result<Adoption, AppError> {
    let refs = refs_and_log(repo, remote)?;
    let work = LocalWork::open(repo)?;
    let verifier = work.verifier();
    if verifier.rules().is_none() {
        return Err(AppError::NoWork);
    }
    let mut chosen: BTreeMap<String, String> = match names {
        [] => open_refs(verifier, &refs, all).map(|(name, at)| (name.clone(), at.clone())).collect(),
        names => {
            let mut chosen = BTreeMap::new();
            for name in names {
                let at = refs.get(name).filter(|_| valid_baseline_ref(name));
                let at = at.ok_or_else(|| AppError::Work(format!("no ref {name} to confirm (refs/heads/…)")))?;
                chosen.insert(name.clone(), at.clone());
            }
            chosen
        }
    };
    let mut waiting = Vec::new();
    for baseline in verifier.baselines().filter(|b| !b.in_effect) {
        let same = |(name, stand): (&String, &Stand)| {
            (is_current(verifier, name, stand) && chosen.get(name) == Some(&stand.at)).then(|| name.clone())
        };
        let same: Vec<String> = baseline.refs.iter().filter_map(same).collect();
        if !same.is_empty() {
            same.iter().for_each(|name| _ = chosen.remove(name));
            waiting.push((baseline.event, same));
        }
    }
    let after = |name: &String| verifier.last_move(name).map(|id| id.to_string());
    let chosen = chosen.into_iter().map(|(name, at)| (after(&name), name, at)).collect();
    Ok(Adoption { refs: look_at(repo, remote, chosen)?, waiting })
}

/// Whether the ref has not moved since the baseline's signer looked.
fn is_current(verifier: &Verifier, name: &str, stand: &Stand) -> bool {
    stand.after.as_ref().and_then(|after| after.parse().ok()) == verifier.last_move(name)
}

/// The baseline `id`, which waits, as its approver should see it. Refused if it is in effect already, or if a ref stands
/// elsewhere than it says.
pub fn pending_baseline(repo: &Path, remote: Option<&str>, id: &str) -> Result<(Baseline, Vec<Standing>), AppError> {
    let refs = refs_and_log(repo, remote)?;
    let work = LocalWork::open(repo)?;
    let baseline = waiting_baseline(work.verifier(), id).map_err(AppError::Work)?;
    let mut stands = Vec::new();
    for (name, stand) in &baseline.refs {
        if refs.get(name) != Some(&stand.at) {
            let at = refs.get(name).map_or("nothing", String::as_str);
            return Err(AppError::Work(format!("it says {name} stands at {}, but it stands at {at}", stand.at)));
        }
        stands.push((stand.after.clone(), name.clone(), stand.at.clone()));
    }
    Ok((baseline.clone(), look_at(repo, remote, stands)?))
}

/// The baseline `id` if agreeing to it still makes sense.
fn waiting_baseline<'a>(verifier: &'a Verifier, id: &str) -> Result<&'a Baseline, String> {
    let Some(baseline) = verifier.baselines().find(|b| b.event.to_string() == id) else {
        return Err(format!("the log knows no baseline {id}"));
    };
    if baseline.in_effect {
        return Err("enough persons agreed to it already".into());
    }
    match baseline.refs.iter().find(|(name, stand)| !is_current(verifier, name, stand)) {
        Some((name, _)) => Err(format!("{name} has moved since: it needs a new baseline")),
        None => Ok(baseline),
    }
}

/// Reads what the refs stand at, after noting whether this copy knew it.
fn look_at(
    repo: &Path,
    remote: Option<&str>,
    refs: Vec<(Option<String>, String, String)>,
) -> Result<Vec<Standing>, AppError> {
    let shallow = output(git(repo).args(["rev-parse", "--is-shallow-repository"]))? != "false";
    // The refs of this copy; without a remote, they are what is looked at, so they say nothing.
    let own: BTreeSet<String> = match remote {
        Some(_) => {
            refs_of(repo, None)?.into_iter().filter(|(n, _)| !n.starts_with("refs/plektaro/")).map(|r| r.1).collect()
        }
        None => BTreeSet::new(),
    };
    let mut standings = Vec::new();
    for (after, reference, at) in refs {
        let id = at.trim_start_matches("git:").to_owned();
        let has = || git(repo).args(["cat-file", "-e", &id]).output().is_ok_and(|o| o.status.success());
        let known = match (has(), remote) {
            (false, _) => Known::New,
            (true, None) => Known::Reached,
            (true, Some(_)) => {
                let further = |own: &String| is_ancestor(repo, &id, own.trim_start_matches("git:")).unwrap_or(false);
                match own.contains(&at) || own.iter().any(further) {
                    true => Known::Reached,
                    false => Known::Present,
                }
            }
        };
        if let Some(remote) = remote.filter(|_| known == Known::New) {
            output(git(repo).args(["fetch", "--quiet", "--no-tags", "--", remote, &reference]))?;
            if !has() {
                return Err(AppError::Work(format!("{reference} moved just now: once more")));
            }
        }
        let commit = format!("{id}^{{commit}}");
        let read = |args: &[&str]| output(git(repo).args(args)).ok();
        standings.push(Standing {
            commit: read(&["log", "-1", "--no-show-signature", "--format=%cs, %an: %s", &commit, "--"])
                .unwrap_or_default(),
            commits: match shallow {
                true => None,
                false => read(&["rev-list", "--count", &commit, "--"]).and_then(|n| n.parse().ok()),
            },
            reference,
            at,
            after,
            known,
        });
    }
    Ok(standings)
}

fn sign(
    repo: &Path,
    remote: Option<&str>,
    device: &mut Device,
    payload: &Payload,
    message: &str,
    check: impl Fn(&Verifier, &str) -> Result<(), String>,
) -> Result<String, AppError> {
    let Some(remote) = remote else { return sign_taken(repo, device, payload, message, check) };
    if refs_of(repo, Some(remote))?.contains_key(LOG_REF) {
        return sign_and_push(repo, remote, device, payload, message, check);
    }
    // The remote has no log yet: this one goes there with everything it holds.
    let id = sign_taken(repo, device, payload, message, check)?;
    output(git(repo).args(["push", "--quiet", remote, &format!("{LOG_REF}:{LOG_REF}")]))
        .map_err(|error| AppError::Work(format!("signed as {id}, but {LOG_REF} is not pushed: {error}")))?;
    Ok(id)
}

/// Whose word counts, as the rules in force have it.
fn may_agree(verifier: &Verifier, signer: &str) -> Result<(), String> {
    let (_, rules) = verifier.rules().ok_or("no rules")?;
    match rules.in_group(&rules.rules.group, signer) {
        true => Ok(()),
        false => {
            Err(format!("a baseline takes persons of {}, who change the rules; {signer} is none", rules.rules.group))
        }
    }
}

/// Signs a baseline of `refs`, and pushes it to the remote, if there is one. Its id.
pub fn adopt(
    repo: &Path,
    remote: Option<&str>,
    device: &mut Device,
    refs: &[Standing],
    note: Option<String>,
) -> Result<String, AppError> {
    let stands = refs.iter().map(|r| (r.reference.clone(), Stand { at: r.at.clone(), after: r.after.clone() }));
    let stands: BTreeMap<String, Stand> = stands.collect();
    let payload = Payload::Baseline { refs: stands.clone(), note };
    sign(repo, remote, device, &payload, "Confirm where refs stand", |verifier, signer| {
        may_agree(verifier, signer)?;
        // The log may have moved while the person looked. In effect at once, a baseline does not change the last move.
        match stands.iter().find(|(name, stand)| !is_current(verifier, name, stand)) {
            Some((name, _)) => Err(format!("{name} moved meanwhile: look again")),
            None => Ok(()),
        }
    })
}

/// Agrees to the baseline `id`, and pushes that to the remote, if there is one. The approval's id.
pub fn approve_baseline(repo: &Path, remote: Option<&str>, device: &mut Device, id: &str) -> Result<String, AppError> {
    let payload = Payload::BaselineApproval { baseline: id.to_owned() };
    sign(repo, remote, device, &payload, "Agree to a baseline", |verifier, signer| {
        may_agree(verifier, signer)?;
        match verifier.baselines().find(|b| b.event.to_string() == id) {
            Some(baseline) if !baseline.lapsed.is_empty() => {
                Err("a ref moved meanwhile: it needs a new baseline".into())
            }
            Some(_) => Ok(()),
            None => Err(format!("the log knows no baseline {id}")),
        }
    })
}
